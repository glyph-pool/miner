//! One typed failure for every miner-side subsystem.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Subsystem a failure came from. The error `code` is the branch point; the
/// category only routes and presents it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Auth,
    Protocol,
    Pool,
    Provider,
    Scorer,
    Config,
    Transport,
    Internal,
}

impl Category {
    pub const fn as_str(self) -> &'static str {
        match self {
            Category::Auth => "auth",
            Category::Protocol => "protocol",
            Category::Pool => "pool",
            Category::Provider => "provider",
            Category::Scorer => "scorer",
            Category::Config => "config",
            Category::Transport => "transport",
            Category::Internal => "internal",
        }
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A flat scalar carried in an error `detail` map, matching the GPP/1 error
/// payload `details` shape.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DetailValue {
    Bool(bool),
    UInt(u64),
    Int(i64),
    Float(f64),
    String(String),
}

impl From<bool> for DetailValue {
    fn from(value: bool) -> Self {
        DetailValue::Bool(value)
    }
}

impl From<u64> for DetailValue {
    fn from(value: u64) -> Self {
        DetailValue::UInt(value)
    }
}

impl From<i64> for DetailValue {
    fn from(value: i64) -> Self {
        DetailValue::Int(value)
    }
}

impl From<f64> for DetailValue {
    fn from(value: f64) -> Self {
        DetailValue::Float(value)
    }
}

impl From<&str> for DetailValue {
    fn from(value: &str) -> Self {
        DetailValue::String(value.to_owned())
    }
}

impl From<String> for DetailValue {
    fn from(value: String) -> Self {
        DetailValue::String(value)
    }
}

impl fmt::Display for DetailValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DetailValue::Bool(value) => write!(f, "{value}"),
            DetailValue::UInt(value) => write!(f, "{value}"),
            DetailValue::Int(value) => write!(f, "{value}"),
            DetailValue::Float(value) => write!(f, "{value}"),
            DetailValue::String(value) => f.write_str(value),
        }
    }
}

/// Flat scalar detail attached to a failure.
pub type ErrorDetail = BTreeMap<String, DetailValue>;

/// Typed miner failure. `code` is stable; `message` is human-readable and may
/// change.
#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    pub code: String,
    pub message: String,
    pub category: Category,
    pub retryable: bool,
    pub detail: Option<ErrorDetail>,
}

impl Error {
    /// Builds an error, deriving the category from the code prefix.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        let category = Self::category_for_code(&code);
        Self {
            code,
            message: message.into(),
            category,
            retryable: false,
            detail: None,
        }
    }

    /// Builds a scorer-category error.
    pub fn scorer(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, message).with_category(Category::Scorer)
    }

    pub fn with_category(mut self, category: Category) -> Self {
        self.category = category;
        self
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn with_detail(mut self, key: impl Into<String>, value: impl Into<DetailValue>) -> Self {
        self.detail
            .get_or_insert_with(ErrorDetail::new)
            .insert(key.into(), value.into());
        self
    }

    pub fn with_details(mut self, detail: ErrorDetail) -> Self {
        self.detail = Some(detail);
        self
    }

    /// Maps a code such as `scorer.abi_mismatch` to its subsystem.
    pub fn category_for_code(code: &str) -> Category {
        let prefix = code.split('.').next().unwrap_or_default();
        match prefix {
            "auth" => Category::Auth,
            "protocol" => Category::Protocol,
            "pool" => Category::Pool,
            "provider" => Category::Provider,
            "scorer" => Category::Scorer,
            "config" => Category::Config,
            "transport" => Category::Transport,
            _ => Category::Internal,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}

pub(crate) fn protocol(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, message).with_category(Category::Protocol)
}

pub(crate) fn encode_fail(message: impl Into<String>) -> Error {
    protocol("protocol.encode", message)
}

pub(crate) fn decode_fail(message: impl Into<String>) -> Error {
    protocol("protocol.decode", message)
}
