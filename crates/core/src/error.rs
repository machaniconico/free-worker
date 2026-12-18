use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("{code}")]
    PeriodClosed { code: &'static str, periods: Vec<serde_json::Value> },

    #[error("{body}")]
    Details { status: u16, body: serde_json::Value },

    #[error("{message}")]
    Validation { code: String, message: String },

    #[error("{0}")]
    NotFound(String),

    #[error("{code}: {message}")]
    Conflict { code: String, message: String },

    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("{0}")]
    Internal(String),
}

impl CoreError {
    pub fn validation(message: impl Into<String>) -> Self {
        Self::Validation {
            code: "invalid_payload".to_string(),
            message: message.into(),
        }
    }

    pub fn validation_coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Validation {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    pub fn conflict(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Conflict {
            code: code.into(),
            message: message.into(),
        }
    }
}

pub type CoreResult<T> = Result<T, CoreError>;
