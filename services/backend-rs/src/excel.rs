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

pub fn clean_excel_code(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed.strip_prefix('\'').unwrap_or(trimmed).trim().to_string()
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
        ImportCell::DateYmd(ymd) => NaiveDate::parse_from_str(ymd.trim(), "%Y-%m-%d")
            .ok()
            .map(|d| d.format("%Y-%m-%d").to_string()),
        ImportCell::Number(val) => serial_to_ymd(*val),
        ImportCell::Text(raw) => parse_birth_date_str(raw),
    }
}

fn serial_to_ymd(raw: f64) -> Option<String> {
    if !raw.is_finite() || raw <= 1000.0 || raw >= 2_958_466.0 {
        return None;
    }
    let utc_ms = ((raw - 25569.0) * 86_400_000.0).round() as i64;
    DateTime::from_timestamp_millis(utc_ms).map(|dt| dt.format("%Y-%m-%d").to_string())
}

fn month_name_to_num(raw: &str) -> Option<u32> {
    let clean = raw
        .trim()
        .trim_matches(|c: char| !c.is_ascii_alphabetic())
        .to_ascii_lowercase();
    match clean.as_str() {
        "jan" | "januari" | "january" => Some(1),
        "feb" | "februari" | "february" | "peb" | "pebruari" => Some(2),
        "mar" | "maret" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "mei" | "may" => Some(5),
        "jun" | "juni" | "june" => Some(6),
        "jul" | "juli" | "july" => Some(7),
        "agu" | "agust" | "agustus" | "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "okt" | "oktober" | "oct" | "october" => Some(10),
        "nov" | "november" | "nop" | "nopember" => Some(11),
        "des" | "desember" | "dec" | "december" => Some(12),
        _ => None,
    }
}

fn parse_birth_date_str(raw: &str) -> Option<String> {
    let s = clean_excel_code(raw);
    if s.is_empty() {
        return None;
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(&s) {
        return Some(dt.date_naive().format("%Y-%m-%d").to_string());
    }
    if s.len() >= 10 && s.as_bytes().get(10) == Some(&b'T') {
        if let Ok(d) = NaiveDate::parse_from_str(&s[..10], "%Y-%m-%d") {
            return Some(d.format("%Y-%m-%d").to_string());
        }
    }

    // Potong suffix jam bila ada timestamp seperti "2009-04-12 00:00:00" atau "12/04/2009 00:00:00"
    let date_only = if let Some((left, right)) = s.split_once(' ') {
        let r = right.trim();
        if r.contains(':') || r.eq_ignore_ascii_case("wib") {
            left.trim()
        } else {
            s.as_str()
        }
    } else {
        s.as_str()
    };

    // Numeric formats with '/', '-', or '.' separator: YYYY-M-D or D-M-YYYY or D-M-YY
    for sep in ['/', '-', '.'] {
        let parts: Vec<&str> = date_only.split(sep).map(str::trim).collect();
        if parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
            if parts[0].len() == 4 {
                if let (Ok(yyyy), Ok(mm), Ok(dd)) = (
                    parts[0].parse::<i32>(),
                    parts[1].parse::<u32>(),
                    parts[2].parse::<u32>(),
                ) {
                    if (1950..=2035).contains(&yyyy) {
                        if let Some(d) = NaiveDate::from_ymd_opt(yyyy, mm, dd) {
                            return Some(d.format("%Y-%m-%d").to_string());
                        }
                    }
                    return None;
                }
            } else if parts[2].len() == 4 {
                if let (Ok(dd), Ok(mm), Ok(yyyy)) = (
                    parts[0].parse::<u32>(),
                    parts[1].parse::<u32>(),
                    parts[2].parse::<i32>(),
                ) {
                    if (1950..=2035).contains(&yyyy) {
                        if let Some(d) = NaiveDate::from_ymd_opt(yyyy, mm, dd) {
                            return Some(d.format("%Y-%m-%d").to_string());
                        }
                    }
                    return None;
                }
            } else if parts[2].len() == 2 {
                if let (Ok(dd), Ok(mm), Ok(yy)) = (
                    parts[0].parse::<u32>(),
                    parts[1].parse::<u32>(),
                    parts[2].parse::<i32>(),
                ) {
                    let yyyy = if yy >= 50 { 1900 + yy } else { 2000 + yy };
                    if let Some(d) = NaiveDate::from_ymd_opt(yyyy, mm, dd) {
                        return Some(d.format("%Y-%m-%d").to_string());
                    }
                    return None;
                }
            }
        }
    }

    // Format nama bulan Indonesia/Inggris: "14 Mei 2009", "14-Agu-2009", "14 Feb 2009"
    let tokens: Vec<&str> = date_only
        .split(|c: char| c.is_whitespace() || c == '-' || c == '/' || c == ',')
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() == 3 {
        if let (Ok(dd), Some(mm), Ok(yyyy)) = (
            tokens[0].parse::<u32>(),
            month_name_to_num(tokens[1]),
            tokens[2].parse::<i32>(),
        ) {
            if (1950..=2035).contains(&yyyy) {
                if let Some(d) = NaiveDate::from_ymd_opt(yyyy, mm, dd) {
                    return Some(d.format("%Y-%m-%d").to_string());
                }
            }
            return None;
        }
    }

    if let Ok(num) = date_only.parse::<f64>() {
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

fn is_recognized_student_header(normalized: &str) -> bool {
    matches!(
        normalized,
        "NIS"
            | "NO_INDUK"
            | "NIPD"
            | "NOMOR_INDUK"
            | "NO_INDUK_SISWA"
            | "NIS_SISWA"
            | "NISN"
            | "NO_NISN"
            | "NOMOR_NISN"
            | "NAMA"
            | "NAMA_LENGKAP"
            | "NAMA_SISWA"
            | "NAMA_PESERTA_DIDIK"
            | "PESERTA_DIDIK"
            | "FULL_NAME"
            | "NICKNAME"
            | "PANGGILAN"
            | "NAMA_PANGGILAN"
            | "KELAS"
            | "NAMA_KELAS"
            | "ROMBEL"
            | "ROMBONGAN_BELAJAR"
            | "ROMBEL_SAAT_INI"
            | "KELAS_ROMBEL"
            | "KELAS_SAAT_INI"
            | "TANGGAL_LAHIR"
            | "TGL_LAHIR"
            | "LAHIR"
            | "DOB"
            | "BIRTH_DATE"
            | "TGL_LHR"
            | "WA_ORTU"
            | "NO_WA"
            | "NO_WA_ORTU"
            | "WHATSAPP"
            | "HP_ORTU"
            | "NO_HP"
            | "NO_HP_ORTU"
            | "NO_TELP"
            | "TELP_ORTU"
    )
}

fn find_header_row_index<'a, I, S>(rows: I) -> (usize, usize)
where
    I: Iterator<Item = (usize, S)>,
    S: Iterator<Item = String>,
{
    let mut first_non_empty: Option<usize> = None;
    let mut best_idx = 0usize;
    let mut best_score = 0usize;
    let mut inspected_non_empty = 0usize;

    for (idx, cell_iter) in rows {
        let norm_cells: Vec<String> = cell_iter.collect();
        if norm_cells.iter().all(|h| h.is_empty()) {
            continue;
        }
        if first_non_empty.is_none() {
            first_non_empty = Some(idx);
        }
        inspected_non_empty += 1;

        let score = norm_cells
            .iter()
            .filter(|h| is_recognized_student_header(h.as_str()))
            .count();
        if score > best_score {
            best_score = score;
            best_idx = idx;
            if score >= 3 {
                break;
            }
        }
        if inspected_non_empty >= 30 {
            break;
        }
    }

    if best_score >= 2 {
        (best_idx, best_score)
    } else {
        (first_non_empty.unwrap_or(0), best_score)
    }
}

pub fn parse_tabular_import(bytes: &[u8]) -> Result<ParsedTabular> {
    if bytes.is_empty() {
        return Err(anyhow!("File kosong."));
    }

    // 1. Coba baca sebagai Excel (.xlsx / .xls / .xlsb / .ods) via calamine
    if let Ok(mut workbook) = open_workbook_auto_from_rs(Cursor::new(bytes)) {
        let sheets = workbook.sheet_names();
        if sheets.is_empty() {
            return Ok(ParsedTabular::EmptyWorkbook);
        }

        let mut selected: Option<(String, calamine::Range<Data>, usize, usize, bool)> = None;
        for sheet_name in &sheets {
            let Ok(range) = workbook.worksheet_range(sheet_name) else {
                continue;
            };
            if range.is_empty() {
                continue;
            }
            let (hdr_idx, score) = find_header_row_index(range.rows().enumerate().map(|(i, row)| {
                (
                    i,
                    row.iter()
                        .map(|c| normalize_header(&calamine_cell_to_import(c).to_trimmed_string()))
                        .collect::<Vec<_>>()
                        .into_iter(),
                )
            }));
            let is_preferred_name = matches!(
                normalize_header(sheet_name).as_str(),
                "DATA_SISWA" | "SISWA" | "STUDENTS" | "PESERTA_DIDIK"
            );

            let replace = match &selected {
                None => true,
                Some((_, _, _, best_score, best_pref)) => {
                    if is_preferred_name && score >= 2 && (!*best_pref || score > *best_score) {
                        true
                    } else if !*best_pref && score > *best_score && (*best_score < 2 || is_preferred_name) {
                        true
                    } else {
                        false
                    }
                }
            };
            if replace {
                selected = Some((sheet_name.clone(), range, hdr_idx, score, is_preferred_name));
            }
        }

        let Some((_sheet_name, range, header_idx, _score, _pref)) = selected else {
            return Ok(ParsedTabular::Ok(Vec::new()));
        };

        let all_rows: Vec<&[Data]> = range.rows().collect();
        let Some(header_row) = all_rows.get(header_idx) else {
            return Ok(ParsedTabular::Ok(Vec::new()));
        };
        let headers: Vec<String> = header_row
            .iter()
            .map(|c| normalize_header(&calamine_cell_to_import(c).to_trimmed_string()))
            .collect();

        let mut out = Vec::new();
        for (offset, row) in all_rows.iter().skip(header_idx + 1).enumerate() {
            let excel_row_num = header_idx + 1 + offset + 1;
            let mut map = HashMap::new();
            let mut has_any_value = false;
            for (col_idx, h) in headers.iter().enumerate() {
                if h.is_empty() {
                    continue;
                }
                let cell = row
                    .get(col_idx)
                    .map(calamine_cell_to_import)
                    .unwrap_or(ImportCell::Empty);
                if !cell.is_empty() {
                    has_any_value = true;
                    map.insert(h.clone(), cell);
                } else {
                    map.entry(h.clone()).or_insert(ImportCell::Empty);
                }
            }
            if has_any_value {
                map.insert("__ROW_NUM".to_string(), ImportCell::Number(excel_row_num as f64));
                out.push(map);
            }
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

    let (header_idx, _) = find_header_row_index(parsed_rows.iter().enumerate().map(|(i, row)| {
        (
            i,
            row.iter()
                .map(|c| normalize_header(c))
                .collect::<Vec<_>>()
                .into_iter(),
        )
    }));

    let headers: Vec<String> = parsed_rows
        .get(header_idx)
        .map(|row| row.iter().map(|h| normalize_header(h)).collect())
        .unwrap_or_default();

    let mut out = Vec::new();
    for (offset, row) in parsed_rows.into_iter().skip(header_idx + 1).enumerate() {
        let csv_row_num = header_idx + 1 + offset + 1;
        let mut map = HashMap::new();
        let mut has_any_value = false;
        for (idx, h) in headers.iter().enumerate() {
            if h.is_empty() {
                continue;
            }
            let val = row.get(idx).cloned().unwrap_or_default();
            let cell = if val.trim().is_empty() {
                ImportCell::Empty
            } else {
                has_any_value = true;
                ImportCell::Text(val)
            };
            if !cell.is_empty() {
                map.insert(h.clone(), cell);
            } else {
                map.entry(h.clone()).or_insert(ImportCell::Empty);
            }
        }
        if has_any_value {
            map.insert("__ROW_NUM".to_string(), ImportCell::Number(csv_row_num as f64));
            out.push(map);
        }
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

fn detect_csv_delimiter(input: &str) -> char {
    let mut commas = 0usize;
    let mut semis = 0usize;
    let mut tabs = 0usize;
    for line in input.lines().filter(|l| !l.trim().is_empty()).take(10) {
        let mut in_quotes = false;
        for ch in line.chars() {
            match ch {
                '"' => in_quotes = !in_quotes,
                ',' if !in_quotes => commas += 1,
                ';' if !in_quotes => semis += 1,
                '\t' if !in_quotes => tabs += 1,
                _ => {}
            }
        }
    }
    if tabs > semis && tabs > commas {
        '\t'
    } else if semis > commas {
        ';'
    } else {
        ','
    }
}

fn parse_csv_rows(input: &str) -> Vec<Vec<String>> {
    let delim = detect_csv_delimiter(input);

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
        assert_eq!(
            normalize_excel_birth_date(&ImportCell::Text("2009-04-12 00:00:00".to_string())).as_deref(),
            Some("2009-04-12")
        );
        assert_eq!(
            normalize_excel_birth_date(&ImportCell::Text("'2009/4/2".to_string())).as_deref(),
            Some("2009-04-02")
        );
        assert_eq!(
            normalize_excel_birth_date(&ImportCell::Text("14/02/09".to_string())).as_deref(),
            Some("2009-02-14")
        );
        assert_eq!(
            normalize_excel_birth_date(&ImportCell::Text("14 Mei 2009".to_string())).as_deref(),
            Some("2009-05-14")
        );
        assert_eq!(
            normalize_excel_birth_date(&ImportCell::Text("14-Agu-2009".to_string())).as_deref(),
            Some("2009-08-14")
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

        assert_eq!(clean_excel_code("'0091234501"), "0091234501");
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
    fn test_xlsx_cover_sheet_and_title_rows_above_header() {
        let mut wb = Workbook::new();
        let cover = wb.add_worksheet();
        cover.set_name("Petunjuk").unwrap();
        cover.write_string(0, 0, "PETUNJUK PENGISIAN").unwrap();

        let ws = wb.add_worksheet();
        ws.set_name("Data_Siswa").unwrap();
        ws.write_string(0, 0, "PEMERINTAH PROVINSI").unwrap();
        ws.write_string(1, 0, "DAFTAR PESERTA DIDIK SMK").unwrap();
        // Header di baris ke-4 (index 3)
        ws.write_string(3, 0, "NIPD").unwrap();
        ws.write_string(3, 1, "NISN").unwrap();
        ws.write_string(3, 2, "Nama Peserta Didik").unwrap();
        ws.write_string(3, 3, "Rombel Saat Ini").unwrap();
        ws.write_string(3, 4, "Tanggal Lahir").unwrap();

        ws.write_string(4, 0, "'250101").unwrap();
        ws.write_string(4, 1, "'0098811223").unwrap();
        ws.write_string(4, 2, "Siti Aminah").unwrap();
        ws.write_string(4, 3, "X TKJ 1").unwrap();
        ws.write_string(4, 4, "14 Mei 2009").unwrap();

        let bytes = wb.save_to_buffer().unwrap();
        let ParsedTabular::Ok(rows) = parse_tabular_import(&bytes).unwrap() else {
            panic!("Expected parsed rows");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(clean_excel_code(&rows[0].get("NIPD").unwrap().to_trimmed_string()), "250101");
        assert_eq!(rows[0].get("NAMA_PESERTA_DIDIK").unwrap().to_trimmed_string(), "Siti Aminah");
        assert_eq!(
            normalize_excel_birth_date(rows[0].get("TANGGAL_LAHIR").unwrap()).as_deref(),
            Some("2009-05-14")
        );
    }

    #[test]
    fn test_csv_semicolon_title_rows_and_quotes_parsing() {
        let csv = "\u{feff}DAFTAR SISWA SMK\n\nNIS;NISN;Nama Lengkap;Kelas;Tanggal Lahir;WA Ortu\n2401;0091;\"Budi, Santoso\";X TKJ 1;15/05/2009;0812345\n";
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
