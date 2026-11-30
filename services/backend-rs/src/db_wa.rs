use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};

use crate::{
    db::DbPool,
    db_attendance::load_settings_tx,
    wa::{
        apply_wa_quota_reset_if_due, normalize_wa_provider, WaAccountRecord, WaQueuePayload,
        WaQueueRecord, WaTemplateRecord,
    },
};

fn read_wa_account_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WaAccountRecord> {
    let raw_provider: String = row.get(1)?;
    Ok(WaAccountRecord {
        id: row.get(0)?,
        provider: normalize_wa_provider(&raw_provider).to_string(),
        label: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        phone_number: row.get(3)?,
        api_key: row.get(4)?,
        status: row.get(5)?,
        daily_count: row.get(6)?,
        hourly_count: row.get(7)?,
        last_reset_at: row.get(8)?,
        created_at: row.get(9)?,
        qr_connected: row.get::<_, i64>(10)? != 0,
        gateway_account_id: row.get(11)?,
        last_error: row.get(12)?,
    })
}

fn read_wa_account_by_id_conn(conn: &Connection, id: i64) -> anyhow::Result<Option<WaAccountRecord>> {
    conn.query_row(
        "SELECT id, provider, label, phone_number, api_key, status, daily_count,
                hourly_count, last_reset_at, created_at, qr_connected, gateway_account_id, last_error
         FROM wa_accounts WHERE id = ?1",
        params![id],
        read_wa_account_row,
    )
    .optional()
    .map_err(Into::into)
}

impl DbPool {
    pub fn list_wa_accounts(&self) -> anyhow::Result<Vec<WaAccountRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, provider, label, phone_number, api_key, status, daily_count,
                        hourly_count, last_reset_at, created_at, qr_connected, gateway_account_id, last_error
                 FROM wa_accounts ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], read_wa_account_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    pub fn get_wa_account(&self, id: i64) -> anyhow::Result<Option<WaAccountRecord>> {
        self.with_conn(|conn| read_wa_account_by_id_conn(&conn, id))
    }

    pub fn create_wa_account(
        &self,
        phone_input: &str,
        label_input: &str,
        now_wib_datetime: &str,
    ) -> anyhow::Result<WaAccountRecord> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let settings = load_settings_tx(&tx)?;
            let provider = normalize_wa_provider(
                settings
                    .get("wa_provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or("WA_WEB"),
            );
            let existing_count: i64 =
                tx.query_row("SELECT COUNT(*) FROM wa_accounts", [], |r| r.get(0))?;

            let raw_input = if !phone_input.trim().is_empty() {
                phone_input.trim().to_string()
            } else {
                label_input.trim().to_string()
            };
            let digits: String = raw_input.chars().filter(|c| c.is_ascii_digit()).collect();
            let phone_number = if digits.len() >= 9 {
                digits.clone()
            } else if !raw_input.is_empty() {
                raw_input.clone()
            } else {
                format!("WA Sekolah {}", existing_count + 1)
            };
            let label = if !label_input.trim().is_empty() {
                label_input.trim().to_string()
            } else if digits.len() >= 9 {
                format!("WA {digits}")
            } else {
                phone_number.clone()
            };

            let next_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) + 1 FROM wa_accounts",
                [],
                |r| r.get(0),
            )?;
            let created_at = Utc::now().to_rfc3339();

            tx.execute(
                "INSERT INTO wa_accounts (
                    id, provider, label, phone_number, api_key, status,
                    daily_count, hourly_count, last_reset_at, created_at,
                    qr_connected, gateway_account_id, last_error
                ) VALUES (?1, ?2, ?3, ?4, '', 'WARMUP', 0, 0, ?5, ?6, 0, NULL, NULL)",
                params![next_id, provider, label, phone_number, now_wib_datetime, created_at],
            )?;
            let acc = read_wa_account_by_id_conn(&tx, next_id)?
                .ok_or_else(|| anyhow::anyhow!("Akun WA gagal dibuat"))?;
            tx.commit()?;
            Ok(acc)
        })
    }

    pub fn update_wa_account_gateway_id(
        &self,
        id: i64,
        gateway_account_id: Option<i64>,
        last_error: Option<&str>,
    ) -> anyhow::Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE wa_accounts
                 SET gateway_account_id = ?2, last_error = ?3
                 WHERE id = ?1",
                params![id, gateway_account_id, last_error],
            )?;
            Ok(())
        })
    }

    pub fn sync_wa_account_pairing(
        &self,
        id: i64,
        is_connected: bool,
        is_disconnected: bool,
        linked_phone: Option<&str>,
        last_error: Option<&str>,
    ) -> anyhow::Result<Option<(bool, String)>> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let Some(mut acc) = read_wa_account_by_id_conn(&tx, id)? else {
                return Ok(None);
            };

            let mut transitioned_connected = false;
            if is_connected {
                if !acc.qr_connected {
                    acc.qr_connected = true;
                    transitioned_connected = true;
                }
                if let Some(lp) = linked_phone.filter(|s| !s.trim().is_empty()) {
                    if acc.phone_number.is_empty()
                        || acc.phone_number.starts_with("WA ")
                        || acc.phone_number.starts_with("628000")
                    {
                        acc.phone_number = lp.trim().to_string();
                        transitioned_connected = true;
                    }
                }
                acc.last_error = None;
            } else {
                if is_disconnected && acc.qr_connected {
                    acc.qr_connected = false;
                }
                acc.last_error = last_error.map(|s| s.to_string());
            }

            tx.execute(
                "UPDATE wa_accounts
                 SET qr_connected = ?2, phone_number = ?3, last_error = ?4
                 WHERE id = ?1",
                params![
                    id,
                    i64::from(acc.qr_connected),
                    acc.phone_number,
                    acc.last_error
                ],
            )?;
            tx.commit()?;
            Ok(Some((transitioned_connected, acc.phone_number)))
        })
    }

    pub fn update_wa_account_status(
        &self,
        id: i64,
        next_status: &str,
    ) -> anyhow::Result<Option<WaAccountRecord>> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let Some(mut acc) = read_wa_account_by_id_conn(&tx, id)? else {
                return Ok(None);
            };
            acc.status = next_status.to_string();
            if next_status != "PAUSED" {
                acc.last_error = None;
            }
            tx.execute(
                "UPDATE wa_accounts SET status = ?2, last_error = ?3 WHERE id = ?1",
                params![id, acc.status, acc.last_error],
            )?;
            tx.commit()?;
            Ok(Some(acc))
        })
    }

    pub fn delete_wa_account(&self, id: i64) -> anyhow::Result<Option<WaAccountRecord>> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let Some(acc) = read_wa_account_by_id_conn(&tx, id)? else {
                return Ok(None);
            };
            tx.execute("DELETE FROM wa_accounts WHERE id = ?1", params![id])?;
            tx.commit()?;
            Ok(Some(acc))
        })
    }

    pub fn mark_wa_account_connected(&self, id: i64) -> anyhow::Result<Option<WaAccountRecord>> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            if read_wa_account_by_id_conn(&tx, id)?.is_none() {
                return Ok(None);
            }
            tx.execute(
                "UPDATE wa_accounts SET qr_connected = 1, last_error = NULL WHERE id = ?1",
                params![id],
            )?;
            let updated = read_wa_account_by_id_conn(&tx, id)?;
            tx.commit()?;
            Ok(updated)
        })
    }

    pub fn reset_wa_quotas_if_due(&self, now_wib_datetime: &str) -> anyhow::Result<bool> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let accounts = {
                let mut stmt = tx.prepare(
                    "SELECT id, provider, label, phone_number, api_key, status, daily_count,
                            hourly_count, last_reset_at, created_at, qr_connected, gateway_account_id, last_error
                     FROM wa_accounts ORDER BY id ASC",
                )?;
                let rows = stmt
                    .query_map([], read_wa_account_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let mut changed = false;
            for mut acc in accounts {
                if apply_wa_quota_reset_if_due(&mut acc, now_wib_datetime) {
                    changed = true;
                    tx.execute(
                        "UPDATE wa_accounts SET daily_count = ?2, hourly_count = ?3, last_reset_at = ?4 WHERE id = ?1",
                        params![acc.id, acc.daily_count, acc.hourly_count, acc.last_reset_at],
                    )?;
                }
            }
            tx.commit()?;
            Ok(changed)
        })
    }

    pub fn record_wa_account_send_outcome(
        &self,
        account_id: i64,
        increment_usage: bool,
        mark_disconnected: bool,
        last_error: Option<&str>,
    ) -> anyhow::Result<()> {
        self.with_conn(|conn| {
            if increment_usage {
                conn.execute(
                    "UPDATE wa_accounts
                     SET daily_count = daily_count + 1,
                         hourly_count = hourly_count + 1,
                         last_error = NULL
                     WHERE id = ?1",
                    params![account_id],
                )?;
            } else if mark_disconnected {
                conn.execute(
                    "UPDATE wa_accounts
                     SET qr_connected = 0, last_error = ?2
                     WHERE id = ?1",
                    params![account_id, last_error],
                )?;
            }
            Ok(())
        })
    }

    pub fn insert_manual_test_queue(
        &self,
        phone: &str,
        sent: bool,
        now_wib_datetime: &str,
        date_str: &str,
        error_msg: Option<&str>,
    ) -> anyhow::Result<i64> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let next_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM wa_queue", [], |r| {
                    r.get(0)
                })?;
            let payload_json = serde_json::to_string(&WaQueuePayload {
                nama: "Tes Manual".to_string(),
                kelas: "-".to_string(),
                tanggal: date_str.to_string(),
                jam_masuk: "-".to_string(),
                jam_keluar: "-".to_string(),
                status: "TEST".to_string(),
            })?;
            let status = if sent { "SENT" } else { "FAILED" };
            let sent_at = if sent { Some(now_wib_datetime) } else { None };
            tx.execute(
                "INSERT INTO wa_queue (id, student_id, phone, payload_json, status, retry_count, scheduled_at, sent_at, error_msg)
                 VALUES (?1, NULL, ?2, ?3, ?4, 0, ?5, ?6, ?7)",
                params![next_id, phone, payload_json, status, now_wib_datetime, sent_at, error_msg],
            )?;
            tx.commit()?;
            Ok(next_id)
        })
    }

    pub fn update_wa_template(&self, id: i64, template_text: &str) -> anyhow::Result<bool> {
        self.with_conn(|conn| {
            let updated = conn.execute(
                "UPDATE wa_templates SET template_text = ?2 WHERE id = ?1",
                params![id, template_text],
            )?;
            Ok(updated > 0)
        })
    }

    pub fn retry_wa_queue_item(&self, id: i64) -> anyhow::Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE wa_queue SET status = 'PENDING', retry_count = 0, error_msg = NULL WHERE id = ?1",
                params![id],
            )?;
            Ok(())
        })
    }

    pub fn list_wa_queue_for_export(&self) -> anyhow::Result<Vec<WaQueueRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, student_id, phone, payload_json, status, retry_count, scheduled_at, sent_at, error_msg
                 FROM wa_queue ORDER BY id DESC LIMIT 2000",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let payload_raw: String = r.get(3)?;
                    let payload: WaQueuePayload =
                        serde_json::from_str(&payload_raw).unwrap_or_default();
                    Ok(WaQueueRecord {
                        id: r.get(0)?,
                        student_id: r.get(1)?,
                        phone: r.get(2)?,
                        payload,
                        status: r.get(4)?,
                        retry_count: r.get(5)?,
                        scheduled_at: r.get(6)?,
                        sent_at: r.get(7)?,
                        error_msg: r.get(8)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    pub fn list_active_wa_templates(&self) -> anyhow::Result<Vec<WaTemplateRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, code, name, template_text, is_active
                 FROM wa_templates WHERE is_active = 1 ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(WaTemplateRecord {
                        id: r.get(0)?,
                        code: r.get(1)?,
                        name: r.get(2)?,
                        template_text: r.get(3)?,
                        is_active: r.get::<_, i64>(4)? != 0,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    pub fn get_wa_dispatch_settings(&self) -> anyhow::Result<(String, String, String, bool)> {
        self.with_conn(|conn| {
            let settings = load_settings_tx(&conn)?;
            let provider = normalize_wa_provider(
                settings
                    .get("wa_provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or("WA_WEB"),
            )
            .to_string();
            let api_key = settings
                .get("wa_api_key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let phone_number_id = settings
                .get("wa_phone_number_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let production_mode = settings
                .get("production_mode")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Ok((provider, api_key, phone_number_id, production_mode))
        })
    }

    pub fn get_next_pending_wa_queue(&self) -> anyhow::Result<Option<WaQueueRecord>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, student_id, phone, payload_json, status, retry_count, scheduled_at, sent_at, error_msg
                 FROM wa_queue
                 WHERE status = 'PENDING'
                 ORDER BY id DESC
                 LIMIT 1",
                [],
                |r| {
                    let payload_raw: String = r.get(3)?;
                    let payload: WaQueuePayload =
                        serde_json::from_str(&payload_raw).unwrap_or_default();
                    Ok(WaQueueRecord {
                        id: r.get(0)?,
                        student_id: r.get(1)?,
                        phone: r.get(2)?,
                        payload,
                        status: r.get(4)?,
                        retry_count: r.get(5)?,
                        scheduled_at: r.get(6)?,
                        sent_at: r.get(7)?,
                        error_msg: r.get(8)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    pub fn finish_wa_queue_job(
        &self,
        queue_id: i64,
        sent: bool,
        sent_at: &str,
        error_msg: Option<&str>,
    ) -> anyhow::Result<String> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let prev_retry: i64 = tx
                .query_row(
                    "SELECT retry_count FROM wa_queue WHERE id = ?1",
                    params![queue_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if sent {
                tx.execute(
                    "UPDATE wa_queue
                     SET status = 'SENT', sent_at = ?2, error_msg = NULL
                     WHERE id = ?1",
                    params![queue_id, sent_at],
                )?;
                tx.commit()?;
                Ok("SENT".to_string())
            } else {
                let next_retry = prev_retry + 1;
                let next_status = if next_retry >= 3 { "FAILED" } else { "PENDING" };
                tx.execute(
                    "UPDATE wa_queue
                     SET status = ?2, retry_count = ?3, error_msg = ?4
                     WHERE id = ?1",
                    params![queue_id, next_status, next_retry, error_msg],
                )?;
                tx.commit()?;
                Ok(next_status.to_string())
            }
        })
    }

    pub fn get_wa_health_stats(&self) -> anyhow::Result<(bool, String, usize, usize)> {
        self.with_conn(|conn| {
            let settings = load_settings_tx(&conn)?;
            let auto_dispatch = settings
                .get("wa_auto_dispatch_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let provider = normalize_wa_provider(
                settings
                    .get("wa_provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or("WA_WEB"),
            )
            .to_string();
            let connected_accounts: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM wa_accounts
                     WHERE qr_connected = 1 AND status NOT IN ('BANNED', 'PAUSED')",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0) as usize;
            let pending_queue: usize = conn
                .query_row(
                    "SELECT COUNT(*) FROM wa_queue WHERE status = 'PENDING'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0) as usize;
            Ok((auto_dispatch, provider, connected_accounts, pending_queue))
        })
    }
}
