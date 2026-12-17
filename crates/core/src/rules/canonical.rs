use std::collections::BTreeMap;
use std::io::Write;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::{CoreError, CoreResult};

pub fn canonical_json(value: &Value) -> CoreResult<String> {
    let mut output = Vec::new();
    write_value(&mut output, value)?;
    String::from_utf8(output).map_err(|e| CoreError::Internal(e.to_string()))
}

fn write_value(output: &mut Vec<u8>, value: &Value) -> CoreResult<()> {
    match value {
        Value::Object(object) => {
            let sorted: BTreeMap<_, _> = object.iter().collect();
            output.write_all(b"{")?;
            for (index, (key, value)) in sorted.into_iter().enumerate() {
                if index > 0 {
                    output.write_all(b",")?;
                }
                serde_json::to_writer(&mut *output, key)?;
                output.write_all(b":")?;
                write_value(output, value)?;
            }
            output.write_all(b"}")?;
        }
        Value::Array(values) => {
            output.write_all(b"[")?;
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    output.write_all(b",")?;
                }
                write_value(output, value)?;
            }
            output.write_all(b"]")?;
        }
        other => serde_json::to_writer(output, other)?,
    }
    Ok(())
}

pub fn canonical_sha256(value: &Value) -> CoreResult<String> {
    Ok(sha256_text(&canonical_json(value)?))
}

pub fn sha256_text(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

pub fn pack_sha256(value: &Value) -> CoreResult<String> {
    let mut unsigned = value.clone();
    unsigned
        .as_object_mut()
        .ok_or_else(|| CoreError::validation("ルールパックはJSONオブジェクトで指定してください"))?
        .remove("sha256");
    canonical_sha256(&unsigned)
}
