use std::{
    collections::HashMap,
    io::Cursor,
};

use anyhow::{anyhow, Result};
use calamine::{open_workbook_auto_from_rs, Data, Reader};
use chrono::{DateTime, NaiveDate};
use rust_xlsxwriter::Workbook;

#[derive(Debug, Clone)]
pub enum ImportCell {
    Text(String),
    Number(f64),
    DateYmd(String),
    Empty,
}

impl ImportCell {
    pub fn to_trimmed_string(&self) -> String {
        match self {
            ImportCell::Text(s) => s.trim().to_string(),
            ImportCell::Number(n) => {
                if !n.is_finite() {
                    String::new()
                } else if (*n - n.trunc()).abs() < 1e-9 && *n >= (i64::MIN as f64) && *n <= (i64::MAX as f64) {
                    format!("{}", n.trunc() as i64)
                } else {
                    format!("{n}")
                }
            }
            ImportCell::DateYmd(s) => s.trim().to_string(),
            ImportCell::Empty => String::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.to_trimmed_string().is_empty()
    }
}

pub fn normalize_header(raw: &str) -> String {
    let upper = raw.trim().to_ascii_uppercase();
    let mut out = String::with_capacity(upper.len());
    let mut prev_underscore = false;
    for ch in upper.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_underscore = false;
        } else if !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    out.trim_matches('_').to_string()
}

pub fn normalize_excel_birth_date(cell: &ImportCell) -> Option<String> {
    match cell {
        ImportCell::Empty => None,
        ImportCell::DateYmd(ymd) => {
            NaiveDate::parse_from_str(ymd.trim(), "%Y-%m-%d")
                .ok()
                .map(|d| d.format("%Y-%m-%d").to_string())
        }
        ImportCell::Number(val) => serial_to_ymd(*val),
        ImportCell::Text(raw) => parse_birth_date_str(raw),
    }
}

fn serial_to_ymd(raw: f64) -> Option<String> {
    if !raw.is_finite() || raw <= 1000.0 || raw >= 2_958_466.0 {
        return None;
    }
    let utc_ms = ((raw - 25569.0) * 86_400_000.0).round() as i64;
    DateTime::from_timestamp_millis(utc_ms)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
}

fn parse_birth_date_str(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
        if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
            return Some(d.format("%Y-%m-%d").to_string());
        }
        return None;
    }

    // DD/MM/YYYY atau D/M/YYYY atau DD-MM-YYYY
    for sep in ['/', '-'] {
        let parts: Vec<&str> = s.split(sep).collect();
        if parts.len() == 3 && parts[2].len() == 4 {
            if let (Ok(dd), Ok(mm), Ok(yyyy)) = (
                parts[0].trim().parse::<u32>(),
                parts[1].trim().parse::<u32>(),
                parts[2].trim().parse::<i32>(),
            ) {
                if let Some(d) = NaiveDate::from_ymd_opt(yyyy, mm, dd) {
                    return Some(d.format("%Y-%m-%d").to_string());
                }
                return None;
            }
        }
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.date_naive().format("%Y-%m-%d").to_string());
    }
    if s.len() >= 10 && s.as_bytes().get(10) == Some(&b'T') {
        if let Ok(d) = NaiveDate::parse_from_str(&s[..10], "%Y-%m-%d") {
            return Some(d.format("%Y-%m-%d").to_string());
        }
    }
    if let Ok(num) = s.parse::<f64>() {
        if num > 1000.0 {
            return serial_to_ymd(num);
        }
    }
    None
}

pub fn normalize_wa_phone(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return String::new();
    }
    if let Some(rest) = digits.strip_prefix('0') {
        format!("62{rest}")
    } else if digits.starts_with('8') {
        format!("62{digits}")
    } else {
        digits
    }
}

pub fn normalize_student_status(raw: &str) -> &'static str {
    let collapsed = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .to_ascii_uppercase();
    match collapsed.as_str() {
        "PKL" => "PKL",
        "LULUS" => "LULUS",
        "CUTI" => "CUTI",
        "IZIN_PANJANG" => "IZIN_PANJANG",
        _ => "AKTIF",
    }
}

pub fn parse_kelas_hierarchy(kelas_name: &str) -> (String, String, String) {
    let clean = kelas_name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let parts: Vec<&str> = clean.split(' ').collect();
    let tingkat = parts
        .first()
        .map(|s| s.to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "X".to_string());
    let jurusan_kode = parts
        .get(1)
        .map(|s| {
            s.to_ascii_uppercase()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "UMUM".to_string());
    (tingkat, jurusan_kode, clean)
}

fn tingkat_rank(tingkat: &str) -> i32 {
    match tingkat.trim().to_ascii_uppercase().as_str() {
        "X" | "10" => 10,
        "XI" | "11" => 11,
        "XII" | "12" => 12,
        "XIII" | "13" => 13,
        _ => 0,
    }
}

pub fn classify_academic_transition(
    old_kelas_nama: Option<&str>,
    new_kelas_nama: &str,
    new_status: &str,
) -> &'static str {
    let Some(old_nama) = old_kelas_nama else {
        return "BARU";
    };
    if new_status == "LULUS" {
        return "LULUS";
    }
    let (old_tingkat, _, old_clean) = parse_kelas_hierarchy(old_nama);
    let (new_tingkat, _, new_clean) = parse_kelas_hierarchy(new_kelas_nama);
    let r_old = tingkat_rank(&old_tingkat);
    let r_new = tingkat_rank(&new_tingkat);
    if r_old > 0 && r_new > r_old {
        return "NAIK_KELAS";
    }
    if !old_clean.eq_ignore_ascii_case(&new_clean) {
        return "PINDAH_KELAS";
    }
    "TINGGAL_KELAS"
}

pub fn build_import_template_xlsx(
    kelas: &[(String, String, i64, String)],       // (nama, tingkat, jurusan_id, shift)
    jurusans: &HashMap<i64, (String, String)>,      // id -> (kode, nama)
) -> Result<Vec<u8>> {
    let sample_kelas_1 = kelas
        .first()
        .map(|k| k.0.clone())
        .unwrap_or_else(|| "X TKJ 1".to_string());
    let sample_kelas_2 = kelas
        .get(1)
        .map(|k| k.0.clone())
        .unwrap_or_else(|| "XI RPL 1".to_string());

    let mut wb = Workbook::new();

    {
        let ws = wb.add_worksheet();
        ws.set_name("Data_Siswa")?;
        let headers = [
            "NIS",
            "NISN",
            "Nama",
            "Nickname",
            "Kelas",
            "Tanggal_Lahir",
            "Status",
            "WA_Ortu",
        ];
        for (col, h) in headers.iter().enumerate() {
            ws.write_string(0, col as u16, *h)?;
        }
        let widths = [12.0, 15.0, 24.0, 14.0, 14.0, 15.0, 14.0, 16.0];
        for (col, w) in widths.iter().enumerate() {
            ws.set_column_width(col as u16, *w)?;
        }

        let row1 = [
            "2402001",
            "0091234501",
            "Ahmad Fauzan",
            "Fauzan",
            sample_kelas_1.as_str(),
            "2009-04-12",
            "AKTIF",
            "081234567890",
        ];
        for (col, v) in row1.iter().enumerate() {
            ws.write_string(1, col as u16, *v)?;
        }

        let row2 = [
            "2402002",
            "0091234502",
            "Nabila Putri",
            "Nabila",
            sample_kelas_2.as_str(),
            "2008-11-23",
            "AKTIF",
            "6281298765432",
        ];
        for (col, v) in row2.iter().enumerate() {
            ws.write_string(2, col as u16, *v)?;
        }
    }

    {
        let ws_ref = wb.add_worksheet();
        ws_ref.set_name("Referensi_Kelas")?;
        let ref_headers = ["Kelas", "Tingkat", "Kode_Jurusan", "Nama_Jurusan", "Shift"];
        for (col, h) in ref_headers.iter().enumerate() {
            ws_ref.write_string(0, col as u16, *h)?;
        }
        let ref_widths = [15.0, 10.0, 14.0, 28.0, 10.0];
        for (col, w) in ref_widths.iter().enumerate() {
            ws_ref.set_column_width(col as u16, *w)?;
        }
        for (idx, (nama, tingkat, jur_id, shift)) in kelas.iter().enumerate() {
            let row_idx = (idx + 1) as u32;
            let (kode, jur_nama) = jurusans
                .get(jur_id)
                .map(|(k, n)| (k.as_str(), n.as_str()))
                .unwrap_or(("-", "-"));
            ws_ref.write_string(row_idx, 0, nama)?;
            ws_ref.write_string(row_idx, 1, tingkat)?;
            ws_ref.write_string(row_idx, 2, kode)?;
            ws_ref.write_string(row_idx, 3, jur_nama)?;
            ws_ref.write_string(row_idx, 4, shift)?;
        }
    }

    Ok(wb.save_to_buffer()?)
}

pub enum ParsedTabular {
    Ok(Vec<HashMap<String, ImportCell>>),
    EmptyWorkbook,
}

pub fn parse_tabular_import(bytes: &[u8]) -> Result<ParsedTabular> {
    if bytes.is_empty() {
        return Err(anyhow!("File kosong."));
    }

    // 1. Coba baca sebagai Excel (.xlsx / .xls / .xlsb / .ods) via calamine
    if let Ok(mut workbook) = open_workbook_auto_from_rs(Cursor::new(bytes)) {
        let sheets = workbook.sheet_names();
        let Some(first_sheet) = sheets.first() else {
            return Ok(ParsedTabular::EmptyWorkbook);
        };
        let range = workbook
            .worksheet_range(first_sheet)
            .map_err(|e| anyhow!("Gagal membaca sheet '{first_sheet}': {e}"))?;

        let mut rows_iter = range.rows();
        let Some(header_row) = rows_iter.next() else {
            return Ok(ParsedTabular::Ok(Vec::new()));
        };
        let headers: Vec<String> = header_row
            .iter()
            .map(|c| normalize_header(&calamine_cell_to_import(c).to_trimmed_string()))
            .collect();

        let mut out = Vec::new();
        for row in rows_iter {
            let mut map = HashMap::new();
            for (col_idx, h) in headers.iter().enumerate() {
                if h.is_empty() {
                    continue;
                }
                let cell = row
                    .get(col_idx)
                    .map(calamine_cell_to_import)
                    .unwrap_or(ImportCell::Empty);
                map.insert(h.clone(), cell);
            }
            out.push(map);
        }
        return Ok(ParsedTabular::Ok(out));
    }

    // 2. Jika bukan Excel biner valid, cek apakah CSV UTF-8
    // Tolak jika file tampak seperti biner (ZIP PK\x03\x04 / OLE2 / null bytes) yang rusak
    if bytes.contains(&0) {
        return Err(anyhow!("Format Excel biner rusak atau tidak didukung."));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| anyhow!("File bukan Excel atau CSV UTF-8 yang valid."))?;
    let clean_text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let parsed_rows = parse_csv_rows(clean_text);
    if parsed_rows.is_empty() {
        return Ok(ParsedTabular::Ok(Vec::new()));
    }
    let headers: Vec<String> = parsed_rows[0]
        .iter()
        .map(|h| normalize_header(h))
        .collect();
    let mut out = Vec::new();
    for row in parsed_rows.into_iter().skip(1) {
        let mut map = HashMap::new();
        for (idx, h) in headers.iter().enumerate() {
            if h.is_empty() {
                continue;
            }
            let val = row.get(idx).cloned().unwrap_or_default();
            let cell = if val.trim().is_empty() {
                ImportCell::Empty
            } else {
                ImportCell::Text(val)
            };
            map.insert(h.clone(), cell);
        }
        out.push(map);
    }
    Ok(ParsedTabular::Ok(out))
}

fn calamine_cell_to_import(data: &Data) -> ImportCell {
    match data {
        Data::Empty => ImportCell::Empty,
        Data::String(s) => {
            if s.trim().is_empty() {
                ImportCell::Empty
            } else {
                ImportCell::Text(s.clone())
            }
        }
        Data::Int(i) => ImportCell::Number(*i as f64),
        Data::Float(f) => ImportCell::Number(*f),
        Data::Bool(b) => ImportCell::Text(if *b { "true" } else { "false" }.to_string()),
        Data::DateTime(dt) => {
            let (y, m, d, _, _, _, _) = dt.to_ymd_hms_milli();
            if let Some(nd) = NaiveDate::from_ymd_opt(y as i32, m as u32, d as u32) {
                ImportCell::DateYmd(nd.format("%Y-%m-%d").to_string())
            } else {
                ImportCell::Number(dt.as_f64())
            }
        }
        Data::DateTimeIso(s) | Data::DurationIso(s) => ImportCell::Text(s.clone()),
        Data::Error(_) => ImportCell::Empty,
    }
}

fn detect_csv_delimiter(first_line: &str) -> char {
    let mut in_quotes = false;
    let mut commas = 0usize;
    let mut semis = 0usize;
    for ch in first_line.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => commas += 1,
            ';' if !in_quotes => semis += 1,
            _ => {}
        }
    }
    if semis > commas { ';' } else { ',' }
}

fn parse_csv_rows(input: &str) -> Vec<Vec<String>> {
    let first_non_empty = input.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let delim = detect_csv_delimiter(first_non_empty);

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delim {
            current_row.push(std::mem::take(&mut field));
        } else if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            current_row.push(std::mem::take(&mut field));
            if current_row.iter().any(|c| !c.trim().is_empty()) {
                rows.push(std::mem::take(&mut current_row));
            } else {
                current_row.clear();
            }
        } else if ch == '\n' {
            current_row.push(std::mem::take(&mut field));
            if current_row.iter().any(|c| !c.trim().is_empty()) {
                rows.push(std::mem::take(&mut current_row));
            } else {
                current_row.clear();
            }
        } else {
            field.push(ch);
        }
    }

    if !field.is_empty() || !current_row.is_empty() {
        current_row.push(field);
        if current_row.iter().any(|c| !c.trim().is_empty()) {
            rows.push(current_row);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_birth_date_wa_phone_and_transition_helpers() {
        assert_eq!(
            normalize_excel_birth_date(&ImportCell::Text("12/04/2009".to_string())).as_deref(),
            Some("2009-04-12")
        );
        assert_eq!(
            normalize_excel_birth_date(&ImportCell::Text("2008-11-23".to_string())).as_deref(),
            Some("2008-11-23")
        );
        // Excel serial 39915 => 2009-04-12
        assert_eq!(
            normalize_excel_birth_date(&ImportCell::Number(39915.0)).as_deref(),
            Some("2009-04-12")
        );
        assert_eq!(
            normalize_excel_birth_date(&ImportCell::Text("31/02/2009".to_string())),
            None
        );

        assert_eq!(normalize_wa_phone("0812-3456-7890"), "6281234567890");
        assert_eq!(normalize_wa_phone("81298765432"), "6281298765432");
        assert_eq!(normalize_wa_phone("+62 813 111 222"), "62813111222");

        assert_eq!(normalize_student_status("izin panjang"), "IZIN_PANJANG");
        assert_eq!(normalize_student_status("LULUS"), "LULUS");
        assert_eq!(normalize_student_status("unknown"), "AKTIF");

        assert_eq!(
            parse_kelas_hierarchy("  xi   rpl  2 "),
            ("XI".to_string(), "RPL".to_string(), "xi rpl 2".to_string())
        );

        assert_eq!(
            classify_academic_transition(Some("X TKJ 1"), "XI TKJ 1", "AKTIF"),
            "NAIK_KELAS"
        );
        assert_eq!(
            classify_academic_transition(Some("XI TKJ 1"), "XI TKJ 2", "AKTIF"),
            "PINDAH_KELAS"
        );
        assert_eq!(
            classify_academic_transition(Some("XI TKJ 1"), "XI TKJ 1", "AKTIF"),
            "TINGGAL_KELAS"
        );
        assert_eq!(
            classify_academic_transition(Some("XII MM 1"), "XII MM 1", "LULUS"),
            "LULUS"
        );
    }

    #[test]
    fn test_template_xlsx_roundtrip_with_calamine() {
        let mut jur = HashMap::new();
        jur.insert(1, ("TKJ".to_string(), "Teknik Komputer & Jaringan".to_string()));
        let kelas = vec![
            ("X TKJ 1".to_string(), "X".to_string(), 1, "PAGI".to_string()),
            ("XI RPL 1".to_string(), "XI".to_string(), 1, "PAGI".to_string()),
        ];

        let xlsx = build_import_template_xlsx(&kelas, &jur).unwrap();
        let ParsedTabular::Ok(rows) = parse_tabular_import(&xlsx).unwrap() else {
            panic!("Expected parsed rows");
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get("NIS").unwrap().to_trimmed_string(), "2402001");
        assert_eq!(rows[0].get("NAMA").unwrap().to_trimmed_string(), "Ahmad Fauzan");
        assert_eq!(rows[1].get("KELAS").unwrap().to_trimmed_string(), "XI RPL 1");
    }

    #[test]
    fn test_csv_semicolon_and_quotes_parsing() {
        let csv = "\u{feff}NIS;NISN;Nama Lengkap;Kelas;Tanggal Lahir;WA Ortu\n2401;0091;\"Budi, Santoso\";X TKJ 1;15/05/2009;0812345\n";
        let ParsedTabular::Ok(rows) = parse_tabular_import(csv.as_bytes()).unwrap() else {
            panic!("Expected CSV rows");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("NAMA_LENGKAP").unwrap().to_trimmed_string(), "Budi, Santoso");
        assert_eq!(
            normalize_excel_birth_date(rows[0].get("TANGGAL_LAHIR").unwrap()).as_deref(),
            Some("2009-05-15")
        );
    }
}
