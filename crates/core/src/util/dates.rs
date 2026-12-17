//! 日付ユーティリティ。ISO 'YYYY-MM-DD' 文字列でタイムゾーン非依存の日付計算を行う。

use chrono::{Datelike, Duration, Local, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DueStatus {
    Overdue,
    DueSoon,
    Upcoming,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recurrence {
    Weekly,
    Monthly,
    Quarterly,
    Yearly,
    None,
}

pub fn today_iso() -> String {
    Local::now().date_naive().format("%Y-%m-%d").to_string()
}

pub fn current_month() -> String {
    Local::now().date_naive().format("%Y-%m").to_string()
}

pub fn now_iso_utc() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// ISO 'YYYY-MM-DD' (先頭10文字)を厳密検証して NaiveDate に変換する。
pub fn parse_iso_date(s: &str) -> CoreResult<NaiveDate> {
    if s.len() < 10 {
        return Err(CoreError::validation(format!("不正な日付形式: {s}")));
    }
    let prefix = &s[..10];
    let bytes = prefix.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes[0..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return Err(CoreError::validation(format!("不正な日付形式: {s}")));
    }
    let year: i32 = prefix[0..4]
        .parse()
        .map_err(|_| CoreError::validation(format!("不正な日付形式: {s}")))?;
    let month: u32 = prefix[5..7]
        .parse()
        .map_err(|_| CoreError::validation(format!("不正な日付形式: {s}")))?;
    let day: u32 = prefix[8..10]
        .parse()
        .map_err(|_| CoreError::validation(format!("不正な日付形式: {s}")))?;

    NaiveDate::from_ymd_opt(year, month, day)
        .ok_or_else(|| CoreError::validation(format!("不正な日付: {s}")))
}

/// 厳密に10文字 'YYYY-MM-DD' のみ許可する検証。
pub fn validate_exact_iso_date(s: &str) -> CoreResult<NaiveDate> {
    if s.len() != 10 {
        return Err(CoreError::validation(format!("不正な日付形式: {s}")));
    }
    parse_iso_date(s)
}

pub fn format_iso_date(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

pub fn add_days(s: &str, days: i64) -> CoreResult<String> {
    let d = parse_iso_date(s)?;
    let next = d + Duration::days(days);
    Ok(format_iso_date(next))
}

/// 月末日クランプ付きで月を加算(例: 1/31 + 1ヶ月 -> 2/28 or 2/29)。
pub fn add_months(s: &str, months: i32) -> CoreResult<String> {
    let d = parse_iso_date(s)?;
    let total_months = d.year() * 12 + (d.month() as i32 - 1) + months;
    let target_year = total_months.div_euclid(12);
    let target_month = (total_months.rem_euclid(12) + 1) as u32;
    let last_day = days_in_month(target_year, target_month);
    let target_day = d.day().min(last_day);
    let next = NaiveDate::from_ymd_opt(target_year, target_month, target_day)
        .ok_or_else(|| CoreError::validation(format!("日付計算エラー: {s}")))?;
    Ok(format_iso_date(next))
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_of_next = NaiveDate::from_ymd_opt(next_year, next_month, 1).expect("valid date");
    (first_of_next - Duration::days(1)).day()
}

pub fn month_end_date(month: &str) -> CoreResult<String> {
    validate_year_month(month)?;
    let year: i32 = month[0..4].parse().unwrap();
    let m: u32 = month[5..7].parse().unwrap();
    let last_day = days_in_month(year, m);
    Ok(format!("{year:04}-{m:02}-{last_day:02}"))
}

pub fn validate_year_month(month: &str) -> CoreResult<()> {
    let b = month.as_bytes();
    if b.len() != 7
        || b[4] != b'-'
        || !b[0..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
    {
        return Err(CoreError::validation_coded("invalid_month", "month must be YYYY-MM"));
    }
    let m: u32 = month[5..7].parse().unwrap_or(0);
    if !(1..=12).contains(&m) {
        return Err(CoreError::validation_coded("invalid_month", "month must be YYYY-MM"));
    }
    Ok(())
}

/// 2日付の差(日数, a - b)。
pub fn diff_days(a: &str, b: &str) -> CoreResult<i64> {
    let da = parse_iso_date(a)?;
    let db = parse_iso_date(b)?;
    Ok((da - db).num_days())
}

pub fn due_status(due: Option<&str>, today: &str, soon_days: i64) -> CoreResult<DueStatus> {
    let Some(due_str) = due else {
        return Ok(DueStatus::None);
    };
    if due_str.is_empty() {
        return Ok(DueStatus::None);
    }
    let d = diff_days(due_str, today)?;
    if d < 0 {
        Ok(DueStatus::Overdue)
    } else if d <= soon_days {
        Ok(DueStatus::DueSoon)
    } else {
        Ok(DueStatus::Upcoming)
    }
}

pub fn next_occurrence(from: &str, recurrence: Recurrence) -> CoreResult<Option<String>> {
    match recurrence {
        Recurrence::Weekly => Ok(Some(add_days(from, 7)?)),
        Recurrence::Monthly => Ok(Some(add_months(from, 1)?)),
        Recurrence::Quarterly => Ok(Some(add_months(from, 3)?)),
        Recurrence::Yearly => Ok(Some(add_months(from, 12)?)),
        Recurrence::None => Ok(None),
    }
}

/// 'YYYY-MM' を返す(月次集計のキー)。
pub fn year_month(iso_date_or_timestamp: &str) -> CoreResult<String> {
    let b = iso_date_or_timestamp.as_bytes();
    if b.len() < 7
        || b[4] != b'-'
        || !b[0..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
    {
        return Err(CoreError::validation(format!(
            "日付/日時から年月を抽出できません: {iso_date_or_timestamp}"
        )));
    }
    Ok(iso_date_or_timestamp[0..7].to_string())
}
