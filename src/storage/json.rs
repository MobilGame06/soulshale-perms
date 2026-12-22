//! JSON files on disk.
//!
//! Contract (implemented by task T1.5):
//! * layout under the root directory: `groups/<name>.json`, `tracks/<name>.json`,
//!   `users/<uuid as 32 lower-case hex digits>.json`, `format.json` (`{"format":1}`);
//! * `JsonStorage::open(root)` creates the directories; a missing `format.json` is written;
//!   a newer format number than 1 is an error;
//! * every write goes to `<file>.tmp`, is synced and renamed over the target;
//! * a file that fails to parse is renamed to `<file>.corrupt-<unix seconds>` and skipped
//!   (with the error returned in `JsonStorage::take_warnings`), never overwritten or deleted;
//! * names are validated (`[a-z0-9_-]`, 1 to 64 characters) before they touch the file system,
//!   so a name can never escape the root;
//! * `export` reads everything, `import` validates the bundle (names, no duplicates, parent
//!   groups exist) and then replaces the data; on any error nothing is removed.

use std::path::{Path, PathBuf};

use super::{Bundle, Storage, UserSummary};
use crate::error::PermsResult;
use crate::model::{Group, Track, User};

pub struct JsonStorage {
    #[allow(dead_code)]
    root: PathBuf,
}

impl JsonStorage {
    pub fn open(_root: &Path) -> PermsResult<Self> {
        todo!("T1.5")
    }

    /// Problems found while reading (corrupt files that were set aside); drains the list.
    pub fn take_warnings(&self) -> Vec<String> {
        todo!("T1.5")
    }
}

impl Storage for JsonStorage {
    fn load_groups(&self) -> PermsResult<Vec<Group>> {
        todo!("T1.5")
    }
    fn save_group(&self, _group: &Group) -> PermsResult<()> {
        todo!("T1.5")
    }
    fn delete_group(&self, _name: &str) -> PermsResult<()> {
        todo!("T1.5")
    }
    fn load_tracks(&self) -> PermsResult<Vec<Track>> {
        todo!("T1.5")
    }
    fn save_track(&self, _track: &Track) -> PermsResult<()> {
        todo!("T1.5")
    }
    fn delete_track(&self, _name: &str) -> PermsResult<()> {
        todo!("T1.5")
    }
    fn load_user(&self, _uuid: u128) -> PermsResult<Option<User>> {
        todo!("T1.5")
    }
    fn save_user(&self, _user: &User) -> PermsResult<()> {
        todo!("T1.5")
    }
    fn delete_user(&self, _uuid: u128) -> PermsResult<()> {
        todo!("T1.5")
    }
    fn list_users(&self) -> PermsResult<Vec<UserSummary>> {
        todo!("T1.5")
    }
    fn export(&self) -> PermsResult<Bundle> {
        todo!("T1.5")
    }
    fn import(&self, _bundle: &Bundle) -> PermsResult<()> {
        todo!("T1.5")
    }
}
