//! The plugin's error type.

use std::fmt;

/// What can go wrong in the permission logic and its storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermsError {
    /// A group, user or track does not exist.
    NotFound(String),
    /// A group, user or track exists already.
    AlreadyExists(String),
    /// A value is not acceptable (bad name, bad duration, bad node).
    Invalid(String),
    /// A parent link would make a group its own ancestor.
    Cycle(String),
    /// Reading or writing the stored data failed.
    Storage(String),
}

pub type PermsResult<T> = Result<T, PermsError>;

impl fmt::Display for PermsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(what) => write!(f, "{what} does not exist"),
            Self::AlreadyExists(what) => write!(f, "{what} already exists"),
            Self::Invalid(why) => write!(f, "{why}"),
            Self::Cycle(what) => write!(f, "{what} would inherit from itself"),
            Self::Storage(why) => write!(f, "storage error: {why}"),
        }
    }
}

impl std::error::Error for PermsError {}

impl From<std::io::Error> for PermsError {
    fn from(e: std::io::Error) -> Self {
        Self::Storage(e.to_string())
    }
}

impl From<serde_json::Error> for PermsError {
    fn from(e: serde_json::Error) -> Self {
        Self::Storage(e.to_string())
    }
}
