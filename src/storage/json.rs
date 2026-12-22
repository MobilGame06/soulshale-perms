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
//! * names are validated (`[a-z0-9_-]`, 1 to 64 characters) before they touch the file system,
//!   so a name can never escape the root;
//! * `export` reads everything; `import` validates the whole bundle (format, names, no
//!   duplicates, parent groups and track groups exist), writes all new files and only then
//!   removes the files that are not part of the bundle. An invalid bundle changes nothing.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::{Bundle, Storage, UserSummary};
use crate::error::{PermsError, PermsResult};
use crate::model::{Group, NodeKind, Track, User};

/// The data format version this build reads and writes.
const FORMAT: u32 = 1;
const MAX_NAME_LEN: usize = 64;

/// Whether `name` is a valid group or track name: `[a-z0-9_-]{1,64}`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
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

/// Writes `bytes` to `<path>.tmp` in the same directory, syncs it and renames it over `path`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> PermsResult<()> {
    let mut tmp_name = path
        .file_name()
        .ok_or_else(|| PermsError::Storage(format!("{} has no file name", path.display())))?
        .to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    let result = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        // Best effort: do not leave the temporary file behind.
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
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
    warnings: Mutex<Vec<String>>,
    /// Serialises writers so that `import` and single writes never interleave.
    write_lock: Mutex<()>,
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
        match fs::read_to_string(&format_path) {
            Ok(text) => {
                let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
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
        Ok(Self {
            root: root.to_path_buf(),
            warnings: Mutex::new(Vec::new()),
            write_lock: Mutex::new(()),
        })
    }

    /// Problems found while reading (corrupt files that were set aside); drains the list.
    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.warnings))
    }

    fn warn(&self, message: String) {
        lock(&self.warnings).push(message);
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
        let target = path.with_file_name(name);
        match fs::rename(path, &target) {
            Ok(()) => self.warn(format!(
                "{}: {reason}; moved to {}",
                path.display(),
                target.display()
            )),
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
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        match serde_json::from_slice::<T>(&bytes) {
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
        for entry in fs::read_dir(self.dir(kind))? {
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

    /// Deletes every `*.json` file in `kind` whose stem is not in `keep`.
    fn remove_others(&self, kind: &str, keep: &HashSet<String>) -> PermsResult<()> {
        for (stem, path) in self.json_files(kind)? {
            if !keep.contains(&stem) {
                remove_if_exists(&path)?;
            }
        }
        Ok(())
    }
}

impl Storage for JsonStorage {
    fn load_groups(&self) -> PermsResult<Vec<Group>> {
        self.read_groups()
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
        let _guard = lock(&self.write_lock);
        atomic_write(&self.user_path(user.uuid), &to_json(user)?)
    }

    fn delete_user(&self, uuid: u128) -> PermsResult<()> {
        let _guard = lock(&self.write_lock);
        remove_if_exists(&self.user_path(uuid))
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
        for (path, bytes) in group_files.iter().chain(&track_files).chain(&user_files) {
            atomic_write(path, bytes)?;
        }
        self.remove_others(
            "groups",
            &bundle.groups.iter().map(|g| g.name.clone()).collect(),
        )?;
        self.remove_others(
            "tracks",
            &bundle.tracks.iter().map(|t| t.name.clone()).collect(),
        )?;
        self.remove_others(
            "users",
            &bundle
                .users
                .iter()
                .map(|u| uuid_file_stem(u.uuid))
                .collect(),
        )?;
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
