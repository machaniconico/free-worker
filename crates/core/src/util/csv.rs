//! 依存ゼロの CSV パーサ/シリアライザ(RFC4180 準拠 + フォーミュラインジェクション対策)。
//! Node 版 `packages/core/src/util/csv.ts` と完全に同じガード/アンガード往復互換を持つ。

use std::collections::HashMap;

pub type CsvRow = HashMap<String, String>;

fn needs_formula_guard(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let bytes = value.as_bytes();
    if bytes[0] == b'\t' || bytes[0] == b'\r' {
        return true;
    }
    // /^[ \t\r]*'*[=+\-@]/
    let mut i = 0;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t' || bytes[i] == b'\r') {
        i += 1;
    }
    while i < bytes.len() && bytes[i] == b'\'' {
        i += 1;
    }
    if i < bytes.len() {
        matches!(bytes[i], b'=' | b'+' | b'-' | b'@')
    } else {
        false
    }
}

fn guard_formula(value: &str) -> String {
    if needs_formula_guard(value) {
        format!("'{value}")
    } else {
        value.to_string()
    }
}

fn unguard_formula(value: &str) -> String {
    if let Some(rest) = value.strip_prefix('\'') {
        if needs_formula_guard(rest) {
            return rest.to_string();
        }
    }
    value.to_string()
}

pub fn parse_csv(text: &str) -> Vec<CsvRow> {
    let records = parse_csv_raw(text);
    if records.is_empty() {
        return Vec::new();
    }
    let header = &records[0];
    let mut rows = Vec::new();
    for cells in records.iter().skip(1) {
        if cells.len() == 1 && cells[0].is_empty() {
            continue;
        }
        let mut row = CsvRow::new();
        for (c, col) in header.iter().enumerate() {
            let val = cells.get(c).cloned().unwrap_or_default();
            row.insert(col.clone(), val);
        }
        rows.push(row);
    }
    rows
}

pub fn parse_csv_raw(input: &str) -> Vec<Vec<String>> {
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);
    let chars: Vec<char> = text.chars().collect();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut field = String::new();
    let mut row: Vec<String> = Vec::new();
    let mut in_quotes = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if in_quotes {
            if ch == '"' {
                if chars.get(i + 1) == Some(&'"') {
                    field.push('"');
                    i += 2;
                    continue;
                }
                in_quotes = false;
                i += 1;
                continue;
            }
            field.push(ch);
            i += 1;
            continue;
        }
        if ch == '"' {
            in_quotes = true;
            i += 1;
            continue;
        }
        if ch == ',' {
            row.push(unguard_formula(&field));
            field.clear();
            i += 1;
            continue;
        }
        if ch == '\r' {
            i += 1;
            continue;
        }
        if ch == '\n' {
            row.push(unguard_formula(&field));
            rows.push(std::mem::take(&mut row));
            field.clear();
            i += 1;
            continue;
        }
        field.push(ch);
        i += 1;
    }

    if !field.is_empty() || !row.is_empty() {
        row.push(unguard_formula(&field));
        rows.push(row);
    }
    rows
}

pub fn serialize_csv(rows: &[CsvRow], columns: Option<&[&str]>, bom: bool) -> String {
    let owned_cols: Vec<String>;
    let cols: Vec<&str> = match columns {
        Some(c) => c.to_vec(),
        None => {
            if let Some(first) = rows.first() {
                owned_cols = first.keys().cloned().collect();
                owned_cols.iter().map(String::as_str).collect()
            } else {
                Vec::new()
            }
        }
    };

    let mut lines: Vec<String> = Vec::with_capacity(rows.len() + 1);
    lines.push(
        cols.iter()
            .map(|c| escape_cell(c))
            .collect::<Vec<_>>()
            .join(","),
    );
    for row in rows {
        let line = cols
            .iter()
            .map(|c| escape_cell(row.get(*c).map(String::as_str).unwrap_or("")))
            .collect::<Vec<_>>()
            .join(",");
        lines.push(line);
    }

    let body = lines.join("\r\n");
    if bom {
        format!("\u{feff}{body}")
    } else {
        body
    }
}

pub(crate) fn escape_cell(value: &str) -> String {
    let guarded = guard_formula(value);
    if guarded.contains('"')
        || guarded.contains(',')
        || guarded.contains('\r')
        || guarded.contains('\n')
    {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

/// 取込用。重複ヘッダ・空レコード・先頭のアポストロフィを保持する。
pub fn parse_csv_strict(text: &str) -> crate::error::CoreResult<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    visit_csv_strict(text, |_, row| {
        rows.push(row);
        Ok(())
    })?;
    Ok(rows)
}

/// 一行ずつ処理し、行数超過時に残りのレコードを展開せず中断できる。
pub(crate) fn visit_csv_strict(
    text: &str,
    mut visit: impl FnMut(usize, Vec<String>) -> crate::error::CoreResult<()>,
) -> crate::error::CoreResult<()> {
    let mut number = 1;
    let invalid =
        || crate::error::CoreError::validation_coded("invalid_csv", "CSV の引用符が不正です");
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    let mut closed = false;
    while let Some(ch) = chars.next() {
        if quoted {
            if ch != '"' {
                cell.push(ch)
            } else if chars.peek() == Some(&'"') {
                chars.next();
                cell.push('"')
            } else {
                quoted = false;
                closed = true;
            }
            continue;
        }
        match ch {
            ',' | '\n' | '\r' => {
                row.push(std::mem::take(&mut cell));
                closed = false;
                if ch != ',' {
                    if ch == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    visit(number, std::mem::take(&mut row))?;
                    number += 1;
                }
            }
            '"' if cell.is_empty() && !closed => quoted = true,
            _ if ch == '"' || closed => return Err(invalid()),
            _ => cell.push(ch),
        }
    }
    if quoted {
        return Err(invalid());
    }
    if !row.is_empty() || !cell.is_empty() || closed {
        row.push(cell);
        visit(number, row)?;
    }
    Ok(())
}
