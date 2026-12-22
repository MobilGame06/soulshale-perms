//! Backups, export and import of a [`Bundle`](super::Bundle) as one JSON file.
//!
//! Contract (implemented by task T1.5):
//! * `write_backup(storage, dir, now_secs)` writes `backup-<unix seconds>.json` (pretty JSON)
//!   into `dir` atomically and returns its path; `prune_backups(dir, keep)` deletes the oldest
//!   files so that `keep` remain;
//! * `read_bundle(path)` parses and validates a file: format 1, valid names, no duplicates;
//!   errors are `PermsError::Invalid`/`Storage`.

use std::path::{Path, PathBuf};

use super::{Bundle, Storage};
use crate::error::PermsResult;

pub fn write_backup(_storage: &dyn Storage, _dir: &Path, _now_secs: i64) -> PermsResult<PathBuf> {
    todo!("T1.5")
}

pub fn prune_backups(_dir: &Path, _keep: usize) -> PermsResult<usize> {
    todo!("T1.5")
}

pub fn read_bundle(_path: &Path) -> PermsResult<Bundle> {
    todo!("T1.5")
}
