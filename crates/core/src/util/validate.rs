use serde::{Deserialize, Deserializer};

use crate::error::{CoreError, CoreResult};

/// JSON パッチ用デシリアライザ: フィールド未指定 -> None, 明示的 null -> Some(None), 値あり -> Some(Some(v))
pub fn deserialize_patch<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

pub fn has_text(value: Option<&str>) -> bool {
    value.map(|s| !s.trim().is_empty()).unwrap_or(false)
}

pub fn nullable_text(value: Option<&str>) -> Option<String> {
    value.and_then(|s| {
        let t = s.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    })
}

pub fn require_text(value: Option<&str>, field: &str) -> CoreResult<String> {
    nullable_text(value).ok_or_else(|| CoreError::validation(format!("{field} is required")))
}

pub fn require_text_coded(value: Option<&str>, field: &str, code: &str) -> CoreResult<String> {
    nullable_text(value)
        .ok_or_else(|| CoreError::validation_coded(code, format!("{field} is required")))
}

pub fn require_positive_int(value: i64, field: &str) -> CoreResult<i64> {
    if value <= 0 {
        return Err(CoreError::validation(format!(
            "{field} must be a positive integer"
        )));
    }
    Ok(value)
}

pub fn require_non_negative_int(value: i64, field: &str) -> CoreResult<i64> {
    if value < 0 {
        return Err(CoreError::validation(format!(
            "{field} must be a non-negative integer"
        )));
    }
    Ok(value)
}

pub fn cell_to_int(value: Option<&str>, field: &str) -> CoreResult<i64> {
    let text = value.map(str::trim).unwrap_or("");
    if text.is_empty() {
        return Err(CoreError::validation(format!("{field} is required")));
    }
    text.parse::<i64>()
        .map_err(|_| CoreError::validation(format!("{field} must be an integer")))
}

pub fn cell_to_non_negative_int(value: Option<&str>, field: &str) -> CoreResult<i64> {
    let n = cell_to_int(value, field)?;
    require_non_negative_int(n, field)
}

pub fn cell_to_nullable_int(value: Option<&str>, field: &str) -> CoreResult<Option<i64>> {
    let text = value.map(str::trim).unwrap_or("");
    if text.is_empty() {
        return Ok(None);
    }
    let n = text
        .parse::<i64>()
        .map_err(|_| CoreError::validation(format!("{field} must be an integer")))?;
    Ok(Some(n))
}
