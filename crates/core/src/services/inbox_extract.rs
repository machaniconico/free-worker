//! Bounded, offline text extraction. Only Candidates may be persisted.
use crate::util::money::parse_yen_cell;
use encoding_rs::{Encoding, SHIFT_JIS, UTF_16BE};
use serde::Serialize;
use std::{io::Read, path::Path};

pub(super) const SCAN: usize = 8 * 1024 * 1024;
const CHARS: usize = 200_000;
#[derive(Serialize, Debug)]
pub struct Candidate {
    value: String,
    source: &'static str,
}
#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Candidates {
    dates: Vec<Candidate>,
    amounts: Vec<Candidate>,
    text_layer: &'static str,
    truncated: bool,
}

fn push(list: &mut Vec<Candidate>, value: String, source: &'static str, truncated: &mut bool) {
    if list.iter().any(|v| v.value == value) {
        return;
    }
    if list.len() == 10 {
        *truncated = true
    } else {
        list.push(Candidate { value, source })
    }
}

fn date(s: &[char]) -> Option<String> {
    if !s.starts_with(&['2', '0']) {
        return None;
    }
    let mut i = 0;
    let mut number = |min: usize, max: usize, sep: &[char]| {
        if !sep.is_empty() {
            if !sep.contains(s.get(i)?) {
                return None;
            }
            i += 1
        }
        let start = i;
        let mut n = 0;
        while i - start < max {
            let Some(d) = s.get(i).and_then(|c| c.to_digit(10)) else {
                break;
            };
            n = n * 10 + d;
            i += 1;
        }
        (i - start >= min).then_some(n)
    };
    let y = number(4, 4, &[])?;
    let compact = s.get(4)?.is_ascii_digit();
    let (m, d) = if compact {
        (number(2, 2, &[])?, number(2, 2, &[])?)
    } else {
        (
            number(1, 2, &['-', '/', '.', '年'])?,
            number(1, 2, &['-', '/', '.', '月'])?,
        )
    };
    if s.get(i).is_some_and(char::is_ascii_digit) {
        return None;
    }
    chrono::NaiveDate::from_ymd_opt(y as i32, m, d).map(|d| d.to_string())
}

fn scan(raw: &str, source: &'static str, out: &mut Candidates) {
    let normalized = icu_normalizer::ComposingNormalizer::new_nfkc().normalize(raw);
    let s: Vec<char> = normalized.chars().collect();
    let labels = [
        "合計",
        "税込",
        "ご請求額",
        "請求金額",
        "領収金額",
        "お支払金額",
    ]
    .map(|s| s.chars().collect::<Vec<_>>());
    let mut label_end = None;
    let mut i = 0;
    while i < s.len() {
        if !s[i].is_ascii_digit() {
            if source == "text" {
                if let Some(label) = labels.iter().find(|l| s[i..].starts_with(l)) {
                    label_end = Some(i + label.len())
                }
            }
            i += 1;
            continue;
        }
        if let Some(v) = date(&s[i..]) {
            push(&mut out.dates, v, source, &mut out.truncated)
        }
        let start = i;
        while i < s.len()
            && (s[i].is_ascii_digit()
                || (s[i] == ',' && s.get(i + 1).is_some_and(char::is_ascii_digit)))
        {
            i += 1
        }
        let yen = s[..start].ends_with(&['¥']);
        let labelled = label_end.is_some_and(|end| start >= end && start - end <= 8);
        if !(yen || labelled || s.get(i) == Some(&'円')) {
            continue;
        }
        let prefix = &s[..start - usize::from(yen)];
        if matches!(prefix.last(), Some('-' | '−' | '▲' | '△' | '.'))
            || (s.get(i) == Some(&'.') && s.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            continue;
        }
        if let Ok(n) = parse_yen_cell(&s[start..i].iter().collect::<String>(), false) {
            push(&mut out.amounts, n.to_string(), source, &mut out.truncated);
        }
    }
}

pub fn extract_candidates(name: &str, bytes: &[u8]) -> Candidates {
    let (body, text_layer, truncated) = text(name, bytes);
    let mut result = Candidates {
        dates: vec![],
        amounts: vec![],
        text_layer,
        truncated,
    };
    scan(name, "filename", &mut result);
    scan(&body, "text", &mut result);
    result
}

fn decode(enc: &'static Encoding, b: &[u8]) -> Option<String> {
    enc.decode_without_bom_handling_and_without_replacement(b)
        .map(|s| s.into_owned())
}
pub(super) fn text(name: &str, bytes: &[u8]) -> (String, &'static str, bool) {
    let mut truncated = bytes.len() > SCAN;
    let b = &bytes[..bytes.len().min(SCAN)];
    let ext = Path::new(name)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut output = String::new();
    let layer = match ext.as_str() {
        "txt" | "csv" => {
            let decoded = if let Some((enc, skip)) = Encoding::for_bom(b) {
                decode(enc, &b[skip..])
            } else {
                std::str::from_utf8(b)
                    .ok()
                    .map(str::to_owned)
                    .or_else(|| decode(SHIFT_JIS, b).map(|s| s.replace('\\', "¥")))
            };
            if let Some(s) = decoded {
                output = s;
                "ok"
            } else {
                "error"
            }
        }
        "pdf" => pdf(b, &mut output, &mut truncated),
        _ => "none",
    };
    if let Some((end, _)) = output.char_indices().nth(CHARS) {
        output.truncate(end);
        truncated = true
    }
    (output, layer, truncated)
}

fn find(buf: &[u8], token: &[u8]) -> Option<usize> {
    buf.windows(token.len()).position(|w| w == token)
}

fn pdf(mut b: &[u8], out: &mut String, truncated: &mut bool) -> &'static str {
    if find(b, b"/Encrypt").is_some() {
        return "encrypted";
    }
    if !b.starts_with(b"%PDF-") {
        return "error";
    }
    let mut remaining = 16 * 1024 * 1024;
    let mut chars = 0;
    let mut streams = 0;
    while let Some(pos) = find(b, b"stream") {
        if streams == 64 {
            *truncated = true;
            break;
        }
        streams += 1;
        let header = &b[..pos];
        b = &b[pos + 6..];
        b = b
            .strip_prefix(b"\r\n")
            .or_else(|| b.strip_prefix(b"\n"))
            .or_else(|| b.strip_prefix(b"\r"))
            .unwrap_or(b);
        let Some(end) = find(b, b"endstream") else {
            return "error";
        };
        let raw = b[..end].strip_suffix(b"\n").unwrap_or(&b[..end]);
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        b = &b[end + 9..];
        let mut expanded = vec![];
        let cut;
        let data = if let Some(f) = find(header, b"/Filter") {
            let filter = header[f + 7..].trim_ascii_start();
            let single = filter.strip_prefix(b"[").map(|s| s.trim_ascii_start());
            let Some(rest) = single.unwrap_or(filter).strip_prefix(b"/FlateDecode") else {
                continue;
            };
            if single.is_some() && !rest.trim_ascii_start().starts_with(b"]") {
                continue;
            }
            if !rest.is_empty() && !delimiter(rest[0]) {
                continue;
            }
            let limit = (raw.len() * 100)
                .clamp(65536, 4 * 1024 * 1024)
                .min(remaining);
            let mut decoder = flate2::read::ZlibDecoder::new(raw);
            if (&mut decoder)
                .take(limit as u64)
                .read_to_end(&mut expanded)
                .is_err()
            {
                return "error";
            }
            cut = expanded.len() == limit;
            expanded.as_slice()
        } else {
            let limit = remaining.min(4 * 1024 * 1024);
            cut = raw.len() > limit;
            &raw[..raw.len().min(limit)]
        };
        remaining -= data.len();
        if !operators(data, out, &mut chars) || cut {
            *truncated = true;
            break;
        }
    }
    if !out.is_empty() {
        "ok"
    } else if streams == 0 && find(b, b"%%EOF").is_none() {
        "error"
    } else {
        "none"
    }
}

fn delimiter(b: u8) -> bool {
    b.is_ascii_whitespace() || b == 0 || b"()<>[]{}/%".contains(&b)
}
fn byte(b: &[u8], i: &mut usize) -> Option<u8> {
    let v = *b.get(*i)?;
    *i += 1;
    Some(v)
}
fn literal(b: &[u8], i: &mut usize) -> Option<Vec<u8>> {
    let mut depth = 1;
    let mut buf = vec![];
    loop {
        let c = byte(b, i)?;
        match c {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(buf);
                }
            }
            b'\\' => {
                let esc = byte(b, i)?;
                let val = match esc {
                    b'\n' => continue,
                    b'\r' => {
                        if b.get(*i) == Some(&b'\n') {
                            *i += 1
                        }
                        continue;
                    }
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'b' => 8,
                    b'f' => 12,
                    b'0'..=b'7' => {
                        let mut v = esc - b'0';
                        for _ in 0..2 {
                            if let Some(&d @ b'0'..=b'7') = b.get(*i) {
                                v = v.wrapping_mul(8) + (d - b'0');
                                *i += 1
                            } else {
                                break;
                            }
                        }
                        v
                    }
                    _ => esc,
                };
                buf.push(val);
                continue;
            }
            _ => (),
        }
        buf.push(c)
    }
}
fn hex_string(b: &[u8], i: &mut usize) -> Option<Vec<u8>> {
    let mut buf = vec![];
    loop {
        let c = byte(b, i)?;
        if c == b'>' {
            break;
        }
        if !c.is_ascii_whitespace() {
            buf.push(c)
        }
    }
    if buf.len() % 2 == 1 {
        buf.push(b'0')
    }
    hex::decode(buf).ok()
}
fn pdf_string(b: &[u8]) -> Option<String> {
    if let Some(rest) = b.strip_prefix(&[0xfe, 0xff]) {
        decode(UTF_16BE, rest)
    } else if b.is_ascii() {
        String::from_utf8(b.to_vec()).ok()
    } else {
        decode(SHIFT_JIS, b)
    }
}

// Tokenize before interpreting text operators so strings/comments cannot open a text object.
fn operators(b: &[u8], out: &mut String, chars: &mut usize) -> bool {
    let mut i = 0;
    let mut inside = false;
    let mut array = false;
    let mut pending = String::new();
    while i < b.len() {
        let start = i;
        let c = b[i];
        i += 1;
        match c {
            b'%' => {
                while i < b.len() && !matches!(b[i], b'\r' | b'\n') {
                    i += 1
                }
            }
            b'<' if b.get(i) == Some(&b'<') => i += 1,
            b'(' | b'<' => {
                let raw = if c == b'(' {
                    literal(b, &mut i)
                } else {
                    hex_string(b, &mut i)
                };
                if inside {
                    if !array {
                        pending.clear()
                    }
                    if let Some(s) = raw.and_then(|v| pdf_string(&v)) {
                        pending.push_str(&s)
                    }
                }
            }
            b'[' => {
                array = true;
                pending.clear()
            }
            b']' => array = false,
            _ if c == 0 || c.is_ascii_whitespace() => (),
            _ => {
                while i < b.len() && !delimiter(b[i]) {
                    i += 1
                }
                if array {
                    continue;
                }
                match &b[start..i] {
                    b"BT" => inside = true,
                    b"ET" => inside = false,
                    b"Tj" | b"TJ" | b"'" | b"\"" if inside && !pending.is_empty() => {
                        if !out.is_empty() {
                            out.push('\n');
                            *chars += 1
                        }
                        for ch in pending.chars() {
                            if *chars >= CHARS {
                                return false;
                            }
                            out.push(ch);
                            *chars += 1
                        }
                    }
                    _ => (),
                }
                pending.clear();
            }
        }
    }
    true
}
