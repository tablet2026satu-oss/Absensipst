use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaAccountRecord {
    pub id: i64,
    pub provider: String,
    pub label: String,
    pub phone_number: String,
    pub api_key: String,
    pub status: String,
    pub daily_count: i64,
    pub hourly_count: i64,
    pub last_reset_at: String,
    pub created_at: String,
    pub qr_connected: bool,
    pub gateway_account_id: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaTemplateRecord {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub template_text: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WaQueuePayload {
    #[serde(default)]
    pub nama: String,
    #[serde(default)]
    pub kelas: String,
    #[serde(default)]
    pub tanggal: String,
    #[serde(default)]
    pub jam_masuk: String,
    #[serde(default)]
    pub jam_keluar: String,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaQueueRecord {
    pub id: i64,
    pub student_id: Option<i64>,
    pub phone: String,
    pub payload: WaQueuePayload,
    pub status: String,
    pub retry_count: i64,
    pub scheduled_at: String,
    pub sent_at: Option<String>,
    pub error_msg: Option<String>,
}

pub fn clean_phone_digits(raw: &str) -> String {
    let mut digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.starts_with("08") {
        digits = format!("62{}", &digits[1..]);
    } else if digits.starts_with('8') && digits.len() >= 9 {
        digits = format!("62{digits}");
    }
    digits
}

pub fn normalize_wa_provider(raw: &str) -> &'static str {
    match raw.trim().to_ascii_uppercase().as_str() {
        "META_CLOUD" => "META_CLOUD",
        "FONNTE" => "FONNTE",
        "WABLAS" => "WABLAS",
        _ => "WA_WEB",
    }
}

pub fn format_wa_message(template_text: &str, payload: &WaQueuePayload) -> String {
    fn non_empty(v: &str) -> &str {
        if v.is_empty() {
            "-"
        } else {
            v
        }
    }
    template_text
        .replace("{nama}", non_empty(&payload.nama))
        .replace("{kelas}", non_empty(&payload.kelas))
        .replace("{tanggal}", non_empty(&payload.tanggal))
        .replace("{jam_masuk}", non_empty(&payload.jam_masuk))
        .replace("{jam_keluar}", non_empty(&payload.jam_keluar))
        .replace("{status}", non_empty(&payload.status))
}

pub fn check_wa_account_quota(status: &str, daily_count: i64, hourly_count: i64) -> bool {
    let upper = status.trim().to_ascii_uppercase();
    if upper == "PAUSED" || upper == "BANNED" {
        return false;
    }
    let (max_daily, max_hourly) = if upper == "WARMUP" {
        (20, 10)
    } else {
        (800, 150)
    };
    daily_count < max_daily && hourly_count < max_hourly
}

pub fn apply_wa_quota_reset_if_due(
    acc: &mut WaAccountRecord,
    now_wib_datetime: &str,
) -> bool {
    let cur_date = now_wib_datetime.get(..10).unwrap_or(now_wib_datetime);
    let cur_hour = now_wib_datetime.get(..13).unwrap_or(now_wib_datetime);
    let prev = acc.last_reset_at.as_str();
    let prev_date = prev.get(..10).unwrap_or("");
    let prev_hour = prev.get(..13).unwrap_or("");

    if prev.is_empty() || prev_date != cur_date {
        acc.daily_count = 0;
        acc.hourly_count = 0;
        acc.last_reset_at = now_wib_datetime.to_string();
        return true;
    }
    if prev_hour != cur_hour {
        acc.hourly_count = 0;
        acc.last_reset_at = now_wib_datetime.to_string();
        return true;
    }
    false
}

pub fn select_next_wa_account_round_robin<'a>(
    accounts: &'a [WaAccountRecord],
    last_used_account_id: Option<i64>,
    require_qr_connected: bool,
) -> (Option<&'a WaAccountRecord>, Vec<&'a WaAccountRecord>, Option<i64>) {
    let mut eligible: Vec<&'a WaAccountRecord> = accounts
        .iter()
        .filter(|a| {
            (!require_qr_connected || a.qr_connected)
                && check_wa_account_quota(&a.status, a.daily_count, a.hourly_count)
        })
        .collect();
    eligible.sort_by_key(|a| a.id);

    if eligible.is_empty() {
        return (None, Vec::new(), last_used_account_id);
    }

    let start_idx = match last_used_account_id {
        Some(last_id) => eligible
            .iter()
            .position(|a| a.id > last_id)
            .unwrap_or(0),
        None => 0,
    };

    let mut ordered = Vec::with_capacity(eligible.len());
    ordered.extend_from_slice(&eligible[start_idx..]);
    ordered.extend_from_slice(&eligible[..start_idx]);
    let selected = ordered.first().copied();
    let next_cursor = selected.map(|a| a.id).or(last_used_account_id);
    (selected, ordered, next_cursor)
}

pub fn escape_csv_cell(raw: &str) -> String {
    raw.replace('"', "\"\"")
}

pub fn build_wa_queue_csv(rows: &[WaQueueRecord]) -> String {
    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push("ID,Tujuan,Siswa,Status,Retry,Terkirim,Error".to_string());
    for q in rows {
        lines.push(format!(
            "{},\"{}\",\"{}\",{},{},\"{}\",\"{}\"",
            q.id,
            escape_csv_cell(&q.phone),
            escape_csv_cell(&q.payload.nama),
            q.status,
            q.retry_count,
            escape_csv_cell(q.sent_at.as_deref().unwrap_or("")),
            escape_csv_cell(q.error_msg.as_deref().unwrap_or("")),
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_acc(id: i64, status: &str, qr: bool, daily: i64, hourly: i64) -> WaAccountRecord {
        WaAccountRecord {
            id,
            provider: "WA_WEB".to_string(),
            label: format!("WA {id}"),
            phone_number: format!("62811111{id}"),
            api_key: String::new(),
            status: status.to_string(),
            daily_count: daily,
            hourly_count: hourly,
            last_reset_at: "2026-11-30 07:00:00".to_string(),
            created_at: "2026-11-30T00:00:00Z".to_string(),
            qr_connected: qr,
            gateway_account_id: Some(id),
            last_error: None,
        }
    }

    #[test]
    fn test_clean_phone_digits_normalization() {
        assert_eq!(clean_phone_digits("0812-3456-7890"), "6281234567890");
        assert_eq!(clean_phone_digits("8123456789"), "628123456789");
        assert_eq!(clean_phone_digits("+62 813 1234 5678"), "6281312345678");
        assert_eq!(clean_phone_digits("abc"), "");
    }

    #[test]
    fn test_format_wa_message_and_quota() {
        let payload = WaQueuePayload {
            nama: "Raka".to_string(),
            kelas: "XI RPL 1".to_string(),
            tanggal: "2026-11-30".to_string(),
            jam_masuk: "06:55:00".to_string(),
            jam_keluar: String::new(),
            status: "HADIR".to_string(),
        };
        let msg = format_wa_message(
            "{nama} ({kelas}) {tanggal} in={jam_masuk} out={jam_keluar} [{status}]",
            &payload,
        );
        assert_eq!(msg, "Raka (XI RPL 1) 2026-11-30 in=06:55:00 out=- [HADIR]");

        assert!(check_wa_account_quota("WARMUP", 19, 9));
        assert!(!check_wa_account_quota("WARMUP", 20, 0));
        assert!(!check_wa_account_quota("WARMUP", 0, 10));
        assert!(check_wa_account_quota("ACTIVE", 799, 149));
        assert!(!check_wa_account_quota("ACTIVE", 800, 0));
        assert!(!check_wa_account_quota("PAUSED", 0, 0));
        assert!(!check_wa_account_quota("BANNED", 0, 0));
    }

    #[test]
    fn test_quota_reset_and_round_robin() {
        let mut acc = mk_acc(1, "WARMUP", true, 18, 9);
        assert!(!apply_wa_quota_reset_if_due(&mut acc, "2026-11-30 07:45:00"));
        assert!(apply_wa_quota_reset_if_due(&mut acc, "2026-11-30 08:05:00"));
        assert_eq!(acc.daily_count, 18);
        assert_eq!(acc.hourly_count, 0);

        assert!(apply_wa_quota_reset_if_due(&mut acc, "2026-12-01 06:00:00"));
        assert_eq!(acc.daily_count, 0);
        assert_eq!(acc.hourly_count, 0);

        let list = vec![
            mk_acc(5, "ACTIVE", true, 0, 0),
            mk_acc(2, "PAUSED", true, 0, 0),
            mk_acc(3, "ACTIVE", false, 0, 0),
            mk_acc(1, "WARMUP", true, 0, 0),
            mk_acc(9, "ACTIVE", true, 0, 0),
        ];

        let (sel1, ord1, cur1) = select_next_wa_account_round_robin(&list, None, true);
        assert_eq!(sel1.unwrap().id, 1);
        assert_eq!(ord1.iter().map(|a| a.id).collect::<Vec<_>>(), vec![1, 5, 9]);
        assert_eq!(cur1, Some(1));

        let (sel2, ord2, cur2) = select_next_wa_account_round_robin(&list, cur1, true);
        assert_eq!(sel2.unwrap().id, 5);
        assert_eq!(ord2.iter().map(|a| a.id).collect::<Vec<_>>(), vec![5, 9, 1]);
        assert_eq!(cur2, Some(5));

        let (sel3, _, _) = select_next_wa_account_round_robin(&list, Some(9), true);
        assert_eq!(sel3.unwrap().id, 1);
    }
}
