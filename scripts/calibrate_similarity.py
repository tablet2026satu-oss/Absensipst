#!/usr/bin/env python3
"""
Kalibrasi threshold cosine similarity ArcFace (w600k_r50 512-D).

Mengukur distribusi cosine similarity dari minimal 100 pasangan same-person
dan 100 pasangan different-person (dari database SQLite absensi atau file JSON),
lalu mengeluarkan titik ambang FRR = 2% sebagai rekomendasi `threshold_recognition`.

Contoh penggunaan:
  python3 scripts/calibrate_similarity.py --db /app/data/absensi.db
  python3 scripts/calibrate_similarity.py --pairs data/calibration_pairs.json
  python3 scripts/calibrate_similarity.py --self-test
"""

from __future__ import annotations

import argparse
import json
import math
import random
import sqlite3
import sys
from pathlib import Path
from typing import Iterable, List, Sequence, Tuple


def l2_normalize(vec: Sequence[float]) -> List[float]:
    norm = math.sqrt(sum(float(x) * float(x) for x in vec))
    if norm <= 1e-12:
        return [0.0 for _ in vec]
    return [float(x) / norm for x in vec]


def cosine_similarity(a: Sequence[float], b: Sequence[float]) -> float:
    if len(a) != len(b) or not a:
        raise ValueError(f"Embedding dimension mismatch: {len(a)} vs {len(b)}")
    na = l2_normalize(a)
    nb = l2_normalize(b)
    return sum(x * y for x, y in zip(na, nb))


def percentile(sorted_vals: Sequence[float], q: float) -> float:
    if not sorted_vals:
        return 0.0
    if q <= 0.0:
        return sorted_vals[0]
    if q >= 1.0:
        return sorted_vals[-1]
    idx = q * (len(sorted_vals) - 1)
    lo = int(math.floor(idx))
    hi = int(math.ceil(idx))
    if lo == hi:
        return sorted_vals[lo]
    frac = idx - lo
    return sorted_vals[lo] * (1.0 - frac) + sorted_vals[hi] * frac


def summarize_scores(scores: Sequence[float]) -> dict:
    if not scores:
        return {"count": 0}
    s = sorted(scores)
    mean = sum(s) / len(s)
    var = sum((x - mean) ** 2 for x in s) / len(s)
    return {
        "count": len(s),
        "min": round(s[0], 4),
        "p02": round(percentile(s, 0.02), 4),
        "p05": round(percentile(s, 0.05), 4),
        "p50": round(percentile(s, 0.50), 4),
        "p95": round(percentile(s, 0.95), 4),
        "p99": round(percentile(s, 0.99), 4),
        "max": round(s[-1], 4),
        "mean": round(mean, 4),
        "std": round(math.sqrt(var), 4),
    }


def compute_calibration_report(
    same_scores: Sequence[float],
    diff_scores: Sequence[float],
    target_frr: float = 0.02,
) -> dict:
    if not same_scores or not diff_scores:
        raise ValueError("Butuh minimal 1 skor same-person dan 1 skor different-person.")
    sorted_same = sorted(same_scores)
    sorted_diff = sorted(diff_scores)
    recommended_threshold = round(percentile(sorted_same, target_frr), 4)
    actual_frr = sum(1 for x in sorted_same if x < recommended_threshold) / len(sorted_same)
    actual_far = sum(1 for x in sorted_diff if x >= recommended_threshold) / len(sorted_diff)
    return {
        "target_frr": target_frr,
        "recommended_threshold_recognition": recommended_threshold,
        "actual_frr_at_threshold": round(actual_frr, 4),
        "actual_far_at_threshold": round(actual_far, 4),
        "same_person": summarize_scores(sorted_same),
        "different_person": summarize_scores(sorted_diff),
    }


def load_pairs_from_sqlite(db_path: Path, max_pairs: int = 100, seed: int = 42) -> Tuple[List[float], List[float]]:
    conn = sqlite3.connect(str(db_path))
    conn.row_factory = sqlite3.Row
    try:
        students = conn.execute(
            "SELECT id, embedding_json FROM students WHERE embedding_json IS NOT NULL AND embedding_json != 'null'"
        ).fetchall()
        student_vecs = {}
        for row in students:
            vec = json.loads(row["embedding_json"])
            if isinstance(vec, list) and len(vec) == 512:
                student_vecs[int(row["id"])] = l2_normalize(vec)

        same_pairs: List[Tuple[List[float], List[float]]] = []
        history_rows = conn.execute(
            "SELECT student_id, embedding_json FROM face_update_history WHERE embedding_json IS NOT NULL"
        ).fetchall()
        for row in history_rows:
            sid = int(row["student_id"])
            if sid not in student_vecs:
                continue
            vec = json.loads(row["embedding_json"])
            if isinstance(vec, list) and len(vec) == 512:
                same_pairs.append((student_vecs[sid], l2_normalize(vec)))

        clusters = conn.execute(
            "SELECT named_student_id, hit_snapshots_json FROM anonymous_clusters WHERE named_student_id IS NOT NULL"
        ).fetchall()
        for row in clusters:
            sid = int(row["named_student_id"])
            if sid not in student_vecs:
                continue
            hits = json.loads(row["hit_snapshots_json"] or "[]")
            for h in hits:
                vec = h.get("embedding") if isinstance(h, dict) else None
                if isinstance(vec, list) and len(vec) == 512:
                    same_pairs.append((student_vecs[sid], l2_normalize(vec)))

        rng = random.Random(seed)
        rng.shuffle(same_pairs)
        same_scores = [cosine_similarity(a, b) for a, b in same_pairs[:max_pairs]]

        ids = sorted(student_vecs.keys())
        diff_scores: List[float] = []
        if len(ids) >= 2:
            all_diff_indices = []
            for i in range(len(ids)):
                for j in range(i + 1, len(ids)):
                    all_diff_indices.append((ids[i], ids[j]))
            rng.shuffle(all_diff_indices)
            for id_a, id_b in all_diff_indices[:max_pairs]:
                diff_scores.append(cosine_similarity(student_vecs[id_a], student_vecs[id_b]))

        return same_scores, diff_scores
    finally:
        conn.close()


def load_pairs_from_json(json_path: Path) -> Tuple[List[float], List[float]]:
    data = json.loads(json_path.read_text(encoding="utf-8"))
    same_scores = []
    for pair in data.get("same_person", []):
        if isinstance(pair, dict):
            same_scores.append(cosine_similarity(pair["a"], pair["b"]))
        else:
            same_scores.append(cosine_similarity(pair[0], pair[1]))
    diff_scores = []
    for pair in data.get("different_person", []):
        if isinstance(pair, dict):
            diff_scores.append(cosine_similarity(pair["a"], pair["b"]))
        else:
            diff_scores.append(cosine_similarity(pair[0], pair[1]))
    return same_scores, diff_scores


def run_self_test() -> int:
    rng = random.Random(7)
    same_scores: List[float] = []
    diff_scores: List[float] = []
    for _ in range(100):
        base = l2_normalize([rng.gauss(0.0, 1.0) for _ in range(512)])
        noisy = l2_normalize([x + rng.gauss(0.0, 0.032) for x in base])
        same_scores.append(cosine_similarity(base, noisy))
        other = l2_normalize([rng.gauss(0.0, 1.0) for _ in range(512)])
        diff_scores.append(cosine_similarity(base, other))

    report = compute_calibration_report(same_scores, diff_scores, target_frr=0.02)
    assert report["same_person"]["count"] == 100
    assert report["different_person"]["count"] == 100
    assert 0.50 <= report["recommended_threshold_recognition"] <= 0.80
    assert report["actual_far_at_threshold"] < 0.05
    print(json.dumps({"self_test": "PASS", **report}, indent=2))
    return 0


def main(argv: Iterable[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Kalibrasi cosine similarity 1:N ArcFace (FRR 2%)")
    parser.add_argument("--db", type=Path, help="Path SQLite database absensi (mis. /app/data/absensi.db)")
    parser.add_argument("--pairs", type=Path, help="Path JSON berisi same_person & different_person pairs")
    parser.add_argument("--min-pairs", type=int, default=100, help="Jumlah pasangan target per kelas (default: 100)")
    parser.add_argument("--target-frr", type=float, default=0.02, help="Target FRR (default: 0.02 = 2%%)")
    parser.add_argument("--self-test", action="store_true", help="Jalankan uji mandiri dengan 100+100 vektor sintetis 512-D")
    args = parser.parse_args(list(argv) if argv is not None else None)

    if args.self_test:
        return run_self_test()

    if args.pairs:
        same_scores, diff_scores = load_pairs_from_json(args.pairs)
    elif args.db:
        same_scores, diff_scores = load_pairs_from_sqlite(args.db, max_pairs=args.min_pairs)
    else:
        parser.error("Harap berikan --db <path>, --pairs <json>, atau --self-test")
        return 2

    if len(same_scores) < args.min_pairs or len(diff_scores) < args.min_pairs:
        print(
            f"PERINGATAN: pasangan belum mencapai {args.min_pairs} "
            f"(same={len(same_scores)}, different={len(diff_scores)}).",
            file=sys.stderr,
        )
    if not same_scores or not diff_scores:
        print("ERROR: data pasangan tidak mencukupi untuk kalibrasi.", file=sys.stderr)
        return 1

    report = compute_calibration_report(same_scores, diff_scores, target_frr=args.target_frr)
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
