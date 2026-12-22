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
    /// The `security.limit_grants` option refused a change by a player.
    Limit(Violation),
}

/// What the `security.limit_grants` option refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Violation {
    /// The player does not hold the permission node it tried to set, change or remove.
    Grant { node: String },
    /// The edited group or user is not below the player's own weight.
    Target {
        target: String,
        weight: i32,
        own: i32,
    },
    /// The parent group is not below the player's own weight.
    Parent {
        group: String,
        weight: i32,
        own: i32,
    },
    /// The new weight would be above the player's own weight.
    Weight { weight: i32, own: i32 },
    /// Players cannot replace all data.
    Import,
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
            Self::Limit(violation) => write!(f, "{violation}"),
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

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Grant { node } => {
                write!(f, "You cannot grant a permission you do not have: {node}")
            }
            Self::Target {
                target,
                weight,
                own,
            } => write!(
                f,
                "You cannot edit {target}: its weight ({weight}) is not below yours ({own})"
            ),
            Self::Parent { group, weight, own } => write!(
                f,
                "You cannot use the group {group} as a parent: its weight ({weight}) is not below yours ({own})"
            ),
            Self::Weight { weight, own } => write!(
                f,
                "You cannot set a weight ({weight}) above your own ({own})"
            ),
            Self::Import => write!(
                f,
                "Players cannot replace all data while limit_grants is on"
            ),
        }
    }
}
