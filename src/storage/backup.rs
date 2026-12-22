//! Backups, export and import of a [`Bundle`](super::Bundle) as one JSON file.
//!
//! Rules:
//! * `write_backup(storage, dir, now_secs)` writes `backup-<unix seconds>.json` (pretty JSON)
//!   into `dir` atomically (creating `dir` if needed) and returns its path. A backup is never
//!   overwritten: when the name is taken (same second) the next free `backup-<secs>-<n>.json`
//!   is used. A negative time counts as 0;
//!   `prune_backups(dir, keep)` deletes the oldest backups (ordered by the number in the file
//!   name, then by `n`) so that `keep` remain and returns how many it deleted; other files are
//!   left alone;
//! * `read_bundle(path)` parses and validates a file: format 1, valid names, no duplicates,
//!   known parents. A file larger than 64 MiB is refused without reading it. A leading UTF-8
//!   byte order mark is ignored. Unreadable files are `PermsError::Storage`, content problems
//!   (including garbage and oversize) are `PermsError::Invalid`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::json::{MAX_FILE_BYTES, atomic_write, read_capped, strip_bom, validate_bundle};
use super::{Bundle, Storage};
use crate::error::{PermsError, PermsResult};

const PREFIX: &str = "backup-";
const SUFFIX: &str = ".json";

/// Serialises backup writers of this process so that two of them cannot pick the same name.
static WRITE_LOCK: Mutex<()> = Mutex::new(());
/// How many same-second backups are tried before giving up.
const MAX_SAME_SECOND: u32 = 10_000;

/// Exports `storage` into `dir/backup-<now_secs>.json` and returns the path. An existing
/// backup is never replaced; see the module rules.
pub fn write_backup(storage: &dyn Storage, dir: &Path, now_secs: i64) -> PermsResult<PathBuf> {
    let bundle = storage.export()?;
    let mut text = serde_json::to_string_pretty(&bundle)?;
    text.push('\n');
    fs::create_dir_all(dir)?;
    let secs = now_secs.max(0);
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for n in 0..MAX_SAME_SECOND {
        let name = if n == 0 {
            format!("{PREFIX}{secs}{SUFFIX}")
        } else {
            format!("{PREFIX}{secs}-{n}{SUFFIX}")
        };
        let path = dir.join(name);
        if path.symlink_metadata().is_ok() {
            continue;
        }
        atomic_write(&path, text.as_bytes())?;
        return Ok(path);
    }
    Err(PermsError::Storage(format!(
        "too many backups in the same second in {}",
        dir.display()
    )))
}

/// The sort key of a `backup-<number>.json` or `backup-<number>-<n>.json` file name.
fn backup_number(file_name: &str) -> Option<(i64, u32)> {
    let body = file_name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    let (digits, extra) = match body.split_once('-') {
        Some((digits, extra)) => (digits, Some(extra)),
        None => (body, None),
    };
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(digits) {
        return None;
    }
    let extra = match extra {
        Some(extra) if all_digits(extra) => extra.parse().ok()?,
        Some(_) => return None,
        None => 0,
    };
    Some((digits.parse().ok()?, extra))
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
        if let Some(key) = name.to_str().and_then(backup_number)
            && entry.file_type()?.is_file()
        {
            backups.push((key, entry.path()));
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
    let bytes = match read_capped(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return Err(PermsError::Invalid(format!(
                "{} is too large: bundles are limited to {} MiB",
                path.display(),
                MAX_FILE_BYTES / (1024 * 1024)
            )));
        }
        Err(e) => return Err(e.into()),
    };
    let bundle: Bundle = serde_json::from_slice(strip_bom(&bytes)).map_err(|e| {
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
    fn same_second_gets_a_unique_name() {
        let dir = TempDir::new();
        let store = filled_store();
        write_backup(&store, dir.path(), 5).expect("backup");
        write_backup(&store, dir.path(), 5).expect("backup");
        assert_eq!(names(dir.path()), ["backup-5-1.json", "backup-5.json"]);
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

    #[test]
    fn same_second_many_times_keeps_every_backup_in_order() {
        let dir = TempDir::new();
        let store = filled_store();
        for _ in 0..12 {
            write_backup(&store, dir.path(), 50).expect("backup");
        }
        write_backup(&store, dir.path(), 51).expect("backup");
        write_backup(&store, dir.path(), 9).expect("backup");
        assert_eq!(names(dir.path()).len(), 14);
        // Oldest first: 9, then 50, 50-1 .. 50-11, then 51. Keep the newest three.
        assert_eq!(prune_backups(dir.path(), 3).expect("prune"), 11);
        assert_eq!(
            names(dir.path()),
            ["backup-50-10.json", "backup-50-11.json", "backup-51.json"]
        );
    }

    #[test]
    fn concurrent_backups_in_one_second_do_not_overwrite_each_other() {
        let dir = TempDir::new();
        let store = std::sync::Arc::new(filled_store());
        let path = std::sync::Arc::new(dir.path().to_path_buf());
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (store, path) = (store.clone(), path.clone());
                std::thread::spawn(move || write_backup(&*store, &path, 7).expect("backup"))
            })
            .collect();
        let mut written: Vec<PathBuf> = handles
            .into_iter()
            .map(|h| h.join().expect("join"))
            .collect();
        written.sort();
        written.dedup();
        assert_eq!(written.len(), 8);
        assert_eq!(names(dir.path()).len(), 8);
    }

    #[test]
    fn backup_number_parsing() {
        assert_eq!(backup_number("backup-5.json"), Some((5, 0)));
        assert_eq!(backup_number("backup-5-3.json"), Some((5, 3)));
        assert_eq!(backup_number("backup-007.json"), Some((7, 0)));
        for bad in [
            "backup-.json",
            "backup--5.json",
            "backup-5-.json",
            "backup-5-x.json",
            "backup-5-1-2.json",
            "backup-5.json.tmp",
            "backup-5.JSON",
            "xbackup-5.json",
            "backup-99999999999999999999.json",
            "backup-5.json.corrupt-1",
            "",
        ] {
            assert_eq!(backup_number(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn negative_time_counts_as_zero() {
        let dir = TempDir::new();
        let path = write_backup(&filled_store(), dir.path(), -5).expect("backup");
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("backup-0.json")
        );
        assert_eq!(prune_backups(dir.path(), 0).expect("prune"), 1);
    }

    #[test]
    fn prune_ignores_odd_names_and_directories() {
        let dir = TempDir::new();
        let store = filled_store();
        write_backup(&store, dir.path(), 1).expect("backup");
        write_backup(&store, dir.path(), 2).expect("backup");
        for odd in [
            "backup-3.json.tmp",
            "backup-4.json.corrupt-1",
            "backup-x.json",
            "Backup-5.json",
            "backup-99999999999999999999.json",
            "readme.txt",
        ] {
            fs::write(dir.path().join(odd), "x").expect("write");
        }
        fs::create_dir(dir.path().join("backup-6.json")).expect("dir");
        assert_eq!(prune_backups(dir.path(), 1).expect("prune"), 1);
        assert!(dir.path().join("backup-2.json").exists());
        assert!(!dir.path().join("backup-1.json").exists());
        assert!(dir.path().join("backup-6.json").is_dir());
        assert_eq!(prune_backups(dir.path(), usize::MAX).expect("prune"), 0);
        assert_eq!(prune_backups(dir.path(), 0).expect("prune"), 1);
        assert_eq!(names(dir.path()).len(), 7);
    }

    #[test]
    fn backup_directory_that_is_a_file_is_an_error() {
        let dir = TempDir::new();
        let file = dir.path().join("backups");
        fs::write(&file, "x").expect("write");
        assert!(write_backup(&filled_store(), &file, 1).is_err());
        assert!(prune_backups(&file, 1).is_err() || prune_backups(&file, 1) == Ok(0));
        assert_eq!(fs::read(&file).expect("read"), b"x");
        assert_eq!(names(dir.path()), ["backups"]);
    }

    #[test]
    fn read_bundle_edge_cases() {
        let dir = TempDir::new();
        let path = dir.path().join("b.json");
        let good = serde_json::to_vec(&sample_bundle()).expect("json");
        let mut bom = b"\xEF\xBB\xBF".to_vec();
        bom.extend(&good);
        fs::write(&path, &bom).expect("write");
        assert_eq!(read_bundle(&path).expect("bom"), sample_bundle());
        for garbage in [
            &b""[..],
            b"\xff\xfe\x00",
            b"[]",
            b"{}",
            b"{\"format\":1,\"groups\":5}",
            b"{\"format\":1,\"groups\":[{\"name\":1}]}",
            b"null",
        ] {
            fs::write(&path, garbage).expect("write");
            assert!(
                matches!(read_bundle(&path), Err(PermsError::Invalid(_))),
                "{garbage:?}"
            );
        }
        // A directory is not a bundle.
        let sub = dir.path().join("sub.json");
        fs::create_dir(&sub).expect("dir");
        assert!(read_bundle(&sub).is_err());
    }

    #[test]
    fn read_bundle_refuses_a_huge_file_without_loading_it() {
        let dir = TempDir::new();
        let path = dir.path().join("huge.json");
        let file = fs::File::create(&path).expect("create");
        file.set_len(MAX_FILE_BYTES + 1).expect("sparse");
        drop(file);
        match read_bundle(&path) {
            Err(PermsError::Invalid(message)) => assert!(message.contains("too large")),
            other => panic!("expected a size error, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn bundle_with_10000_groups_validates_and_backs_up() {
        let dir = TempDir::new();
        let groups: Vec<_> = (0..10_000)
            .map(|i| crate::model::Group::new(&format!("g{i}")))
            .collect();
        let bundle = Bundle {
            format: 1,
            groups,
            ..Bundle::default()
        };
        let store = MemoryStorage::new();
        store.import(&bundle).expect("import");
        let path = write_backup(&store, dir.path(), 1).expect("backup");
        assert_eq!(read_bundle(&path).expect("read").groups.len(), 10_000);
    }

    #[test]
    fn read_bundle_rejects_references_to_missing_things() {
        let dir = TempDir::new();
        let path = dir.path().join("b.json");
        let mut bundle = sample_bundle();
        bundle.tracks[0].groups.push("missing".into());
        fs::write(&path, serde_json::to_vec(&bundle).expect("json")).expect("write");
        assert!(matches!(read_bundle(&path), Err(PermsError::Invalid(_))));
        let mut bundle = sample_bundle();
        bundle.groups[0]
            .nodes
            .push(crate::model::Node::parent("missing"));
        fs::write(&path, serde_json::to_vec(&bundle).expect("json")).expect("write");
        assert!(matches!(read_bundle(&path), Err(PermsError::Invalid(_))));
        // A user whose primary group does not exist is restorable (see the json module).
        let mut bundle = sample_bundle();
        bundle.users[0].primary_group = "gone".into();
        fs::write(&path, serde_json::to_vec(&bundle).expect("json")).expect("write");
        assert!(read_bundle(&path).is_ok());
    }
}
