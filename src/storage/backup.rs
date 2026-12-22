//! Backups, export and import of a [`Bundle`](super::Bundle) as one JSON file.
//!
//! Rules:
//! * `write_backup(storage, dir, now_secs)` writes `backup-<unix seconds>.json` (pretty JSON)
//!   into `dir` atomically (creating `dir` if needed) and returns its path;
//!   `prune_backups(dir, keep)` deletes the oldest backups (ordered by the number in the file
//!   name) so that `keep` remain and returns how many it deleted; other files are left alone;
//! * `read_bundle(path)` parses and validates a file: format 1, valid names, no duplicates,
//!   known parents. Unreadable files are `PermsError::Storage`, content problems are
//!   `PermsError::Invalid`.

use std::fs;
use std::path::{Path, PathBuf};

use super::json::{atomic_write, validate_bundle};
use super::{Bundle, Storage};
use crate::error::{PermsError, PermsResult};

const PREFIX: &str = "backup-";
const SUFFIX: &str = ".json";

/// Exports `storage` into `dir/backup-<now_secs>.json` and returns the path.
pub fn write_backup(storage: &dyn Storage, dir: &Path, now_secs: i64) -> PermsResult<PathBuf> {
    let bundle = storage.export()?;
    let mut text = serde_json::to_string_pretty(&bundle)?;
    text.push('\n');
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{PREFIX}{now_secs}{SUFFIX}"));
    atomic_write(&path, text.as_bytes())?;
    Ok(path)
}

/// The number in a `backup-<number>.json` file name, if it is one.
fn backup_number(file_name: &str) -> Option<i64> {
    let digits = file_name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Deletes the oldest backups in `dir` so that at most `keep` remain; returns how many were
/// deleted. A missing directory counts as having no backups.
pub fn prune_backups(dir: &Path, keep: usize) -> PermsResult<usize> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    let mut backups = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(number) = name.to_str().and_then(backup_number)
            && entry.file_type()?.is_file()
        {
            backups.push((number, entry.path()));
        }
    }
    backups.sort();
    let excess = backups.len().saturating_sub(keep);
    for (_, path) in backups.iter().take(excess) {
        fs::remove_file(path)?;
    }
    Ok(excess)
}

/// Reads and validates a bundle file written by [`write_backup`] or by an export.
pub fn read_bundle(path: &Path) -> PermsResult<Bundle> {
    let bytes = fs::read(path)?;
    let bundle: Bundle = serde_json::from_slice(&bytes).map_err(|e| {
        PermsError::Invalid(format!("{} is not a valid bundle: {e}", path.display()))
    })?;
    validate_bundle(&bundle)?;
    Ok(bundle)
}

#[cfg(test)]
mod tests {
    use super::super::json::JsonStorage;
    use super::super::json::testutil::{TempDir, sample_bundle};
    use super::super::memory::MemoryStorage;
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn filled_store() -> MemoryStorage {
        let store = MemoryStorage::new();
        store.import(&sample_bundle()).expect("import");
        store
    }

    #[test]
    fn write_and_read_back() {
        let dir = TempDir::new();
        let store = filled_store();
        let path = write_backup(&store, &dir.path().join("backups"), 1234).expect("backup");
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("backup-1234.json")
        );
        assert_eq!(
            read_bundle(&path).expect("read"),
            store.export().expect("export")
        );
    }

    #[test]
    fn backup_leaves_no_tmp_file() {
        let dir = TempDir::new();
        write_backup(&filled_store(), dir.path(), 1).expect("backup");
        assert_eq!(names(dir.path()), ["backup-1.json"]);
    }

    #[test]
    fn backup_is_pretty_json() {
        let dir = TempDir::new();
        let path = write_backup(&filled_store(), dir.path(), 5).expect("backup");
        assert!(
            fs::read_to_string(path)
                .expect("read")
                .contains("\n  \"format\"")
        );
    }

    #[test]
    fn same_second_overwrites() {
        let dir = TempDir::new();
        let store = filled_store();
        write_backup(&store, dir.path(), 5).expect("backup");
        write_backup(&store, dir.path(), 5).expect("backup");
        assert_eq!(names(dir.path()).len(), 1);
    }

    #[test]
    fn prune_sorts_numerically_not_alphabetically() {
        let dir = TempDir::new();
        let store = filled_store();
        for secs in [9, 10, 100, 2] {
            write_backup(&store, dir.path(), secs).expect("backup");
        }
        assert_eq!(prune_backups(dir.path(), 2).expect("prune"), 2);
        assert_eq!(names(dir.path()), ["backup-10.json", "backup-100.json"]);
    }

    #[test]
    fn prune_with_fewer_files_deletes_nothing() {
        let dir = TempDir::new();
        write_backup(&filled_store(), dir.path(), 1).expect("backup");
        assert_eq!(prune_backups(dir.path(), 5).expect("prune"), 0);
        assert_eq!(names(dir.path()).len(), 1);
    }

    #[test]
    fn prune_keep_zero_deletes_all_backups_only() {
        let dir = TempDir::new();
        write_backup(&filled_store(), dir.path(), 1).expect("backup");
        write_backup(&filled_store(), dir.path(), 2).expect("backup");
        fs::write(dir.path().join("notes.txt"), "x").expect("write");
        fs::write(dir.path().join("backup-abc.json"), "x").expect("write");
        assert_eq!(prune_backups(dir.path(), 0).expect("prune"), 2);
        assert_eq!(names(dir.path()), ["backup-abc.json", "notes.txt"]);
    }

    #[test]
    fn prune_missing_dir_is_ok() {
        let dir = TempDir::new();
        assert_eq!(
            prune_backups(&dir.path().join("none"), 3).expect("prune"),
            0
        );
    }

    #[test]
    fn read_rejects_garbage() {
        let dir = TempDir::new();
        let path = dir.path().join("b.json");
        fs::write(&path, "not json").expect("write");
        assert!(matches!(read_bundle(&path), Err(PermsError::Invalid(_))));
    }

    #[test]
    fn read_missing_file_is_storage_error() {
        let dir = TempDir::new();
        assert!(matches!(
            read_bundle(&dir.path().join("none.json")),
            Err(PermsError::Storage(_))
        ));
    }

    #[test]
    fn read_rejects_invalid_content() {
        let dir = TempDir::new();
        let mut bundle = sample_bundle();
        bundle.format = 3;
        let path = dir.path().join("b.json");
        fs::write(&path, serde_json::to_string(&bundle).expect("json")).expect("write");
        assert!(matches!(read_bundle(&path), Err(PermsError::Invalid(_))));

        let mut bundle = sample_bundle();
        bundle.groups.push(bundle.groups[0].clone());
        fs::write(&path, serde_json::to_string(&bundle).expect("json")).expect("write");
        assert!(matches!(read_bundle(&path), Err(PermsError::Invalid(_))));
    }

    #[test]
    fn backup_restores_into_json_storage() {
        let dir = TempDir::new();
        let source = JsonStorage::open(&dir.path().join("a")).expect("open");
        source.import(&sample_bundle()).expect("import");
        let path = write_backup(&source, &dir.path().join("backups"), 77).expect("backup");
        source.delete_group("admin").expect("delete");
        let target = JsonStorage::open(&dir.path().join("b")).expect("open");
        target
            .import(&read_bundle(&path).expect("read"))
            .expect("import");
        assert!(
            target
                .export()
                .expect("export")
                .groups
                .iter()
                .any(|g| g.name == "admin")
        );
    }
}
