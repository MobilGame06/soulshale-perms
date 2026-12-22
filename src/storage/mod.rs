//! Persistence behind a trait, so the logic can be tested with an in-memory store.
//!
//! Contract (the JSON implementation is task T1.5, the in-memory one is used by T2.1 tests):
//! * every method is synchronous and may do file I/O: callers keep it off the permission
//!   check path (checks read cached sets, see `resolve::effective`);
//! * `load_*` of something that does not exist is `Ok(None)` or an empty list, never an error;
//! * a write either happens completely or not at all (the JSON store writes a temporary
//!   file and renames it).

pub mod backup;
pub mod json;

use serde::{Deserialize, Serialize};

use crate::error::PermsResult;
use crate::model::{Group, Track, User};

/// Short description of a stored user, for listings and searches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSummary {
    pub uuid: u128,
    pub name: String,
    pub primary_group: String,
}

/// Everything the plugin stores, in one value: used for export, import and backups.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bundle {
    /// The data format version, 1.
    pub format: u32,
    pub groups: Vec<Group>,
    pub tracks: Vec<Track>,
    pub users: Vec<User>,
}

pub trait Storage: Send + Sync {
    fn load_groups(&self) -> PermsResult<Vec<Group>>;
    fn save_group(&self, group: &Group) -> PermsResult<()>;
    fn delete_group(&self, name: &str) -> PermsResult<()>;

    fn load_tracks(&self) -> PermsResult<Vec<Track>>;
    fn save_track(&self, track: &Track) -> PermsResult<()>;
    fn delete_track(&self, name: &str) -> PermsResult<()>;

    fn load_user(&self, uuid: u128) -> PermsResult<Option<User>>;
    fn save_user(&self, user: &User) -> PermsResult<()>;
    fn delete_user(&self, uuid: u128) -> PermsResult<()>;
    fn list_users(&self) -> PermsResult<Vec<UserSummary>>;

    /// A consistent copy of everything.
    fn export(&self) -> PermsResult<Bundle>;
    /// Replaces everything with the bundle. The bundle is validated first; nothing changes
    /// when it is invalid.
    fn import(&self, bundle: &Bundle) -> PermsResult<()>;
}
