use std::fmt;

/// Typed update failure carrying the stable machine-readable code used by the
/// CLI and the UI (`update.manifest_invalid`, `update.checksum_mismatch`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateError {
    code: String,
    message: String,
}

impl UpdateError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for UpdateError {}
