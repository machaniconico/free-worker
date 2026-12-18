pub mod csv;
pub mod dates;
pub mod money;
pub mod validate;
pub mod encoding;
pub mod bank_text;

pub(crate) fn hash(value: &impl serde::Serialize) -> crate::error::CoreResult<String> {
    use sha2::{Digest, Sha256};
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(value)?)))
}
