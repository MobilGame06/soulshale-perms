//! JSON files on disk.
//!
//! Rules:
//! * layout under the root directory: `groups/<name>.json`, `tracks/<name>.json`,
//!   `users/<uuid as 32 lower-case hex digits>.json`, `format.json` (`{"format":1}`);
//! * `JsonStorage::open(root)` creates the directories; a missing `format.json` is written;
//!   a different format number than 1 is an error;
//! * every write goes to `<file>.tmp`, is synced and renamed over the target;
//! * a file that fails to parse (or whose content does not match its file name) is renamed to
//!   `<file>.corrupt-<unix seconds>` and skipped, with the problem reported by
//!   [`JsonStorage::take_warnings`]; such a file is never overwritten or deleted;
//! * names are validated (`[a-z0-9_-]`, 1 to 64 characters, not a Windows device name such as
//!   `con` or `com1`) before they touch the file system, so a name can never escape the root
//!   or open a device;
//! * file names must be canonical: an upper-case `A.json` or an upper-case hex user file does
//!   not match its content and is set aside like a corrupt file (on case-insensitive file
//!   systems it is the same file as the lower-case one);
//! * a UTF-8 byte order mark at the start of a file (Windows editors add one) is ignored; files
//!   larger than [`MAX_FILE_BYTES`] are never read into memory;
//! * `export` reads everything; `import` validates the whole bundle (format, names, no
//!   duplicates, parent groups and track groups exist). It then stages every file under a
//!   temporary name, and only when all of them are written does it swap them in and set the
//!   files that are not part of the bundle aside. Any failure undoes the swap, so the old data
//!   stays complete. A user whose primary group does not exist is accepted (a group can be
//!   deleted while users still name it; a backup of such a state must stay restorable).
//! * leftover `*.tmp` and `*.bak` files of a crash are never read and are deleted by `open`
//!   once they are older than a minute.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::{Bundle, ItemKind, Storage, StorageWarning, UserSummary};
use crate::error::{PermsError, PermsResult};
use crate::model::{Group, NodeKind, Track, User};

/// The data format version this build reads and writes.
const FORMAT: u32 = 1;
const MAX_NAME_LEN: usize = 64;
/// The largest file (data file or bundle) that is read into memory: 64 MiB.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Age after which a leftover temporary file counts as abandoned.
const STALE_TMP_SECS: u64 = 60;

/// Names Windows reserves for devices, with or without an extension.
fn is_reserved_device_name(name: &str) -> bool {
    if matches!(name, "con" | "prn" | "aux" | "nul") {
        return true;
    }
    let bytes = name.as_bytes();
    bytes.len() == 4
        && (name.starts_with("com") || name.starts_with("lpt"))
        && bytes[3].is_ascii_digit()
}

/// Whether `name` is a valid group or track name: `[a-z0-9_-]{1,64}` and not a name Windows
/// reserves for devices (`con`, `prn`, `aux`, `nul`, `com0`-`com9`, `lpt0`-`lpt9`), because a
/// file called `con.json` would open the console instead of a file.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !is_reserved_device_name(name)
        && name.len() <= MAX_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Returns `Invalid` unless `name` passes [`valid_name`]; `what` names the kind of thing.
pub fn check_name(what: &str, name: &str) -> PermsResult<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(PermsError::Invalid(format!(
            "invalid {what} name {name:?}: use 1 to {MAX_NAME_LEN} characters of a-z, 0-9, '_' and '-'"
        )))
    }
}

/// Validates a whole bundle without touching any storage. Shared by every `Storage::import`
/// and by `backup::read_bundle`.
pub fn validate_bundle(bundle: &Bundle) -> PermsResult<()> {
    if bundle.format != FORMAT {
        return Err(PermsError::Invalid(format!(
            "unsupported data format {} (expected {FORMAT})",
            bundle.format
        )));
    }
    let mut group_names = HashSet::new();
    for group in &bundle.groups {
        check_name("group", &group.name)?;
        if !group_names.insert(group.name.as_str()) {
            return Err(PermsError::Invalid(format!(
                "duplicate group {:?}",
                group.name
            )));
        }
    }
    for group in &bundle.groups {
        for node in &group.nodes {
            if let NodeKind::Parent(parent) = node.kind()
                && !group_names.contains(parent)
            {
                return Err(PermsError::Invalid(format!(
                    "group {:?} inherits from unknown group {parent:?}",
                    group.name
                )));
            }
        }
    }
    let mut track_names = HashSet::new();
    for track in &bundle.tracks {
        check_name("track", &track.name)?;
        if !track_names.insert(track.name.as_str()) {
            return Err(PermsError::Invalid(format!(
                "duplicate track {:?}",
                track.name
            )));
        }
        for group in &track.groups {
            if !group_names.contains(group.as_str()) {
                return Err(PermsError::Invalid(format!(
                    "track {:?} contains unknown group {group:?}",
                    track.name
                )));
            }
        }
    }
    let mut uuids = HashSet::new();
    for user in &bundle.users {
        check_name("primary group", &user.primary_group)?;
        if !uuids.insert(user.uuid) {
            return Err(PermsError::Invalid(format!(
                "duplicate user {}",
                uuid_file_stem(user.uuid)
            )));
        }
    }
    Ok(())
}

/// A UUID as 32 lower-case hex digits, the stem of its file name.
fn uuid_file_stem(uuid: u128) -> String {
    format!("{uuid:032x}")
}

static UNIQUE: AtomicU64 = AtomicU64::new(0);

/// A sibling of `path` named `<file name>.<process id>-<counter>.<extension>`, unique within
/// this process and (through the process id) between processes.
fn unique_sibling(path: &Path, extension: &str) -> Option<PathBuf> {
    let mut name = path.file_name()?.to_os_string();
    name.push(format!(
        ".{}-{}.{extension}",
        std::process::id(),
        UNIQUE.fetch_add(1, Ordering::Relaxed)
    ));
    Some(path.with_file_name(name))
}

/// Writes `bytes` to a uniquely named `*.tmp` file next to `path` and syncs it. The unique
/// name keeps two writers (two `JsonStorage` instances, two processes) from mixing their bytes
/// in one temporary file. On failure nothing is left behind.
fn write_tmp(path: &Path, bytes: &[u8]) -> PermsResult<PathBuf> {
    let tmp = unique_sibling(path, "tmp")
        .ok_or_else(|| PermsError::Storage(format!("{} has no file name", path.display())))?;
    let result = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(tmp)
}

/// Writes `bytes` to a temporary file in the same directory, syncs it and renames it over
/// `path`.
///
/// Readers see the old or the new content, never a mix. If the rename fails (on Windows for
/// example when the target is read-only or open without sharing) the error is returned, the old
/// file is untouched and the temporary file is removed.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> PermsResult<()> {
    let tmp = write_tmp(path, bytes)?;
    if let Err(e) = fs::rename(&tmp, path) {
        // Best effort: do not leave the temporary file behind.
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Reads a whole file, but fails with `InvalidData` instead of reading more than
/// [`MAX_FILE_BYTES`].
pub(super) fn read_capped(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let too_large = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file is larger than {} MiB", MAX_FILE_BYTES / (1024 * 1024)),
        )
    };
    let len = file.metadata()?.len();
    if len > MAX_FILE_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

/// `bytes` without a leading UTF-8 byte order mark.
pub(super) fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

fn to_json<T: Serialize>(value: &T) -> PermsResult<Vec<u8>> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    Ok(text.into_bytes())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Removes `path`; a file that is already gone is fine.
fn remove_if_exists(path: &Path) -> PermsResult<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The data store that keeps one JSON file per group, track and user.
pub struct JsonStorage {
    root: PathBuf,
    warnings: Mutex<Vec<StorageWarning>>,
    /// Serialises writers so that `import` and single writes never interleave.
    write_lock: Mutex<()>,
}

/// Best effort: deletes `*.tmp` and `*.bak` files that a crashed write or import left behind.
/// Only files older than [`STALE_TMP_SECS`] are touched, so a writer in another process that is
/// working right now keeps its file.
fn remove_stale_temp_files(root: &Path) {
    for dir in [
        root.to_path_buf(),
        root.join("groups"),
        root.join("tracks"),
        root.join("users"),
    ] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !(name.ends_with(".tmp") || name.ends_with(".bak")) {
                continue;
            }
            let old_enough = entry
                .metadata()
                .ok()
                .filter(std::fs::Metadata::is_file)
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age.as_secs() >= STALE_TMP_SECS);
            if old_enough {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl JsonStorage {
    /// Opens (and if needed creates) the store under `root`.
    ///
    /// Fails when `format.json` exists but is unreadable or names a format other than 1; the
    /// file is never overwritten in that case.
    pub fn open(root: &Path) -> PermsResult<Self> {
        for dir in ["groups", "tracks", "users"] {
            fs::create_dir_all(root.join(dir))?;
        }
        let format_path = root.join("format.json");
        match read_capped(&format_path) {
            Ok(bytes) => {
                let value: serde_json::Value =
                    serde_json::from_slice(strip_bom(&bytes)).map_err(|e| {
                        PermsError::Storage(format!("{} is not valid: {e}", format_path.display()))
                    })?;
                let format = value.get("format").and_then(serde_json::Value::as_u64);
                match format {
                    Some(f) if f == u64::from(FORMAT) => {}
                    Some(f) if f > u64::from(FORMAT) => {
                        return Err(PermsError::Storage(format!(
                            "data format {f} is newer than this plugin understands ({FORMAT})"
                        )));
                    }
                    _ => {
                        return Err(PermsError::Storage(format!(
                            "{} has an unsupported or missing format number",
                            format_path.display()
                        )));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                atomic_write(
                    &format_path,
                    format!("{{\"format\":{FORMAT}}}\n").as_bytes(),
                )?;
            }
            Err(e) => return Err(e.into()),
        }
        remove_stale_temp_files(root);
        Ok(Self {
            root: root.to_path_buf(),
            warnings: Mutex::new(Vec::new()),
            write_lock: Mutex::new(()),
        })
    }

    /// Problems found while reading (corrupt files that were set aside); drains the list.
    pub fn take_warnings(&self) -> Vec<String> {
        self.drain_warning_items()
            .into_iter()
            .map(|w| w.message)
            .collect()
    }

    fn drain_warning_items(&self) -> Vec<StorageWarning> {
        std::mem::take(&mut *lock(&self.warnings))
    }

    fn warn(&self, message: String) {
        lock(&self.warnings).push(StorageWarning {
            message,
            quarantined: None,
        });
    }

    /// A warning about a file that was set aside; the item is derived from the path.
    fn warn_quarantined(&self, path: &Path, message: String) {
        let kind = match path
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
        {
            Some("groups") => Some(ItemKind::Group),
            Some("tracks") => Some(ItemKind::Track),
            Some("users") => Some(ItemKind::User),
            _ => None,
        };
        let name = path.file_stem().and_then(|n| n.to_str()).map(str::to_owned);
        lock(&self.warnings).push(StorageWarning {
            message,
            quarantined: kind.zip(name),
        });
    }

    fn dir(&self, kind: &str) -> PathBuf {
        self.root.join(kind)
    }

    fn group_path(&self, name: &str) -> PathBuf {
        self.dir("groups").join(format!("{name}.json"))
    }

    fn track_path(&self, name: &str) -> PathBuf {
        self.dir("tracks").join(format!("{name}.json"))
    }

    fn user_path(&self, uuid: u128) -> PathBuf {
        self.dir("users")
            .join(format!("{}.json", uuid_file_stem(uuid)))
    }

    /// Moves a broken file aside and records why.
    fn quarantine(&self, path: &Path, reason: &str) {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".corrupt-{}", now_secs()));
        let mut target = path.with_file_name(&name);
        // Never replace an earlier quarantined file that has the same name and second.
        let mut n = 1;
        while target.exists() && n < 1000 {
            let mut numbered = name.clone();
            numbered.push(format!("-{n}"));
            target = path.with_file_name(numbered);
            n += 1;
        }
        match fs::rename(path, &target) {
            Ok(()) => self.warn_quarantined(
                path,
                format!(
                    "{}: {reason}; moved to {}",
                    path.display(),
                    target.display()
                ),
            ),
            Err(e) => self.warn(format!(
                "{}: {reason}; could not move it aside: {e}",
                path.display()
            )),
        }
    }

    /// Reads and parses one file; `check` must accept the value, otherwise the file counts as
    /// corrupt. Returns `Ok(None)` for a missing or quarantined file.
    fn read_file<T: DeserializeOwned>(
        &self,
        path: &Path,
        check: impl Fn(&T) -> bool,
    ) -> PermsResult<Option<T>> {
        let bytes = match read_capped(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                self.quarantine(path, &e.to_string());
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        match serde_json::from_slice::<T>(strip_bom(&bytes)) {
            Ok(value) if check(&value) => Ok(Some(value)),
            Ok(_) => {
                self.quarantine(path, "content does not match the file name");
                Ok(None)
            }
            Err(e) => {
                self.quarantine(path, &format!("invalid JSON ({e})"));
                Ok(None)
            }
        }
    }

    /// The `*.json` files of a directory, sorted by file name. Temporary and quarantined
    /// files do not end in `.json` and are not listed.
    fn json_files(&self, kind: &str) -> PermsResult<Vec<(String, PathBuf)>> {
        let mut files = Vec::new();
        let entries = match fs::read_dir(self.dir(kind)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(files),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            let Some(stem) = file_name.strip_suffix(".json") else {
                continue;
            };
            if entry.file_type()?.is_file() {
                files.push((stem.to_owned(), entry.path()));
            }
        }
        files.sort();
        Ok(files)
    }

    fn read_groups(&self) -> PermsResult<Vec<Group>> {
        let mut groups = Vec::new();
        for (stem, path) in self.json_files("groups")? {
            if let Some(group) = self.read_file::<Group>(&path, |g| g.name == stem)? {
                groups.push(group);
            }
        }
        Ok(groups)
    }

    fn read_tracks(&self) -> PermsResult<Vec<Track>> {
        let mut tracks = Vec::new();
        for (stem, path) in self.json_files("tracks")? {
            if let Some(track) = self.read_file::<Track>(&path, |t| t.name == stem)? {
                tracks.push(track);
            }
        }
        Ok(tracks)
    }

    fn read_users(&self) -> PermsResult<Vec<User>> {
        let mut users = Vec::new();
        for (stem, path) in self.json_files("users")? {
            if let Some(user) = self.read_file::<User>(&path, |u| uuid_file_stem(u.uuid) == stem)? {
                users.push(user);
            }
        }
        users.sort_by_key(|u| u.uuid);
        Ok(users)
    }

    /// The `*.json` files of `kind` that are not part of the import (`keep` holds the
    /// lower-case stems). Compared case-insensitively: on a case-insensitive file system a
    /// stray `A.json` is the file that was just written as `a.json` and must not be removed.
    fn files_not_in(&self, kind: &str, keep: &HashSet<String>) -> PermsResult<Vec<PathBuf>> {
        Ok(self
            .json_files(kind)?
            .into_iter()
            .filter(|(stem, _)| !keep.contains(&stem.to_ascii_lowercase()))
            .map(|(_, path)| path)
            .collect())
    }
}

/// The steps of an import, reported to the hook of [`JsonStorage::import_with_hook`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImportStep {
    /// Writing the n-th new file under a temporary name.
    Stage(usize),
    /// Moving the n-th staged file over its target.
    Commit(usize),
    /// Setting the n-th file that is not part of the bundle aside.
    Remove(usize),
    /// Everything is in place; the set-aside copies are about to be deleted.
    Finish,
}

/// How many files an import stages between two failure-hook rounds.
const STAGE_CHUNK: usize = 256;
/// Threads used to write staged files.
const STAGE_THREADS: usize = 8;

/// Writes the files with up to [`STAGE_THREADS`] threads; the results keep the input order.
fn write_parallel(files: &[(PathBuf, Vec<u8>)]) -> Vec<PermsResult<PathBuf>> {
    let per_thread = files.len().div_ceil(STAGE_THREADS).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = files
            .chunks(per_thread)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|(path, bytes)| write_tmp(path, bytes))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| {
                h.join().unwrap_or_else(|_| {
                    vec![Err(PermsError::Storage("a writer thread panicked".into()))]
                })
            })
            .collect()
    })
}

/// What to do to take back one step of an import.
enum Undo {
    /// Delete a staged file (or a file that did not exist before).
    Delete(PathBuf),
    /// Put the saved copy `.0` back at `.1`.
    Restore(PathBuf, PathBuf),
}

impl Storage for JsonStorage {
    fn load_groups(&self) -> PermsResult<Vec<Group>> {
        self.read_groups()
    }

    fn drain_warnings(&self) -> Vec<StorageWarning> {
        self.drain_warning_items()
    }

    fn save_group(&self, group: &Group) -> PermsResult<()> {
        check_name("group", &group.name)?;
        let _guard = lock(&self.write_lock);
        atomic_write(&self.group_path(&group.name), &to_json(group)?)
    }

    fn delete_group(&self, name: &str) -> PermsResult<()> {
        check_name("group", name)?;
        let _guard = lock(&self.write_lock);
        remove_if_exists(&self.group_path(name))
    }

    fn load_tracks(&self) -> PermsResult<Vec<Track>> {
        self.read_tracks()
    }

    fn save_track(&self, track: &Track) -> PermsResult<()> {
        check_name("track", &track.name)?;
        let _guard = lock(&self.write_lock);
        atomic_write(&self.track_path(&track.name), &to_json(track)?)
    }

    fn delete_track(&self, name: &str) -> PermsResult<()> {
        check_name("track", name)?;
        let _guard = lock(&self.write_lock);
        remove_if_exists(&self.track_path(name))
    }

    fn load_user(&self, uuid: u128) -> PermsResult<Option<User>> {
        self.read_file::<User>(&self.user_path(uuid), |u| u.uuid == uuid)
    }

    fn save_user(&self, user: &User) -> PermsResult<()> {
        check_name("primary group", &user.primary_group)?;
        let _guard = lock(&self.write_lock);
        atomic_write(&self.user_path(user.uuid), &to_json(user)?)
    }

    fn delete_user(&self, uuid: u128) -> PermsResult<()> {
        let _guard = lock(&self.write_lock);
        remove_if_exists(&self.user_path(uuid))
    }

    fn user_ids(&self) -> PermsResult<Vec<u128>> {
        // File names only, no file is opened. Names that are not a 32-digit hex id are skipped.
        let mut ids: Vec<u128> = self
            .json_files("users")?
            .into_iter()
            // Lower-case only, like the names the service writes and `read_users` accepts.
            .filter(|(stem, _)| {
                stem.len() == 32 && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
            .filter_map(|(stem, _)| u128::from_str_radix(&stem, 16).ok())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    fn list_users(&self) -> PermsResult<Vec<UserSummary>> {
        Ok(self
            .read_users()?
            .into_iter()
            .map(|u| UserSummary {
                uuid: u.uuid,
                name: u.name,
                primary_group: u.primary_group,
            })
            .collect())
    }

    fn export(&self) -> PermsResult<Bundle> {
        let _guard = lock(&self.write_lock);
        Ok(Bundle {
            format: FORMAT,
            groups: self.read_groups()?,
            tracks: self.read_tracks()?,
            users: self.read_users()?,
        })
    }

    fn import(&self, bundle: &Bundle) -> PermsResult<()> {
        self.import_with_hook(bundle, &mut |_| Ok(()))
    }
}

impl JsonStorage {
    /// `import` with a hook that is called before every step and may fail it; the tests use it
    /// to prove that a failure at any step leaves the old data complete.
    pub(crate) fn import_with_hook(
        &self,
        bundle: &Bundle,
        hook: &mut dyn FnMut(ImportStep) -> std::io::Result<()>,
    ) -> PermsResult<()> {
        validate_bundle(bundle)?;
        let _guard = lock(&self.write_lock);
        // Serialise everything first so that a failure here touches no file.
        let mut group_files = Vec::new();
        for group in &bundle.groups {
            group_files.push((self.group_path(&group.name), to_json(group)?));
        }
        let mut track_files = Vec::new();
        for track in &bundle.tracks {
            track_files.push((self.track_path(&track.name), to_json(track)?));
        }
        let mut user_files = Vec::new();
        for user in &bundle.users {
            user_files.push((self.user_path(user.uuid), to_json(user)?));
        }
        let files: Vec<(PathBuf, Vec<u8>)> = group_files
            .into_iter()
            .chain(track_files)
            .chain(user_files)
            .collect();
        let mut undo: Vec<Undo> = Vec::new();
        let mut saved: Vec<PathBuf> = Vec::new();
        match self.run_import(bundle, &files, hook, &mut undo, &mut saved) {
            Ok(()) => {
                for path in saved {
                    let _ = fs::remove_file(path);
                }
                Ok(())
            }
            Err(e) => {
                for step in undo.into_iter().rev() {
                    match step {
                        Undo::Delete(path) => {
                            let _ = fs::remove_file(path);
                        }
                        Undo::Restore(copy, target) => {
                            if fs::rename(&copy, &target).is_err() {
                                // A rename can fail where a copy works; never lose the data.
                                let _ =
                                    fs::copy(&copy, &target).and_then(|_| fs::remove_file(&copy));
                            }
                        }
                    }
                }
                Err(e)
            }
        }
    }

    /// Stage, commit, remove. Records in `undo` everything that has to be taken back and in
    /// `saved` the copies that are deleted after a success.
    fn run_import(
        &self,
        bundle: &Bundle,
        files: &[(PathBuf, Vec<u8>)],
        hook: &mut dyn FnMut(ImportStep) -> std::io::Result<()>,
        undo: &mut Vec<Undo>,
        saved: &mut Vec<PathBuf>,
    ) -> PermsResult<()> {
        // Phase 1: write everything under temporary names. Nothing visible changes yet.
        // Syncing every file is slow (milliseconds each), so a chunk is written by several
        // threads at once. The hook still runs once per file, in order, before its chunk.
        let mut staged: Vec<PathBuf> = Vec::with_capacity(files.len());
        for (chunk_no, chunk) in files.chunks(STAGE_CHUNK).enumerate() {
            let mut hook_error = None;
            let mut ready = 0;
            for i in 0..chunk.len() {
                if let Err(e) = hook(ImportStep::Stage(chunk_no * STAGE_CHUNK + i)) {
                    hook_error = Some(e);
                    break;
                }
                ready += 1;
            }
            let results = write_parallel(&chunk[..ready]);
            let mut write_error = None;
            for result in results {
                match result {
                    Ok(tmp) => {
                        undo.push(Undo::Delete(tmp.clone()));
                        staged.push(tmp);
                    }
                    Err(e) => write_error = write_error.or(Some(e)),
                }
            }
            if let Some(e) = write_error {
                return Err(e);
            }
            if let Some(e) = hook_error {
                return Err(e.into());
            }
        }
        // Phase 2: swap the staged files in, keeping a copy of every file they replace.
        for (i, ((path, _), tmp)) in files.iter().zip(&staged).enumerate() {
            hook(ImportStep::Commit(i))?;
            let existed = path.exists();
            if existed {
                let copy = unique_sibling(path, "bak").ok_or_else(|| {
                    PermsError::Storage(format!("{} has no file name", path.display()))
                })?;
                fs::copy(path, &copy)?;
                undo.push(Undo::Restore(copy.clone(), path.clone()));
                saved.push(copy);
            }
            fs::rename(tmp, path)?;
            if !existed {
                undo.push(Undo::Delete(path.clone()));
            }
        }
        // Phase 3: set the files that are not part of the bundle aside.
        let mut others = self.files_not_in(
            "groups",
            &bundle.groups.iter().map(|g| g.name.clone()).collect(),
        )?;
        others.extend(self.files_not_in(
            "tracks",
            &bundle.tracks.iter().map(|t| t.name.clone()).collect(),
        )?);
        others.extend(
            self.files_not_in(
                "users",
                &bundle
                    .users
                    .iter()
                    .map(|u| uuid_file_stem(u.uuid))
                    .collect(),
            )?,
        );
        for (i, path) in others.iter().enumerate() {
            hook(ImportStep::Remove(i))?;
            let Some(copy) = unique_sibling(path, "bak") else {
                continue;
            };
            match fs::rename(path, &copy) {
                Ok(()) => {
                    undo.push(Undo::Restore(copy.clone(), path.clone()));
                    saved.push(copy);
                }
                // Someone else removed it first: that is what we wanted anyway.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        hook(ImportStep::Finish)?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    use crate::model::{Group, Node, Track, User};
    use crate::storage::Bundle;

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// A unique directory under the system temp directory, removed on drop.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "soulshale-perms-test-{}-{}-{nanos}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn sample_bundle() -> Bundle {
        let mut admin = Group::new("admin");
        admin.nodes.push(Node::permission("a.b", true));
        admin.nodes.push(Node::parent("default"));
        let mut track = Track::new("staff");
        track.groups = vec!["default".into(), "admin".into()];
        let mut user = User::new(0xabc, "Steve", "admin");
        user.nodes.push(Node::permission("x.y", false));
        Bundle {
            format: 1,
            groups: vec![Group::new("default"), admin],
            tracks: vec![track],
            users: vec![user, User::new(7, "Alex", "default")],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::{TempDir, sample_bundle};
    use super::*;
    use crate::model::{HasNodes, Node};

    fn open(dir: &TempDir) -> JsonStorage {
        JsonStorage::open(dir.path()).expect("open")
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn valid_names() {
        assert!(valid_name("admin"));
        assert!(valid_name("a-b_c9"));
        assert!(valid_name(&"a".repeat(64)));
    }

    #[test]
    fn invalid_names() {
        for name in ["", "A", "a/b", "../x", "a.b", "a b", "ä", &"a".repeat(65)] {
            assert!(!valid_name(name), "{name:?} should be invalid");
        }
    }

    #[test]
    fn open_creates_layout_and_format() {
        let dir = TempDir::new();
        let root = dir.path().join("data");
        JsonStorage::open(&root).expect("open");
        for sub in ["groups", "tracks", "users"] {
            assert!(root.join(sub).is_dir());
        }
        let text = fs::read_to_string(root.join("format.json")).expect("format");
        assert_eq!(text.trim(), "{\"format\":1}");
    }

    #[test]
    fn open_is_repeatable() {
        let dir = TempDir::new();
        open(&dir);
        open(&dir);
    }

    #[test]
    fn newer_format_is_an_error() {
        let dir = TempDir::new();
        fs::write(dir.path().join("format.json"), "{\"format\":2}").expect("write");
        match JsonStorage::open(dir.path()) {
            Err(PermsError::Storage(_)) => {}
            other => panic!("expected a storage error, got {:?}", other.map(|_| ())),
        }
        // The file was left alone.
        let text = fs::read_to_string(dir.path().join("format.json")).expect("read");
        assert_eq!(text, "{\"format\":2}");
    }

    #[test]
    fn unreadable_format_is_an_error() {
        let dir = TempDir::new();
        fs::write(dir.path().join("format.json"), "nonsense").expect("write");
        assert!(JsonStorage::open(dir.path()).is_err());
        fs::write(dir.path().join("format.json"), "{}").expect("write");
        assert!(JsonStorage::open(dir.path()).is_err());
    }

    #[test]
    fn group_round_trip() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut group = Group::new("admin");
        group.set_node(Node::permission("a.b", true));
        store.save_group(&group).expect("save");
        assert_eq!(store.load_groups().expect("load"), vec![group.clone()]);
        group.set_node(Node::permission("c", false));
        store.save_group(&group).expect("overwrite");
        assert_eq!(store.load_groups().expect("load"), vec![group]);
    }

    #[test]
    fn groups_load_sorted() {
        let dir = TempDir::new();
        let store = open(&dir);
        for name in ["zeta", "alpha", "mid"] {
            store.save_group(&Group::new(name)).expect("save");
        }
        let names: Vec<String> = store
            .load_groups()
            .expect("load")
            .into_iter()
            .map(|g| g.name)
            .collect();
        assert_eq!(names, ["alpha", "mid", "zeta"]);
    }

    #[test]
    fn track_round_trip() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut track = Track::new("staff");
        track.groups = vec!["a".into(), "b".into()];
        store.save_track(&track).expect("save");
        assert_eq!(store.load_tracks().expect("load"), vec![track]);
    }

    #[test]
    fn user_round_trip_and_file_name() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut user = User::new(0x1234, "Steve", "default");
        user.set_node(Node::permission("a", true).expiring_at(99));
        store.save_user(&user).expect("save");
        assert_eq!(store.load_user(0x1234).expect("load"), Some(user));
        let expected = format!("{:032x}.json", 0x1234u128);
        assert_eq!(files_in(&dir.path().join("users")), vec![expected]);
    }

    #[test]
    fn missing_user_is_none() {
        let dir = TempDir::new();
        let store = open(&dir);
        assert_eq!(store.load_user(5).expect("load"), None);
    }

    #[test]
    fn user_file_is_pretty_printed() {
        let dir = TempDir::new();
        let store = open(&dir);
        store
            .save_user(&User::new(1, "A", "default"))
            .expect("save");
        let text = fs::read_to_string(dir.path().join("users").join(format!("{:032x}.json", 1)))
            .expect("read");
        assert!(text.contains("\n  \"name\""));
    }

    #[test]
    fn list_users_is_sorted_summary() {
        let dir = TempDir::new();
        let store = open(&dir);
        store.save_user(&User::new(9, "Nine", "vip")).expect("save");
        store
            .save_user(&User::new(2, "Two", "default"))
            .expect("save");
        assert_eq!(
            store.list_users().expect("list"),
            vec![
                UserSummary {
                    uuid: 2,
                    name: "Two".into(),
                    primary_group: "default".into()
                },
                UserSummary {
                    uuid: 9,
                    name: "Nine".into(),
                    primary_group: "vip".into()
                },
            ]
        );
    }

    #[test]
    fn deleting_missing_items_is_ok() {
        let dir = TempDir::new();
        let store = open(&dir);
        store.delete_group("nope").expect("group");
        store.delete_track("nope").expect("track");
        store.delete_user(42).expect("user");
    }

    #[test]
    fn delete_removes_files() {
        let dir = TempDir::new();
        let store = open(&dir);
        store.save_group(&Group::new("g")).expect("save");
        store.save_track(&Track::new("t")).expect("save");
        store.save_user(&User::new(3, "U", "g")).expect("save");
        store.delete_group("g").expect("delete");
        store.delete_track("t").expect("delete");
        store.delete_user(3).expect("delete");
        assert!(store.load_groups().expect("load").is_empty());
        assert!(store.load_tracks().expect("load").is_empty());
        assert!(store.list_users().expect("load").is_empty());
    }

    #[test]
    fn invalid_names_are_rejected_everywhere() {
        let dir = TempDir::new();
        let store = open(&dir);
        for name in ["../x", "a/b", "A", "", &"a".repeat(65)] {
            let group = Group {
                name: name.to_owned(),
                nodes: Vec::new(),
            };
            let track = Track {
                name: name.to_owned(),
                groups: Vec::new(),
            };
            assert!(matches!(
                store.save_group(&group),
                Err(PermsError::Invalid(_))
            ));
            assert!(matches!(
                store.save_track(&track),
                Err(PermsError::Invalid(_))
            ));
            assert!(matches!(
                store.delete_group(name),
                Err(PermsError::Invalid(_))
            ));
            assert!(matches!(
                store.delete_track(name),
                Err(PermsError::Invalid(_))
            ));
        }
        // Nothing escaped the root.
        assert!(!dir.path().join("x.json").exists());
        assert!(files_in(&dir.path().join("groups")).is_empty());
    }

    #[test]
    fn atomic_write_leaves_no_tmp_file() {
        let dir = TempDir::new();
        let store = open(&dir);
        store.save_group(&Group::new("g")).expect("save");
        store.save_user(&User::new(1, "U", "g")).expect("save");
        store.import(&sample_bundle()).expect("import");
        for sub in ["groups", "tracks", "users", ""] {
            let names = files_in(&dir.path().join(sub));
            assert!(
                names.iter().all(|n| !n.ends_with(".tmp")),
                "tmp file left in {sub:?}: {names:?}"
            );
        }
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = TempDir::new();
        let path = dir.path().join("f.json");
        atomic_write(&path, b"one").expect("write");
        atomic_write(&path, b"two").expect("write");
        assert_eq!(fs::read(&path).expect("read"), b"two");
        assert_eq!(files_in(dir.path()), ["f.json"]);
    }

    #[test]
    fn corrupt_file_is_quarantined_and_rest_loads() {
        let dir = TempDir::new();
        let store = open(&dir);
        store.save_group(&Group::new("good")).expect("save");
        let bad = dir.path().join("groups").join("bad.json");
        fs::write(&bad, "{ not json").expect("write");
        let groups = store.load_groups().expect("load");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "good");
        assert!(!bad.exists());
        let names = files_in(&dir.path().join("groups"));
        assert!(names.iter().any(|n| n.starts_with("bad.json.corrupt-")));
        let warnings = store.take_warnings();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("bad.json"));
        // Draining empties the list, and a second load has nothing new to report.
        assert!(store.take_warnings().is_empty());
        store.load_groups().expect("load");
        assert!(store.take_warnings().is_empty());
    }

    #[test]
    fn corrupt_user_and_mismatching_file_are_quarantined() {
        let dir = TempDir::new();
        let store = open(&dir);
        let users = dir.path().join("users");
        let uuid_file = users.join(format!("{:032x}.json", 5));
        fs::write(&uuid_file, "[]").expect("write");
        assert_eq!(store.load_user(5).expect("load"), None);
        // A valid user stored under the wrong file name is not trusted either.
        let wrong = users.join(format!("{:032x}.json", 6));
        let json = serde_json::to_string(&User::new(7, "X", "default")).expect("json");
        fs::write(&wrong, json).expect("write");
        assert!(store.list_users().expect("list").is_empty());
        assert_eq!(store.take_warnings().len(), 2);
    }

    #[test]
    fn corrupt_file_is_never_overwritten_by_load() {
        let dir = TempDir::new();
        let store = open(&dir);
        let bad = dir.path().join("tracks").join("t.json");
        fs::write(&bad, "oops").expect("write");
        assert!(store.load_tracks().expect("load").is_empty());
        let quarantined = files_in(&dir.path().join("tracks"));
        assert_eq!(quarantined.len(), 1);
        let content =
            fs::read_to_string(dir.path().join("tracks").join(&quarantined[0])).expect("read");
        assert_eq!(content, "oops");
    }

    #[test]
    fn export_import_round_trip() {
        let dir = TempDir::new();
        let store = open(&dir);
        let bundle = sample_bundle();
        store.import(&bundle).expect("import");
        let mut expected = bundle.clone();
        expected.groups.sort_by(|a, b| a.name.cmp(&b.name));
        expected.users.sort_by_key(|u| u.uuid);
        assert_eq!(store.export().expect("export"), expected);

        let other_dir = TempDir::new();
        let other = open(&other_dir);
        other
            .import(&store.export().expect("export"))
            .expect("import");
        assert_eq!(other.export().expect("export"), expected);
    }

    #[test]
    fn import_removes_data_not_in_bundle() {
        let dir = TempDir::new();
        let store = open(&dir);
        store.save_group(&Group::new("old")).expect("save");
        store.save_track(&Track::new("old")).expect("save");
        store.save_user(&User::new(99, "Old", "old")).expect("save");
        store.import(&sample_bundle()).expect("import");
        let bundle = store.export().expect("export");
        assert!(bundle.groups.iter().all(|g| g.name != "old"));
        assert!(bundle.tracks.iter().all(|t| t.name != "old"));
        assert!(bundle.users.iter().all(|u| u.uuid != 99));
        assert_eq!(bundle.users.len(), 2);
    }

    #[test]
    fn import_keeps_quarantined_files() {
        let dir = TempDir::new();
        let store = open(&dir);
        let bad = dir.path().join("groups").join("bad.json");
        fs::write(&bad, "x").expect("write");
        store.load_groups().expect("load");
        store.import(&sample_bundle()).expect("import");
        let names = files_in(&dir.path().join("groups"));
        assert!(names.iter().any(|n| n.contains(".corrupt-")));
    }

    fn assert_import_rejected(bundle: &Bundle) {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut original = Group::new("keep");
        original.set_node(Node::permission("k", true));
        store.save_group(&original).expect("save");
        store.save_user(&User::new(1, "U", "keep")).expect("save");
        let before = store.export().expect("export");
        assert!(matches!(store.import(bundle), Err(PermsError::Invalid(_))));
        assert_eq!(store.export().expect("export"), before);
    }

    #[test]
    fn import_rejects_wrong_format() {
        let mut bundle = sample_bundle();
        bundle.format = 2;
        assert_import_rejected(&bundle);
        bundle.format = 0;
        assert_import_rejected(&bundle);
    }

    #[test]
    fn import_rejects_duplicates() {
        let mut bundle = sample_bundle();
        bundle.groups.push(Group::new("admin"));
        assert_import_rejected(&bundle);

        let mut bundle = sample_bundle();
        bundle.tracks.push(Track::new("staff"));
        assert_import_rejected(&bundle);

        let mut bundle = sample_bundle();
        bundle.users.push(User::new(7, "Dup", "default"));
        assert_import_rejected(&bundle);
    }

    #[test]
    fn import_rejects_unknown_parent_and_track_group() {
        let mut bundle = sample_bundle();
        bundle.groups[1].nodes.push(Node::parent("ghost"));
        assert_import_rejected(&bundle);

        let mut bundle = sample_bundle();
        bundle.tracks[0].groups.push("ghost".into());
        assert_import_rejected(&bundle);
    }

    #[test]
    fn import_rejects_invalid_names() {
        let mut bundle = sample_bundle();
        bundle.groups[0].name = "../evil".into();
        assert_import_rejected(&bundle);

        let mut bundle = sample_bundle();
        bundle.tracks[0].name = "Staff".into();
        assert_import_rejected(&bundle);

        let mut bundle = sample_bundle();
        bundle.users[0].primary_group = "A/B".into();
        assert_import_rejected(&bundle);
    }

    #[test]
    fn export_of_empty_store() {
        let dir = TempDir::new();
        let store = open(&dir);
        assert_eq!(
            store.export().expect("export"),
            Bundle {
                format: 1,
                ..Bundle::default()
            }
        );
    }

    #[test]
    fn data_survives_reopen() {
        let dir = TempDir::new();
        {
            let store = open(&dir);
            store.import(&sample_bundle()).expect("import");
        }
        let store = open(&dir);
        assert_eq!(store.export().expect("export").groups.len(), 2);
    }
}

#[cfg(test)]
mod edge_tests {
    use super::testutil::{TempDir, sample_bundle};
    use super::*;
    use crate::model::Node;
    use std::sync::Arc;
    use std::time::Instant;

    fn open(dir: &TempDir) -> JsonStorage {
        JsonStorage::open(dir.path()).expect("open")
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn user_file(dir: &TempDir, uuid: u128) -> PathBuf {
        dir.path().join("users").join(format!("{uuid:032x}.json"))
    }

    #[test]
    fn windows_device_names_are_invalid() {
        for name in [
            "con", "prn", "aux", "nul", "com1", "com0", "com9", "lpt1", "lpt9", "lpt0",
        ] {
            assert!(!valid_name(name), "{name} must be rejected");
        }
        for name in [
            "console", "com", "com10", "lpt", "com1a", "nu", "auxx", "c0m1",
        ] {
            assert!(valid_name(name), "{name} must stay valid");
        }
        let dir = TempDir::new();
        let store = open(&dir);
        assert!(matches!(
            store.save_group(&Group::new("con")),
            Err(PermsError::Invalid(_))
        ));
        assert!(matches!(
            store.delete_track("nul"),
            Err(PermsError::Invalid(_))
        ));
        let mut bundle = sample_bundle();
        bundle.groups[0].name = "com1".into();
        assert!(matches!(store.import(&bundle), Err(PermsError::Invalid(_))));
    }

    #[test]
    fn names_with_dot_or_space_at_the_end_are_invalid() {
        for name in [
            "a.",
            "a ",
            "a.json",
            " a",
            "a\u{0}",
            "a\u{202e}",
            "a:b",
            "a*",
        ] {
            assert!(!valid_name(name), "{name:?}");
        }
    }

    #[test]
    fn longest_name_round_trips() {
        let dir = TempDir::new();
        let store = open(&dir);
        let name = "z".repeat(64);
        store.save_group(&Group::new(&name)).expect("save");
        let mut track = Track::new(&name);
        track.groups = vec![name.clone()];
        store.save_track(&track).expect("save");
        assert_eq!(store.load_groups().expect("load")[0].name, name);
        store.delete_group(&name).expect("delete");
        assert!(store.load_groups().expect("load").is_empty());
    }

    #[test]
    fn deep_and_unicode_root_works() {
        let dir = TempDir::new();
        let mut root = dir.path().join("Ünïcödé-日本語-ルート");
        for _ in 0..8 {
            root = root.join("a".repeat(30));
        }
        let store = match JsonStorage::open(&root) {
            Ok(store) => store,
            Err(e) => {
                // A platform without long path support may refuse; it must be an error.
                assert!(matches!(e, PermsError::Storage(_)));
                return;
            }
        };
        let name = "n".repeat(64);
        store.save_group(&Group::new(&name)).expect("save");
        assert_eq!(store.load_groups().expect("load").len(), 1);
        store.import(&sample_bundle()).expect("import");
        assert_eq!(store.export().expect("export").groups.len(), 2);
    }

    #[test]
    fn stray_upper_case_group_file_is_set_aside() {
        let dir = TempDir::new();
        let store = open(&dir);
        store.save_group(&Group::new("a")).expect("save");
        let stray = dir.path().join("groups").join("A.json");
        let json = serde_json::to_string(&Group::new("a")).expect("json");
        fs::write(&stray, json).expect("write");
        let case_insensitive = names(&dir.path().join("groups")).len() == 1;
        let groups = store.load_groups().expect("load");
        assert_eq!(groups.len(), 1);
        assert!(groups.iter().all(|g| g.name == "a"));
        if !case_insensitive {
            assert_eq!(store.take_warnings().len(), 1);
        }
    }

    #[test]
    fn upper_case_hex_user_file_is_set_aside_not_read() {
        let dir = TempDir::new();
        let store = open(&dir);
        let uuid = 0xabcdef_u128;
        let upper = dir.path().join("users").join(format!("{uuid:032X}.json"));
        let json = serde_json::to_string(&User::new(uuid, "Hand", "default")).expect("json");
        fs::write(&upper, json).expect("write");
        let listed = store.list_users().expect("list");
        // Never two entries for one user, whatever the file system.
        assert!(listed.len() <= 1);
        if listed.is_empty() {
            assert_eq!(store.take_warnings().len(), 1);
            assert!(
                names(&dir.path().join("users"))
                    .iter()
                    .any(|n| n.contains(".corrupt-"))
            );
        }
    }

    #[test]
    fn wrong_or_odd_uuid_file_names_are_not_trusted() {
        let dir = TempDir::new();
        let store = open(&dir);
        let users = dir.path().join("users");
        let json = serde_json::to_string(&User::new(5, "X", "default")).expect("json");
        for name in [
            "5.json",
            "short.json",
            &format!("{}.json", "f".repeat(40)),
            ".json",
        ] {
            fs::write(users.join(name), &json).expect("write");
        }
        assert!(store.list_users().expect("list").is_empty());
        assert!(!store.take_warnings().is_empty());
        assert_eq!(store.load_user(5).expect("load"), None);
    }

    fn corrupt_group_is_quarantined(content: &[u8]) {
        let dir = TempDir::new();
        let store = open(&dir);
        store.save_group(&Group::new("ok")).expect("save");
        fs::write(dir.path().join("groups").join("bad.json"), content).expect("write");
        let groups = store.load_groups().expect("load must not fail");
        assert_eq!(groups.len(), 1);
        assert_eq!(store.take_warnings().len(), 1);
        assert_eq!(store.export().expect("export").groups.len(), 1);
    }

    #[test]
    fn corrupt_contents_are_quarantined() {
        corrupt_group_is_quarantined(b"");
        corrupt_group_is_quarantined(b"{\"name\":\"bad\",\"nodes\":[{\"key\":\"a\"");
        corrupt_group_is_quarantined(b"{\"name\":5,\"nodes\":7}");
        corrupt_group_is_quarantined(b"{\"name\":\"bad\",\"nodes\":[{\"key\":1}]}");
        corrupt_group_is_quarantined(
            b"{\"name\":\"bad\",\"nodes\":[{\"key\":\"a\",\"expiry_ms\":1.5}]}",
        );
        corrupt_group_is_quarantined(b"{\"name\":\"b\xff\xfed\",\"nodes\":[]}");
        corrupt_group_is_quarantined(&[0xff, 0xfe, 0x00, 0x01]);
        corrupt_group_is_quarantined(b"null");
        corrupt_group_is_quarantined(b"\x00\x00\x00\x00");
    }

    #[test]
    fn bom_prefixed_files_load() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut group = Group::new("bom");
        group.nodes.push(Node::permission("a.b", true));
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend(serde_json::to_vec(&group).expect("json"));
        fs::write(dir.path().join("groups").join("bom.json"), &bytes).expect("write");
        let user = User::new(9, "Bom", "bom");
        let mut ubytes = b"\xEF\xBB\xBF".to_vec();
        ubytes.extend(serde_json::to_vec(&user).expect("json"));
        fs::write(user_file(&dir, 9), &ubytes).expect("write");
        assert_eq!(store.load_groups().expect("load"), vec![group]);
        assert_eq!(store.load_user(9).expect("load"), Some(user));
        assert!(store.take_warnings().is_empty());
    }

    #[test]
    fn format_json_edge_cases() {
        let dir = TempDir::new();
        let path = dir.path().join("format.json");
        fs::write(&path, b"\xEF\xBB\xBF{\"format\":1}").expect("write");
        JsonStorage::open(dir.path()).expect("bom format");
        for bad in [
            &b""[..],
            b"{\"format\":0}",
            b"{\"format\":-1}",
            b"{\"format\":\"1\"}",
            b"{\"format\":1.5}",
            b"{\"format\":99999999999999999999}",
            b"[1]",
            b"\xff\xfe",
        ] {
            fs::write(&path, bad).expect("write");
            assert!(
                matches!(JsonStorage::open(dir.path()), Err(PermsError::Storage(_))),
                "{bad:?}"
            );
            assert_eq!(fs::read(&path).expect("read"), bad, "never overwritten");
        }
        fs::remove_file(&path).expect("remove");
        fs::create_dir(&path).expect("dir");
        assert!(JsonStorage::open(dir.path()).is_err());
        fs::remove_dir(&path).expect("remove");
        JsonStorage::open(dir.path()).expect("missing is created");
        assert!(path.is_file());
    }

    #[test]
    fn root_that_is_a_file_is_an_error() {
        let dir = TempDir::new();
        let file = dir.path().join("root");
        fs::write(&file, "x").expect("write");
        assert!(JsonStorage::open(&file).is_err());
        let root = dir.path().join("r2");
        fs::create_dir(&root).expect("dir");
        fs::write(root.join("groups"), "x").expect("write");
        assert!(JsonStorage::open(&root).is_err());
    }

    #[test]
    fn expiry_extremes_round_trip() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut user = User::new(1, "Max", "default");
        user.nodes
            .push(Node::permission("a", true).expiring_at(i64::MAX));
        user.nodes
            .push(Node::permission("b", true).expiring_at(i64::MIN));
        user.nodes
            .push(Node::permission("b", true).expiring_at(i64::MIN));
        store.save_user(&user).expect("save");
        assert_eq!(store.load_user(1).expect("load"), Some(user));
    }

    #[test]
    fn duplicate_nodes_are_kept_as_written() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut group = Group::new("dup");
        group.nodes = vec![Node::permission("a", true); 3];
        store.save_group(&group).expect("save");
        assert_eq!(store.load_groups().expect("load")[0].nodes.len(), 3);
    }

    #[test]
    fn oversized_file_is_set_aside_without_being_read() {
        let dir = TempDir::new();
        let store = open(&dir);
        let big = dir.path().join("groups").join("big.json");
        let file = File::create(&big).expect("create");
        file.set_len(MAX_FILE_BYTES + 1).expect("sparse");
        drop(file);
        assert!(store.load_groups().expect("load").is_empty());
        let warnings = store.take_warnings();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("larger than"));
    }

    #[test]
    fn large_valid_file_loads() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut group = Group::new("fat");
        let node = Node::permission(&"p".repeat(200), true);
        group.nodes = vec![node; 200_000];
        store.save_group(&group).expect("save");
        let size = fs::metadata(dir.path().join("groups").join("fat.json"))
            .expect("meta")
            .len();
        assert!(size > 20 * 1024 * 1024 && size < MAX_FILE_BYTES, "{size}");
        assert_eq!(store.load_groups().expect("load")[0].nodes.len(), 200_000);
    }

    #[test]
    fn many_users_list_quickly() {
        list_many_users(2_000);
    }

    /// 20,000 users; slow on Windows because of the file creations: run with `--ignored`.
    #[test]
    #[ignore]
    fn twenty_thousand_users_list_quickly() {
        list_many_users(20_000);
    }

    fn list_many_users(count: u128) {
        let dir = TempDir::new();
        let store = open(&dir);
        let start = Instant::now();
        for i in 0..count {
            let mut u = User::new(i * 7919 + 1, &format!("Player{i}"), "default");
            u.nodes.push(Node::permission("a.b", true));
            fs::write(user_file(&dir, u.uuid), to_json(&u).expect("json")).expect("write");
        }
        let written = start.elapsed();
        let start = Instant::now();
        let listed = store.list_users().expect("list");
        let listing = start.elapsed();
        assert_eq!(listed.len() as u128, count);
        assert!(listed.windows(2).all(|w| w[0].uuid < w[1].uuid));
        eprintln!("{count} users: write {written:?}, list {listing:?}");
        assert!(listing.as_secs() < 30);
        // One bad file among many does not stop the listing.
        fs::write(user_file(&dir, 1), "x").expect("write");
        assert_eq!(store.list_users().expect("list").len() as u128, count - 1);
    }

    #[test]
    fn directory_in_place_of_a_file() {
        let dir = TempDir::new();
        let store = open(&dir);
        let path = dir.path().join("groups").join("g.json");
        fs::create_dir(&path).expect("dir");
        assert!(store.load_groups().expect("load").is_empty());
        assert!(store.save_group(&Group::new("g")).is_err());
        assert!(path.is_dir());
        assert!(
            names(&dir.path().join("groups"))
                .iter()
                .all(|n| !n.ends_with(".tmp"))
        );
        assert!(store.delete_group("g").is_err());
        fs::create_dir(user_file(&dir, 4)).expect("dir");
        assert!(store.load_user(4).is_err());
        assert!(store.list_users().expect("list").is_empty());
        assert!(store.export().is_ok());
    }

    #[test]
    fn read_only_target_reports_or_replaces_and_never_corrupts() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut group = Group::new("ro");
        store.save_group(&group).expect("save");
        let path = dir.path().join("groups").join("ro.json");
        let old = fs::read(&path).expect("read");
        let mut perms = fs::metadata(&path).expect("meta").permissions();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms).expect("perms");
        group.nodes.push(Node::permission("new", true));
        let result = store.save_group(&group);
        let now = fs::read(&path).expect("read");
        match result {
            // Windows refuses to replace a read-only file; Unix replaces it (directory rights).
            Err(_) => assert_eq!(now, old, "the old file must stay intact"),
            Ok(()) => assert_ne!(now, old),
        }
        assert!(
            names(&dir.path().join("groups"))
                .iter()
                .all(|n| !n.ends_with(".tmp"))
        );
        let mut perms = fs::metadata(&path).expect("meta").permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&path, perms).expect("perms");
    }

    #[test]
    fn rename_over_a_file_that_is_open_for_reading() {
        let dir = TempDir::new();
        let path = dir.path().join("f.json");
        atomic_write(&path, b"old").expect("write");
        let mut reader = File::open(&path).expect("open");
        let result = atomic_write(&path, b"new");
        let mut seen = String::new();
        reader.read_to_string(&mut seen).expect("read");
        drop(reader);
        match result {
            // Rust opens files with shared delete on Windows, so this normally succeeds; the
            // open handle keeps reading the old content.
            Ok(()) => assert_eq!(fs::read(&path).expect("read"), b"new"),
            Err(_) => assert_eq!(fs::read(&path).expect("read"), b"old"),
        }
        assert_eq!(seen, "old");
        assert!(names(dir.path()).iter().all(|n| !n.ends_with(".tmp")));
    }

    #[test]
    fn failed_write_keeps_old_content_and_leaves_no_tmp() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut group = Group::new("g");
        store.save_group(&group).expect("save");
        let before = store.load_groups().expect("load");
        // Replace the target directory by a file: every write must fail cleanly.
        let groups = dir.path().join("groups");
        let moved = dir.path().join("groups-moved");
        fs::rename(&groups, &moved).expect("move");
        fs::write(&groups, "not a directory").expect("file");
        group.nodes.push(Node::permission("x", true));
        assert!(store.save_group(&group).is_err());
        assert!(store.import(&sample_bundle()).is_err());
        assert_eq!(fs::read(&groups).expect("read"), b"not a directory");
        fs::remove_file(&groups).expect("remove");
        fs::rename(&moved, &groups).expect("restore");
        assert_eq!(store.load_groups().expect("load"), before);
        for sub in ["groups", "tracks", "users", ""] {
            assert!(
                names(&dir.path().join(sub))
                    .iter()
                    .all(|n| !n.ends_with(".tmp"))
            );
        }
    }

    #[test]
    fn leftover_tmp_and_corrupt_files_do_not_break_loading() {
        let dir = TempDir::new();
        {
            let store = open(&dir);
            store.save_group(&Group::new("g")).expect("save");
        }
        let groups = dir.path().join("groups");
        fs::write(groups.join("g.json.tmp"), "{ half").expect("write");
        fs::write(groups.join("g.json.123-4.tmp"), "{ half").expect("write");
        fs::write(groups.join("g.json.corrupt-1700000000"), "old").expect("write");
        fs::write(groups.join("x.json.5-6.bak"), "old").expect("write");
        let store = open(&dir);
        assert_eq!(store.load_groups().expect("load").len(), 1);
        assert!(store.take_warnings().is_empty());
        store.save_group(&Group::new("g")).expect("save again");
        store.import(&sample_bundle()).expect("import");
        assert!(names(&groups).contains(&"g.json.corrupt-1700000000".to_owned()));
    }

    #[test]
    fn stale_tmp_files_are_cleaned_by_open_but_fresh_ones_are_kept() {
        let dir = TempDir::new();
        open(&dir);
        let old = dir.path().join("groups").join("a.json.1-1.tmp");
        let fresh = dir.path().join("groups").join("b.json.1-2.tmp");
        fs::write(&old, "x").expect("write");
        fs::write(&fresh, "x").expect("write");
        let file = File::options().write(true).open(&old).expect("open");
        file.set_modified(SystemTime::now() - std::time::Duration::from_secs(3600))
            .expect("mtime");
        drop(file);
        open(&dir);
        assert!(!old.exists());
        assert!(fresh.exists());
    }

    #[test]
    fn quarantine_never_replaces_an_earlier_quarantined_file() {
        let dir = TempDir::new();
        let store = open(&dir);
        let bad = dir.path().join("groups").join("bad.json");
        for i in 0..3 {
            fs::write(&bad, format!("broken {i}")).expect("write");
            store.load_groups().expect("load");
        }
        let kept = names(&dir.path().join("groups"));
        assert_eq!(kept.len(), 3, "{kept:?}");
    }

    #[test]
    fn two_storages_writing_the_same_file_never_tear_it() {
        let dir = TempDir::new();
        let a = Arc::new(open(&dir));
        let b = Arc::new(open(&dir));
        let mut handles = Vec::new();
        for (id, store) in [(0, a.clone()), (1, b.clone())] {
            handles.push(std::thread::spawn(move || {
                let mut failures = 0;
                for i in 0..150 {
                    let mut group = Group::new("shared");
                    group.nodes = (0..50)
                        .map(|n| Node::permission(&format!("w{id}.n{i}.{n}"), true))
                        .collect();
                    if store.save_group(&group).is_err() {
                        failures += 1;
                    }
                }
                failures
            }));
        }
        let reader = {
            let store = a.clone();
            std::thread::spawn(move || {
                for _ in 0..300 {
                    let groups = store.load_groups().expect("load");
                    assert!(groups.len() <= 1);
                }
            })
        };
        let failures: i32 = handles.into_iter().map(|h| h.join().expect("join")).sum();
        reader.join().expect("reader");
        eprintln!("concurrent write failures: {failures}");
        assert!(a.take_warnings().is_empty(), "a torn file was quarantined");
        assert!(b.take_warnings().is_empty());
        let groups = a.load_groups().expect("load");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].nodes.len(), 50);
        let prefix = &groups[0].nodes[0].key[..2];
        assert!(groups[0].nodes.iter().all(|n| n.key.starts_with(prefix)));
        assert_eq!(names(&dir.path().join("groups")), ["shared.json"]);
    }

    #[test]
    fn readers_never_see_a_partial_file_while_it_is_replaced() {
        let dir = TempDir::new();
        let store = Arc::new(open(&dir));
        store
            .save_user(&User::new(1, "U", "default"))
            .expect("save");
        let writer = {
            let store = store.clone();
            std::thread::spawn(move || {
                for i in 0..200 {
                    let mut user = User::new(1, "U", "default");
                    user.nodes = (0..100)
                        .map(|n| Node::permission(&format!("k{i}.{n}"), true))
                        .collect();
                    let _ = store.save_user(&user);
                }
            })
        };
        for _ in 0..400 {
            // A transient error is allowed, a torn file is not (it would be quarantined).
            let _ = store.load_user(1);
        }
        writer.join().expect("join");
        assert!(store.take_warnings().is_empty(), "a reader saw a torn file");
    }

    #[test]
    fn import_of_1000_groups() {
        import_many_groups(1_000);
    }

    /// 10,000 groups; about a minute on Windows because of the file creations: `--ignored`.
    #[test]
    #[ignore]
    fn import_of_10000_groups() {
        import_many_groups(10_000);
    }

    fn import_many_groups(count: usize) {
        let dir = TempDir::new();
        let store = open(&dir);
        let groups: Vec<Group> = (0..count).map(|i| Group::new(&format!("g{i}"))).collect();
        let mut bundle = Bundle {
            format: 1,
            groups,
            ..Bundle::default()
        };
        let mut chain = Group::new("chain");
        chain.nodes.push(Node::parent("g0"));
        bundle.groups.push(chain);
        let start = Instant::now();
        store.import(&bundle).expect("import");
        eprintln!("import {count} groups: {:?}", start.elapsed());
        assert_eq!(store.load_groups().expect("load").len(), count + 1);
        assert!(
            names(&dir.path().join("groups"))
                .iter()
                .all(|n| n.ends_with(".json"))
        );
    }

    fn user_with_primary(primary: &str) -> Bundle {
        Bundle {
            format: 1,
            groups: vec![Group::new("default")],
            tracks: Vec::new(),
            users: vec![User {
                uuid: 1,
                name: "U".into(),
                primary_group: primary.into(),
                nodes: Vec::new(),
            }],
        }
    }

    #[test]
    fn user_whose_primary_group_is_missing_is_accepted() {
        let dir = TempDir::new();
        let store = open(&dir);
        let bundle = user_with_primary("gone");
        store.import(&bundle).expect("import");
        assert_eq!(store.export().expect("export"), bundle);
        // A user node that points to a missing group is accepted for the same reason.
        let mut bundle = user_with_primary("default");
        bundle.users[0].nodes.push(Node::parent("gone"));
        store.import(&bundle).expect("import");
    }

    #[test]
    fn invalid_primary_group_cannot_be_saved() {
        let dir = TempDir::new();
        let store = open(&dir);
        for bad in ["", "Default", "../x", "con"] {
            let user = User {
                uuid: 1,
                name: "U".into(),
                primary_group: bad.into(),
                nodes: Vec::new(),
            };
            assert!(
                matches!(store.save_user(&user), Err(PermsError::Invalid(_))),
                "{bad:?}"
            );
        }
        assert!(store.list_users().expect("list").is_empty());
    }

    #[test]
    fn import_rejects_case_variants_and_missing_references() {
        let dir = TempDir::new();
        let store = open(&dir);
        let mut bundle = sample_bundle();
        bundle.groups.push(Group {
            name: "Default".into(),
            nodes: Vec::new(),
        });
        assert!(matches!(store.import(&bundle), Err(PermsError::Invalid(_))));
        let mut bundle = sample_bundle();
        bundle.tracks.push(Track {
            name: "STAFF".into(),
            groups: Vec::new(),
        });
        assert!(matches!(store.import(&bundle), Err(PermsError::Invalid(_))));
        let mut bundle = sample_bundle();
        bundle.tracks[0].groups.push("missing".into());
        assert!(matches!(store.import(&bundle), Err(PermsError::Invalid(_))));
        let mut bundle = sample_bundle();
        bundle.groups[0].nodes.push(Node::parent("missing"));
        assert!(matches!(store.import(&bundle), Err(PermsError::Invalid(_))));
        assert!(store.export().expect("export").groups.is_empty());
    }

    #[test]
    fn import_failure_at_every_step_keeps_old_data() {
        let dir = TempDir::new();
        let store = open(&dir);
        // Old data overlaps with the bundle (admin, user 7) and has extras.
        let mut old_admin = Group::new("admin");
        old_admin.nodes.push(Node::permission("old.admin", true));
        store.save_group(&old_admin).expect("save");
        store.save_group(&Group::new("legacy")).expect("save");
        store.save_track(&Track::new("legacy")).expect("save");
        store
            .save_user(&User::new(7, "Old Alex", "legacy"))
            .expect("save");
        store
            .save_user(&User::new(99, "Gone", "legacy"))
            .expect("save");
        let before = store.export().expect("export");
        let listing = || -> Vec<Vec<String>> {
            ["", "groups", "tracks", "users"]
                .iter()
                .map(|s| names(&dir.path().join(s)))
                .collect()
        };
        let files_before = listing();

        let mut steps = 0usize;
        let mut seen_remove = false;
        let mut seen_commit = false;
        store
            .import_with_hook(&sample_bundle(), &mut |step| {
                steps += 1;
                seen_remove |= matches!(step, ImportStep::Remove(_));
                seen_commit |= matches!(step, ImportStep::Commit(_));
                Ok(())
            })
            .expect("counting run");
        assert!(steps >= 10 && seen_remove && seen_commit, "{steps}");
        store.import(&before).expect("reset");
        assert_eq!(store.export().expect("export"), before);
        assert_eq!(listing(), files_before);

        for fail_at in 0..steps {
            let mut count = 0usize;
            let result = store.import_with_hook(&sample_bundle(), &mut |step| {
                let hit = count == fail_at;
                count += 1;
                if hit {
                    Err(std::io::Error::other(format!("injected at {step:?}")))
                } else {
                    Ok(())
                }
            });
            assert!(result.is_err(), "step {fail_at} did not fail");
            assert_eq!(
                store.export().expect("export"),
                before,
                "after failing step {fail_at}"
            );
            assert_eq!(
                listing(),
                files_before,
                "stray files after failing step {fail_at}"
            );
            assert!(store.take_warnings().is_empty());
        }
        store.import(&sample_bundle()).expect("import");
        for sub in ["groups", "tracks", "users", ""] {
            assert!(
                names(&dir.path().join(sub))
                    .iter()
                    .all(|n| !n.ends_with(".tmp") && !n.ends_with(".bak")),
                "{sub}"
            );
        }
    }

    #[test]
    fn import_keeps_a_case_variant_of_an_imported_name() {
        // On a case-insensitive file system a stray `A.json` is the file that import just
        // wrote as `a.json`; it must not be deleted afterwards.
        let dir = TempDir::new();
        let store = open(&dir);
        let bundle = Bundle {
            format: 1,
            groups: vec![Group::new("a")],
            ..Bundle::default()
        };
        fs::write(
            dir.path().join("groups").join("A.json"),
            serde_json::to_string(&Group::new("a")).expect("json"),
        )
        .expect("write");
        store.import(&bundle).expect("import");
        assert_eq!(store.export().expect("export").groups.len(), 1);
    }

    #[test]
    fn import_while_another_instance_adds_files() {
        let dir = TempDir::new();
        let importer = Arc::new(open(&dir));
        let other = Arc::new(open(&dir));
        let adder = {
            let other = other.clone();
            std::thread::spawn(move || {
                for i in 0..100 {
                    let _ = other.save_group(&Group::new(&format!("new{i}")));
                }
            })
        };
        let mut failures = 0;
        for _ in 0..5 {
            if importer.import(&sample_bundle()).is_err() {
                failures += 1;
            }
        }
        adder.join().expect("join");
        eprintln!("import failures during concurrent adds: {failures}");
        let groups = importer.load_groups().expect("load");
        assert!(groups.iter().any(|g| g.name == "admin"));
        assert!(importer.take_warnings().is_empty());
    }
}
