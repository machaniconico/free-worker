//! 金額ユーティリティ。金額は整数(円・最小通貨単位)で扱う。
//! 浮動小数誤差を避け、標準10%・軽減8%・源泉徴収(10.21%/20.42%)を整数有理演算で計算する。

use crate::error::{CoreError, CoreResult};

pub const BPS_DENOM: i128 = 10_000;

pub const TAX_RATE_STANDARD_PERCENT: i64 = 10;
pub const TAX_RATE_REDUCED_PERCENT: i64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundMode {
    Floor,
    Round,
    Ceil,
}

/// 整数有理数 `num / den` (den > 0) を指定丸めモードで整数化。
/// `RoundMode::Round` は JS の `Math.round` と同じく +0.5 を +∞ 方向へ丸める。
pub fn div_round(num: i128, den: i128, mode: RoundMode) -> i64 {
    div_round_wide(num, den, mode) as i64
}

fn div_round_wide(num: i128, den: i128, mode: RoundMode) -> i128 {
    debug_assert!(den > 0);
    let q = num.div_euclid(den);
    let r = num.rem_euclid(den);
    match mode {
        RoundMode::Floor => q,
        RoundMode::Ceil => {
            if r == 0 {
                q
            } else {
                q + 1
            }
        }
        RoundMode::Round => {
            if r * 2 >= den {
                q + 1
            } else {
                q
            }
        }
    }
}

/// 割合を絶対値に適用し、丸めてから符号を戻す。
pub fn apply_bps(amount: i64, bps: i64, mode: RoundMode) -> CoreResult<i64> {
    if !(0..=BPS_DENOM as i64).contains(&bps) {
        return Err(CoreError::validation("bps は 0〜10000 で指定してください"));
    }
    let signed = i128::from(amount);
    let magnitude = div_round_wide(signed.abs() * i128::from(bps), BPS_DENOM, mode);
    Ok((signed.signum() * magnitude) as i64)
}

/// 非負の課税標準や納付額を指定単位まで切り捨てる。
pub fn floor_to_unit(amount: i64, unit: i64) -> i64 {
    if amount <= 0 || unit <= 0 {
        return 0;
    }
    (amount / unit) * unit
}

/// 税込金額に含まれる消費税額を求める(税率%指定: 10 or 8 等)。既定は円未満切り捨て。
pub fn tax_from_inclusive_percent(inclusive: i64, rate_percent: i64, mode: RoundMode) -> i64 {
    let num = (inclusive as i128) * (rate_percent as i128);
    let den = 100i128 + (rate_percent as i128);
    div_round(num, den, mode)
}

/// 税込金額から税抜金額を求める。
pub fn exclusive_from_inclusive_percent(inclusive: i64, rate_percent: i64, mode: RoundMode) -> i64 {
    inclusive - tax_from_inclusive_percent(inclusive, rate_percent, mode)
}

/// 税抜金額から税込金額を求める。
pub fn inclusive_from_exclusive_percent(exclusive: i64, rate_percent: i64, mode: RoundMode) -> i64 {
    let tax = div_round((exclusive as i128) * (rate_percent as i128), 100, mode);
    exclusive + tax
}

/// 年額を月額換算(12等分・四捨五入)する。
/// TS版 `taxFromInclusive(amount, 1/11, 'round')` と同値(`amount / 12` の四捨五入)。
pub fn yearly_to_monthly_round(amount: i64) -> i64 {
    div_round(amount as i128, 12, RoundMode::Round)
}

/// 税込合計(複数明細)。各 unit_price_tax_included * quantity の合計。
pub fn sum_tax_included(items: &[(i64, i64)]) -> i64 {
    items.iter().map(|(unit_price, qty)| unit_price * qty).sum()
}

/// 円表記(総額表示用)。例: 1280 -> "¥1,280"
pub fn format_yen(amount: i64) -> String {
    let sign = if amount < 0 { "-" } else { "" };
    let abs = amount.unsigned_abs();
    let digits = abs.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            formatted.push(',');
        }
        formatted.push(ch);
    }
    let formatted: String = formatted.chars().rev().collect();
    format!("{sign}¥{formatted}")
}

/// 報酬・料金の源泉徴収税額を計算する(国税庁ルール: 100万円以下 10.21%、超過分 20.42%、円未満切り捨て)。
pub fn compute_withholding_tax(base: i64) -> CoreResult<i64> {
    if base < 0 {
        return Err(CoreError::validation(format!(
            "金額は非負整数(円)で扱ってください: {base}"
        )));
    }
    if base <= 1_000_000 {
        Ok(((base as i128) * 1021 / 10_000) as i64)
    } else {
        let excess = (base - 1_000_000) as i128;
        Ok((excess * 2042 / 10_000) as i64 + 102_100)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YenParseError {
    Missing,
    Decimal,
    Invalid,
    OutOfRange,
}

pub fn parse_yen_cell(raw: &str, allow_backslash_yen: bool) -> Result<i64, YenParseError> {
    use YenParseError::*;
    let mut s = raw.trim();
    if s.is_empty() {
        return Err(Missing);
    }
    if s.contains(['.', '．']) {
        return Err(Decimal);
    }
    let negative = s.starts_with(['-', '－', '−']);
    if negative {
        s = s.strip_prefix(['-', '－', '−']).ok_or(Invalid)?;
    }
    if let Some(rest) = s.strip_prefix(['¥', '￥']) {
        s = rest;
    } else if allow_backslash_yen {
        s = s.strip_prefix('\\').unwrap_or(s);
    }
    s = s.strip_suffix('円').unwrap_or(s);
    let mut value = 0i128;
    let mut groups = s.split([',', '，']).peekable();
    let mut first = true;
    while let Some(group) = groups.next() {
        let len = group.chars().count();
        if len == 0 || (!first && len != 3) || (first && groups.peek().is_some() && len > 3) {
            return Err(Invalid);
        }
        first = false;
        for ch in group.chars() {
            let digit = match ch {
                '0'..='9' => ch as u32 - '0' as u32,
                '０'..='９' => ch as u32 - '０' as u32,
                _ => return Err(Invalid),
            };
            value = value * 10 + i128::from(digit);
            if value > i128::from(i64::MAX) + 1 {
                return Err(OutOfRange);
            }
        }
    }
    i64::try_from(if negative { -value } else { value }).map_err(|_| OutOfRange)
}

/// National portion of returned consideration, rounded once per period and rate.
pub fn national_return_tax(standard: i64, reduced: i64) -> i64 {
    div_round(i128::from(standard) * 78, 1100, RoundMode::Floor)
        + div_round(i128::from(reduced) * 624, 10800, RoundMode::Floor)
}
