import type { AnonymousCluster, AppDatabase, SettingsMap, Student } from '../types';
import {
  blendFaceEmbeddings,
  cosineSimilarity,
  getJakartaNowParts,
  mergeAnonymousClustersState,
} from './attendanceEngine.ts';
import { findBestFaceMatch, buildFaceVectorIndex } from './faceIndex.ts';
import { CLUSTER_MAX_HITS, roundEmbeddingForJson } from './storageBudget.ts';

export const EXPECTED_ARCFACE_DIMS = 512;

export function l2NormalizeVector(vec: readonly number[]): number[] {
  if (!Array.isArray(vec) || vec.length === 0) return [];
  let sumSq = 0;
  for (let i = 0; i < vec.length; i++) {
    const v = Number(vec[i]);
    if (!Number.isFinite(v)) return [];
    sumSq += v * v;
  }
  const norm = Math.sqrt(sumSq);
  if (norm <= 1e-12) return [];
  const out = new Array<number>(vec.length);
  for (let i = 0; i < vec.length; i++) {
    out[i] = vec[i] / norm;
  }
  return roundEmbeddingForJson(out) ?? out;
}

export function computeWeightedL2Centroid(
  items: ReadonlyArray<{ embedding: readonly number[]; quality: number }>,
  expectedDims = EXPECTED_ARCFACE_DIMS
): number[] {
  const acc = new Float64Array(expectedDims);
  let totalWeight = 0;

  for (const item of items) {
    if (!Array.isArray(item.embedding) || item.embedding.length !== expectedDims) continue;
    const normed = l2NormalizeVector(item.embedding);
    if (normed.length !== expectedDims) continue;
    const w = Math.max(0.1, Number.isFinite(item.quality) ? item.quality : 0.7);
    for (let i = 0; i < expectedDims; i++) {
      acc[i] += normed[i] * w;
    }
    totalWeight += w;
  }

  if (totalWeight <= 0) return [];
  return l2NormalizeVector(Array.from(acc));
}

export function shouldRunNightlyReembed(params: {
  hour: number;
  minute: number;
  dateStr: string;
  lastRunDate: string | null | undefined;
  isRunning: boolean;
}): boolean {
  if (params.isRunning) return false;
  if (params.hour !== 0 || params.minute < 0 || params.minute > 15) return false;
  return params.lastRunDate !== params.dateStr;
}

export function recomputeClusterVectors(
  cluster: AnonymousCluster,
  expectedDims = EXPECTED_ARCFACE_DIMS
): AnonymousCluster {
  const hits = Array.isArray(cluster.hit_snapshots) ? [...cluster.hit_snapshots] : [];
  const weightedInputs: Array<{ embedding: number[]; quality: number }> = [];

  for (const h of hits) {
    if (Array.isArray(h.embedding) && h.embedding.length === expectedDims) {
      weightedInputs.push({ embedding: h.embedding, quality: h.quality_score || 0.75 });
    }
  }
  if (weightedInputs.length === 0 && Array.isArray(cluster.best_embedding) && cluster.best_embedding.length === expectedDims) {
    weightedInputs.push({
      embedding: cluster.best_embedding,
      quality: cluster.best_quality_score || 0.75,
    });
  }
  if (weightedInputs.length === 0 && Array.isArray(cluster.centroid) && cluster.centroid.length === expectedDims) {
    weightedInputs.push({
      embedding: cluster.centroid,
      quality: cluster.best_quality_score || 0.75,
    });
  }

  const nextCentroid = computeWeightedL2Centroid(weightedInputs, expectedDims);
  let bestSnap = cluster.best_snapshot_path;
  let bestQuality = cluster.best_quality_score;
  let bestEmb = cluster.best_embedding;

  if (hits.length > 0) {
    const sortedHits = [...hits].sort((a, b) => (b.quality_score || 0) - (a.quality_score || 0));
    const top = sortedHits[0];
    if (top && top.snapshot_path && (top.quality_score || 0) >= (bestQuality || 0)) {
      bestSnap = top.snapshot_path;
      bestQuality = top.quality_score;
      if (Array.isArray(top.embedding) && top.embedding.length === expectedDims) {
        bestEmb = l2NormalizeVector(top.embedding);
      }
    }
  }

  return {
    ...cluster,
    centroid: nextCentroid.length === expectedDims ? nextCentroid : cluster.centroid,
    best_snapshot_path: bestSnap,
    best_quality_score: bestQuality,
    best_embedding:
      Array.isArray(bestEmb) && bestEmb.length === expectedDims
        ? l2NormalizeVector(bestEmb)
        : nextCentroid.length === expectedDims
          ? nextCentroid
          : cluster.best_embedding,
  };
}

export interface ReconcileClustersResult {
  clusters: AnonymousCluster[];
  students: Student[];
  mergedClusterPairs: number;
  autoAssignedToStudents: number;
  removedSnapshotPaths: string[];
}

/**
 * Menggabungkan klaster anonim yang terpecah untuk wajah yang sama serta
 * mencocokkan klaster berkeyakinan tinggi ke siswa terdaftar.
 */
export function reconcileSplitClusters(params: {
  clusters: readonly AnonymousCluster[];
  students: readonly Student[];
  settings: Pick<
    SettingsMap,
    'threshold_clustering' | 'threshold_recognition' | 'match_margin_min' | 'cluster_ready_hits' | 'cluster_ready_days'
  >;
  expectedDims?: number;
  autoAssignStrongStudentMatches?: boolean;
}): ReconcileClustersResult {
  const expectedDims = params.expectedDims ?? EXPECTED_ARCFACE_DIMS;
  const readyHits = Math.max(1, params.settings.cluster_ready_hits ?? 5);
  const readyDays = Math.max(1, params.settings.cluster_ready_days ?? 2);
  // Sedikit lebih longgar (-0.05 dari threshold_clustering, min 0.54) karena memakai centroid hasil re-embed bersih
  const rawClusterMerge = (params.settings.threshold_clustering ?? 0.6) - 0.05;
  const mergeThreshold = Math.max(0.54, Math.min(0.8, rawClusterMerge));
  const studentAssignThreshold = Math.min(
    0.85,
    Math.max(0.62, (params.settings.threshold_recognition ?? 0.6) + 0.04)
  );
  const marginMin = Math.max(0.06, params.settings.match_margin_min ?? 0.09);

  const removedSnapshotPaths: string[] = [];
  const students = params.students.map((s) => ({ ...s }));
  const recomputed = params.clusters.map((c) => recomputeClusterVectors(c, expectedDims));

  const activeClusters = recomputed
    .filter((c) => c.status === 'PENDING' || c.status === 'READY')
    .sort((a, b) => b.hit_count - a.hit_count || b.best_quality_score - a.best_quality_score);
  const inactiveClusters = recomputed.filter((c) => c.status !== 'PENDING' && c.status !== 'READY');

  // 1. Agglomerative merge sesama klaster anonim yang wajahnya sama
  const mergedOutIds = new Set<number>();
  let mergedClusterPairs = 0;

  for (let i = 0; i < activeClusters.length; i++) {
    const target = activeClusters[i];
    if (mergedOutIds.has(target.id)) continue;
    const targetVec = target.centroid.length === expectedDims ? target.centroid : target.best_embedding;
    if (!targetVec || targetVec.length !== expectedDims) continue;

    for (let j = i + 1; j < activeClusters.length; j++) {
      const source = activeClusters[j];
      if (mergedOutIds.has(source.id)) continue;
      const sourceVec = source.centroid.length === expectedDims ? source.centroid : source.best_embedding;
      if (!sourceVec || sourceVec.length !== expectedDims) continue;

      const centroidSim = cosineSimilarity(targetVec, sourceVec);
      const bestSim =
        target.best_embedding.length === expectedDims && source.best_embedding.length === expectedDims
          ? cosineSimilarity(target.best_embedding, source.best_embedding)
          : centroidSim;

      if (centroidSim >= mergeThreshold || bestSim >= mergeThreshold + 0.03) {
        const mergedRes = mergeAnonymousClustersState({
          source,
          target: activeClusters[i],
          readyHits,
          readyDays,
          maxHits: CLUSTER_MAX_HITS,
        });
        activeClusters[i] = recomputeClusterVectors(mergedRes.merged, expectedDims);
        removedSnapshotPaths.push(...mergedRes.removedPaths);
        mergedOutIds.add(source.id);
        mergedClusterPairs += 1;
      }
    }
  }

  let survivingActive = activeClusters.filter((c) => !mergedOutIds.has(c.id));

  // 2. Opsional: rekonsiliasi klaster anonim ke siswa terdaftar jika keyakinan & margin tinggi
  let autoAssignedToStudents = 0;
  if (params.autoAssignStrongStudentMatches !== false) {
    const studentIndex = buildFaceVectorIndex(
      students.filter((s) => s.status !== 'LULUS' && Array.isArray(s.embedding) && s.embedding.length === expectedDims)
    );
    if (studentIndex.totalIndexed > 0) {
      const stillActive: AnonymousCluster[] = [];
      for (const cl of survivingActive) {
        const qVec = cl.centroid.length === expectedDims ? cl.centroid : cl.best_embedding;
        if (!qVec || qVec.length !== expectedDims || cl.best_quality_score < 0.7) {
          stillActive.push(cl);
          continue;
        }
        const match = findBestFaceMatch(studentIndex, qVec, studentAssignThreshold, marginMin);
        if (match.bestId !== null && match.bestSimilarity >= studentAssignThreshold) {
          const st = students.find((s) => s.id === match.bestId);
          if (st && st.embedding) {
            const blended = blendFaceEmbeddings(
              st.embedding,
              qVec,
              st.embedding_quality_score || 0.85,
              cl.best_quality_score
            );
            st.embedding = roundEmbeddingForJson(blended) ?? blended;
            st.embedding_updated_at = getJakartaNowParts().dateTimeStr;
            if (cl.best_snapshot_path && cl.best_snapshot_path !== st.foto_ref) {
              removedSnapshotPaths.push(cl.best_snapshot_path);
            }
            for (const hs of cl.hit_snapshots ?? []) {
              if (hs.snapshot_path && hs.snapshot_path !== st.foto_ref) {
                removedSnapshotPaths.push(hs.snapshot_path);
              }
            }
            autoAssignedToStudents += 1;
            continue;
          }
        }
        stillActive.push(cl);
      }
      survivingActive = stillActive;
    }
  }

  return {
    clusters: [...survivingActive, ...inactiveClusters],
    students,
    mergedClusterPairs,
    autoAssignedToStudents,
    removedSnapshotPaths: Array.from(new Set(removedSnapshotPaths)),
  };
}

export interface NightlyReembedSummary {
  date: string;
  ran_at: string;
  face_service_online: boolean;
  reembedded_students: number;
  reembedded_cluster_photos: number;
  merged_cluster_pairs: number;
  auto_assigned_students: number;
  duration_ms: number;
}

export function buildEmptyAppDbNoticeCheck(db: AppDatabase): boolean {
  return db.students.length > 0 || db.anonymous_clusters.length > 0;
}
