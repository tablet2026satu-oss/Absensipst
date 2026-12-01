use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use chrono_tz::Asia::Jakarta;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct JakartaNowParts {
    pub date_str: String,
    pub time_str: String,
    pub date_time_str: String,
    pub day_iso: i64,
    pub month: i64,
    pub year: i64,
}

impl JakartaNowParts {
    pub fn now() -> Self {
        Self::from_utc(Utc::now())
    }

    pub fn from_utc(now_utc: DateTime<Utc>) -> Self {
        let jkt = now_utc.with_timezone(&Jakarta);
        let date_str = jkt.format("%Y-%m-%d").to_string();
        let time_str = jkt.format("%H:%M:%S").to_string();
        Self {
            date_time_str: format!("{date_str} {time_str}"),
            date_str,
            time_str,
            day_iso: i64::from(jkt.weekday().number_from_monday()),
            month: i64::from(jkt.month()),
            year: i64::from(jkt.year()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleRecord {
    pub id: i64,
    pub jurusan_id: Option<i64>,
    pub hari: i64,
    pub jam_masuk_mulai: String,
    pub jam_masuk_selesai: String,
    pub jam_keluar_mulai: String,
    pub jam_keluar_selesai: String,
    pub toleransi_terlambat_menit: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KelasOverrideRecord {
    pub id: i64,
    pub kelas_id: i64,
    pub hari: i64,
    pub jam_masuk_mulai: String,
    pub jam_masuk_selesai: String,
    pub jam_keluar_mulai: String,
    pub jam_keluar_selesai: String,
    pub alasan: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleExceptionRecord {
    pub id: i64,
    pub tanggal: String,
    pub scope: String,
    pub ref_id: Option<i64>,
    pub tipe: String,
    pub catatan: String,
    pub jam_masuk_override: Option<String>,
    pub jam_keluar_override: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSchedule {
    pub jam_masuk_mulai: String,
    pub jam_masuk_selesai: String,
    pub jam_keluar_mulai: String,
    pub jam_keluar_selesai: String,
    pub toleransi_terlambat_menit: i64,
}

#[derive(Debug, Clone)]
pub struct DailyAttendanceSnapshot {
    pub id: i64,
    pub student_id: i64,
    pub tanggal: String,
    pub jam_masuk: Option<String>,
    pub jam_keluar: Option<String>,
    pub status: String,
    pub manual_override_by: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct RecentAttendanceLog {
    pub student_id: i64,
    pub timestamp: String,
    pub tipe: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyUpdatePatch {
    pub jam_masuk: Option<String>,
    pub jam_keluar: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RecognitionEvalResult {
    pub deduplicated: bool,
    pub log_type: String,
    pub log_status: String,
    pub update_daily: Option<DailyUpdatePatch>,
}

pub fn normalize_time_hh_mm_ss(raw: &str) -> Option<String> {
    let clean = raw.trim();
    let parts: Vec<&str> = clean.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let hh = parts[0].parse::<u32>().ok()?;
    let mm = parts[1].parse::<u32>().ok()?;
    let ss = if parts.len() == 3 {
        parts[2].parse::<u32>().ok()?
    } else {
        0
    };
    if hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    Some(format!("{hh:02}:{mm:02}:{ss:02}"))
}

pub fn validate_and_normalize_schedule_times(
    jam_masuk_mulai: &str,
    jam_masuk_selesai: &str,
    jam_keluar_mulai: &str,
    jam_keluar_selesai: &str,
) -> Result<(String, String, String, String), String> {
    let m1 = normalize_time_hh_mm_ss(jam_masuk_mulai);
    let m2 = normalize_time_hh_mm_ss(jam_masuk_selesai);
    let k1 = normalize_time_hh_mm_ss(jam_keluar_mulai);
    let k2 = normalize_time_hh_mm_ss(jam_keluar_selesai);
    let (Some(m1), Some(m2), Some(k1), Some(k2)) = (m1, m2, k1, k2) else {
        return Err("Format jam jadwal harus HH:MM atau HH:MM:SS yang valid.".to_string());
    };
    if m1 >= m2 {
        return Err("Jam masuk mulai harus lebih awal dari jam masuk selesai.".to_string());
    }
    if k1 >= k2 {
        return Err("Jam keluar mulai harus lebih awal dari jam keluar selesai.".to_string());
    }
    Ok((m1, m2, k1, k2))
}

pub fn time_to_seconds(hhmmss: &str) -> i64 {
    let mut parts = hhmmss.trim().split(':');
    let h = parts.next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    let m = parts.next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    let s = parts.next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    h * 3600 + m * 60 + s
}

pub fn add_minutes_to_time(hhmmss: &str, minutes: i64) -> String {
    let total_sec = time_to_seconds(hhmmss) + minutes * 60;
    let clamped = total_sec.clamp(0, 86_399);
    let hh = clamped / 3600;
    let mm = (clamped % 3600) / 60;
    let ss = clamped % 60;
    format!("{hh:02}:{mm:02}:{ss:02}")
}

pub fn compute_scheduled_wa_dispatch_time(jam_keluar_selesai: &str, delay_minutes: i64) -> String {
    let base_sec = if jam_keluar_selesai.trim().is_empty() {
        time_to_seconds("16:00:00")
    } else {
        time_to_seconds(jam_keluar_selesai)
    };
    let target_sec = (base_sec + delay_minutes.max(0) * 60).clamp(0, 23 * 3600 + 59 * 60);
    let hh = target_sec / 3600;
    let mm = (target_sec % 3600) / 60;
    let ss = target_sec % 60;
    format!("{hh:02}:{mm:02}:{ss:02}")
}

pub fn resolve_schedule_for_student(
    student_status: &str,
    kelas_id_and_jurusan: Option<(i64, i64)>,
    date_str: &str,
    day_iso: i64,
    schedules: &[ScheduleRecord],
    kelas_overrides: &[KelasOverrideRecord],
    exceptions: &[ScheduleExceptionRecord],
) -> Option<ResolvedSchedule> {
    let (kelas_id, jurusan_id) = kelas_id_and_jurusan?;
    if student_status != "AKTIF" {
        return None;
    }

    let jurusan_exc = exceptions
        .iter()
        .find(|e| e.tanggal == date_str && e.scope == "JURUSAN" && e.ref_id == Some(jurusan_id));
    let global_exc = exceptions
        .iter()
        .find(|e| e.tanggal == date_str && e.scope == "GLOBAL");
    let exception = jurusan_exc.or(global_exc);

    if let Some(exc) = exception {
        if exc.tipe == "LIBUR" {
            return None;
        }
    }

    let resolved_base = if let Some(ov) = kelas_overrides
        .iter()
        .find(|o| o.kelas_id == kelas_id && o.hari == day_iso)
    {
        ResolvedSchedule {
            jam_masuk_mulai: ov.jam_masuk_mulai.clone(),
            jam_masuk_selesai: ov.jam_masuk_selesai.clone(),
            jam_keluar_mulai: ov.jam_keluar_mulai.clone(),
            jam_keluar_selesai: ov.jam_keluar_selesai.clone(),
            toleransi_terlambat_menit: 0,
        }
    } else if let Some(jur_sched) = schedules
        .iter()
        .find(|s| s.jurusan_id == Some(jurusan_id) && s.hari == day_iso)
    {
        ResolvedSchedule {
            jam_masuk_mulai: jur_sched.jam_masuk_mulai.clone(),
            jam_masuk_selesai: jur_sched.jam_masuk_selesai.clone(),
            jam_keluar_mulai: jur_sched.jam_keluar_mulai.clone(),
            jam_keluar_selesai: jur_sched.jam_keluar_selesai.clone(),
            toleransi_terlambat_menit: jur_sched.toleransi_terlambat_menit,
        }
    } else if let Some(global_sched) = schedules
        .iter()
        .find(|s| s.jurusan_id.is_none() && s.hari == day_iso)
    {
        ResolvedSchedule {
            jam_masuk_mulai: global_sched.jam_masuk_mulai.clone(),
            jam_masuk_selesai: global_sched.jam_masuk_selesai.clone(),
            jam_keluar_mulai: global_sched.jam_keluar_mulai.clone(),
            jam_keluar_selesai: global_sched.jam_keluar_selesai.clone(),
            toleransi_terlambat_menit: global_sched.toleransi_terlambat_menit,
        }
    } else {
        return None;
    };

    Some(ResolvedSchedule {
        jam_masuk_mulai: exception
            .and_then(|e| e.jam_masuk_override.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or(resolved_base.jam_masuk_mulai),
        jam_masuk_selesai: resolved_base.jam_masuk_selesai,
        jam_keluar_mulai: resolved_base.jam_keluar_mulai,
        jam_keluar_selesai: exception
            .and_then(|e| e.jam_keluar_override.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or(resolved_base.jam_keluar_selesai),
        toleransi_terlambat_menit: resolved_base.toleransi_terlambat_menit,
    })
}

fn parse_timestamp_epoch_ms(ts: &str) -> Option<i64> {
    let trimmed = ts.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S") {
        return naive
            .and_local_timezone(Jakarta)
            .single()
            .map(|d| d.timestamp_millis());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S") {
        return naive
            .and_local_timezone(Jakarta)
            .single()
            .map(|d| d.timestamp_millis());
    }
    None
}

pub fn evaluate_attendance_recognition(
    student_id: i64,
    gate_type: &str,
    time_now: &str,
    date_str: &str,
    schedule: Option<&ResolvedSchedule>,
    existing_daily: Option<&DailyAttendanceSnapshot>,
    recent_logs: &[RecentAttendanceLog],
    now_epoch_ms: i64,
) -> RecognitionEvalResult {
    let mut log_type = "OBSERVASI";
    let mut log_status = "HADIR";

    if let Some(sched) = schedule {
        let masuk_window_end = add_minutes_to_time(&sched.jam_masuk_selesai, 120);
        let in_masuk = time_now >= sched.jam_masuk_mulai.as_str()
            && time_now <= masuk_window_end.as_str();
        let in_keluar = time_now >= sched.jam_keluar_mulai.as_str()
            && time_now <= sched.jam_keluar_selesai.as_str();

        if (gate_type == "MASUK" || gate_type == "BOTH") && in_masuk {
            log_type = "MASUK";
            let late_cutoff =
                add_minutes_to_time(&sched.jam_masuk_selesai, sched.toleransi_terlambat_menit);
            if time_now > late_cutoff.as_str() {
                log_status = "TERLAMBAT";
            }
        } else if (gate_type == "KELUAR" || gate_type == "BOTH") && in_keluar {
            log_type = "KELUAR";
        }
    }

    let is_dup_same_day_daily = match existing_daily {
        Some(d) if d.tanggal == date_str => {
            (log_type == "MASUK" && d.jam_masuk.is_some())
                || (log_type == "KELUAR" && d.jam_keluar.is_some())
        }
        _ => false,
    };

    let is_dup = is_dup_same_day_daily
        || recent_logs.iter().any(|l| {
            if l.student_id != student_id || l.tipe != log_type {
                return false;
            }
            if (log_type == "MASUK" || log_type == "KELUAR")
                && l.timestamp.get(..10) == Some(date_str)
            {
                return true;
            }
            parse_timestamp_epoch_ms(&l.timestamp)
                .is_some_and(|log_ms| (now_epoch_ms - log_ms).abs() < 30_000)
        });

    if is_dup {
        return RecognitionEvalResult {
            deduplicated: true,
            log_type: log_type.to_string(),
            log_status: log_status.to_string(),
            update_daily: None,
        };
    }

    let update_daily = if log_type == "MASUK" {
        match existing_daily {
            None => Some(DailyUpdatePatch {
                jam_masuk: Some(time_now.to_string()),
                jam_keluar: None,
                status: Some(log_status.to_string()),
            }),
            Some(d) if d.jam_masuk.is_none() && d.manual_override_by.is_none() => {
                Some(DailyUpdatePatch {
                    jam_masuk: Some(time_now.to_string()),
                    jam_keluar: None,
                    status: Some(log_status.to_string()),
                })
            }
            _ => None,
        }
    } else if log_type == "KELUAR" {
        match existing_daily {
            Some(d) if d.jam_keluar.is_none() => Some(DailyUpdatePatch {
                jam_masuk: None,
                jam_keluar: Some(time_now.to_string()),
                status: None,
            }),
            _ => None,
        }
    } else {
        None
    };

    RecognitionEvalResult {
        deduplicated: false,
        log_type: log_type.to_string(),
        log_status: log_status.to_string(),
        update_daily,
    }
}

pub fn compute_quality_score(
    confidence: f64,
    face_size_px: f64,
    sharpness_norm: f64,
    frontal_score: f64,
    weight_confidence: f64,
    weight_size: f64,
    weight_sharpness: f64,
    weight_frontal: f64,
) -> f64 {
    let conf = confidence.clamp(0.0, 1.0);
    let size_norm = (face_size_px / 160.0).clamp(0.0, 1.0);
    let sharp = sharpness_norm.clamp(0.0, 1.0);
    let frontal = frontal_score.clamp(0.0, 1.0);
    let total_w = (weight_confidence + weight_size + weight_sharpness + weight_frontal).max(1e-6);
    let raw = (weight_confidence * conf
        + weight_size * size_norm
        + weight_sharpness * sharp
        + weight_frontal * frontal)
        / total_w;
    (raw * 10_000.0).round() / 10_000.0
}

pub fn passes_snapshot_quality_threshold(quality_score: f64, min_quality: f64) -> (bool, f64) {
    let threshold = ((min_quality * 100.0).round() / 100.0).clamp(0.50, 0.99);
    let score = if quality_score.is_finite() {
        quality_score
    } else {
        0.0
    };
    (score >= threshold, threshold)
}

pub fn deterministic_vec_from_seed(seed_str: &str) -> Vec<f32> {
    let mut hash: i32 = 0;
    for b in seed_str.encode_utf16() {
        hash = hash.wrapping_mul(31).wrapping_add(i32::from(b));
    }
    (0..16)
        .map(|i| {
            let val = ((f64::from(hash.wrapping_add(i * 17))) * 0.13).sin();
            (((val * 1000.0).round()) / 1000.0) as f32
        })
        .collect()
}

pub fn normalize_vector_l2(vec: &[f32]) -> Vec<f32> {
    let norm_sq: f64 = vec.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    let norm = norm_sq.sqrt();
    if norm < 1e-12 {
        return vec.to_vec();
    }
    vec.iter()
        .map(|&v| ((((f64::from(v) / norm) * 100_000.0).round()) / 100_000.0) as f32)
        .collect()
}

pub fn blend_face_embeddings(
    current: Option<&[f32]>,
    incoming: &[f32],
    current_quality: f64,
    incoming_quality: f64,
) -> Vec<f32> {
    if incoming.is_empty() {
        return current.map(|c| c.to_vec()).unwrap_or_default();
    }
    let Some(curr) = current.filter(|c| c.len() == incoming.len()) else {
        return normalize_vector_l2(incoming);
    };
    let w_curr = if current_quality > 0.0 {
        current_quality
    } else {
        0.5
    }
    .clamp(0.15, 1.0);
    let w_inc = if incoming_quality > 0.0 {
        incoming_quality
    } else {
        0.5
    }
    .clamp(0.15, 1.0);
    let ratio = ((w_inc / (w_curr + w_inc)) * 0.7).clamp(0.18, 0.48) as f32;
    let blended: Vec<f32> = curr
        .iter()
        .zip(incoming.iter())
        .map(|(&c, &inc)| c * (1.0 - ratio) + inc * ratio)
        .collect();
    normalize_vector_l2(&blended)
}

pub fn calculate_attendance_percentage(statuses: &[&str]) -> f64 {
    if statuses.is_empty() {
        return 0.0;
    }
    let present = statuses
        .iter()
        .filter(|&&s| s == "HADIR" || s == "TERLAMBAT" || s == "TIDAK_KELUAR")
        .count();
    (((present as f64 / statuses.len() as f64) * 1000.0).round()) / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_schedule_resolution_priority_and_libur() {
        let schedules = vec![
            ScheduleRecord {
                id: 1,
                jurusan_id: None,
                hari: 1,
                jam_masuk_mulai: "06:00:00".into(),
                jam_masuk_selesai: "07:15:00".into(),
                jam_keluar_mulai: "15:00:00".into(),
                jam_keluar_selesai: "17:00:00".into(),
                toleransi_terlambat_menit: 5,
            },
            ScheduleRecord {
                id: 2,
                jurusan_id: Some(2),
                hari: 1,
                jam_masuk_mulai: "06:30:00".into(),
                jam_masuk_selesai: "07:30:00".into(),
                jam_keluar_mulai: "14:00:00".into(),
                jam_keluar_selesai: "16:00:00".into(),
                toleransi_terlambat_menit: 10,
            },
        ];
        let overrides = vec![KelasOverrideRecord {
            id: 1,
            kelas_id: 9,
            hari: 1,
            jam_masuk_mulai: "07:00:00".into(),
            jam_masuk_selesai: "08:00:00".into(),
            jam_keluar_mulai: "13:00:00".into(),
            jam_keluar_selesai: "15:00:00".into(),
            alasan: "Shift Khusus".into(),
        }];
        let exceptions = vec![ScheduleExceptionRecord {
            id: 1,
            tanggal: "2026-11-30".into(),
            scope: "GLOBAL".into(),
            ref_id: None,
            tipe: "LIBUR".into(),
            catatan: "Libur Sekolah".into(),
            jam_masuk_override: None,
            jam_keluar_override: None,
        }];

        // Override kelas menang di atas jurusan/global
        let r1 = resolve_schedule_for_student(
            "AKTIF",
            Some((9, 2)),
            "2026-11-23",
            1,
            &schedules,
            &overrides,
            &exceptions,
        )
        .unwrap();
        assert_eq!(r1.jam_masuk_mulai, "07:00:00");

        // Jurusan menang di atas global
        let r2 = resolve_schedule_for_student(
            "AKTIF",
            Some((5, 2)),
            "2026-11-23",
            1,
            &schedules,
            &overrides,
            &exceptions,
        )
        .unwrap();
        assert_eq!(r2.jam_masuk_mulai, "06:30:00");
        assert_eq!(r2.toleransi_terlambat_menit, 10);

        // Siswa PKL atau tanggal LIBUR -> None
        assert!(resolve_schedule_for_student(
            "PKL",
            Some((5, 2)),
            "2026-11-23",
            1,
            &schedules,
            &overrides,
            &exceptions,
        )
        .is_none());
        assert!(resolve_schedule_for_student(
            "AKTIF",
            Some((5, 2)),
            "2026-11-30",
            1,
            &schedules,
            &overrides,
            &exceptions,
        )
        .is_none());
    }

    #[test]
    fn test_attendance_evaluation_masuk_terlambat_keluar_and_dedup() {
        let sched = ResolvedSchedule {
            jam_masuk_mulai: "06:00:00".into(),
            jam_masuk_selesai: "07:15:00".into(),
            jam_keluar_mulai: "15:00:00".into(),
            jam_keluar_selesai: "17:00:00".into(),
            toleransi_terlambat_menit: 5,
        };

        // 07:25:00 > 07:20:00 -> MASUK TERLAMBAT
        let ev1 = evaluate_attendance_recognition(
            1,
            "BOTH",
            "07:25:00",
            "2026-11-28",
            Some(&sched),
            None,
            &[],
            1_700_000_000_000,
        );
        assert!(!ev1.deduplicated);
        assert_eq!(ev1.log_type, "MASUK");
        assert_eq!(ev1.log_status, "TERLAMBAT");
        assert!(ev1.update_daily.is_some());

        // Tap masuk ulang di hari yang sama -> deduplicated
        let daily = DailyAttendanceSnapshot {
            id: 1,
            student_id: 1,
            tanggal: "2026-11-28".into(),
            jam_masuk: Some("07:25:00".into()),
            jam_keluar: None,
            status: "TERLAMBAT".into(),
            manual_override_by: None,
        };
        let ev_dup = evaluate_attendance_recognition(
            1,
            "BOTH",
            "07:26:00",
            "2026-11-28",
            Some(&sched),
            Some(&daily),
            &[],
            1_700_000_060_000,
        );
        assert!(ev_dup.deduplicated);

        // Tap keluar pukul 15:30:00 -> KELUAR
        let ev_out = evaluate_attendance_recognition(
            1,
            "BOTH",
            "15:30:00",
            "2026-11-28",
            Some(&sched),
            Some(&daily),
            &[],
            1_700_030_000_000,
        );
        assert!(!ev_out.deduplicated);
        assert_eq!(ev_out.log_type, "KELUAR");
        assert_eq!(
            ev_out.update_daily.as_ref().and_then(|u| u.jam_keluar.as_deref()),
            Some("15:30:00")
        );
    }

    #[test]
    fn test_schedule_validation_and_wa_dispatch_time() {
        assert!(validate_and_normalize_schedule_times("08:00", "07:00", "15:00", "17:00").is_err());
        let ok = validate_and_normalize_schedule_times("6:00", "07:15", "15:00", "17:00:00").unwrap();
        assert_eq!(ok.0, "06:00:00");
        assert_eq!(ok.1, "07:15:00");
        assert_eq!(compute_scheduled_wa_dispatch_time("15:00:00", 60), "16:00:00");
        assert_eq!(
            calculate_attendance_percentage(&["HADIR", "TERLAMBAT", "ALPA", "TIDAK_KELUAR"]),
            75.0
        );
    }
}
