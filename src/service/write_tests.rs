//! Tests of reported storage warnings (issue 1) and of user writes that happen outside the
//! state lock (issue 2).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::storage::json::JsonStorage;
use crate::storage::json::testutil::TempDir;
use crate::storage::memory::MemoryStorage;

const T0: i64 = 1_000;
const TIMEOUT: Duration = Duration::from_secs(10);

fn settings() -> ServiceSettings {
    ServiceSettings {
        server: "main".to_owned(),
        default_group: "default".to_owned(),
        limit_grants: false,
    }
}

fn clock() -> Clock {
    Arc::new(|| T0)
}

fn global() -> ContextSet {
    ContextSet::global()
}

fn files(dir: &TempDir, kind: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.path().join(kind))
        .expect("read dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn corrupt_files(dir: &TempDir, kind: &str) -> Vec<String> {
    files(dir, kind)
        .into_iter()
        .filter(|n| n.contains(".corrupt-"))
        .collect()
}

fn break_file(dir: &TempDir, kind: &str, name: &str) {
    std::fs::write(
        dir.path().join(kind).join(format!("{name}.json")),
        b"{ not json",
    )
    .expect("write");
}

fn json_service() -> (TempDir, Arc<JsonStorage>, PermsService) {
    let dir = TempDir::new();
    let store = Arc::new(JsonStorage::open(dir.path()).expect("open"));
    let svc = PermsService::new(store.clone(), settings(), clock()).expect("new");
    (dir, store, svc)
}

fn deny_default(svc: &PermsService) {
    svc.set_node(
        &HolderRef::Group("default".into()),
        Node::permission("secret.thing", false),
        TempMode::Replace,
    )
    .expect("deny");
}

// --- issue 1: warnings ----------------------------------------------------------------------

#[test]
fn corrupt_group_at_startup_yields_a_warning() {
    let dir = TempDir::new();
    let store = Arc::new(JsonStorage::open(dir.path()).expect("open"));
    store.save_group(&Group::new("vip")).expect("save");
    break_file(&dir, "groups", "vip");
    let svc = PermsService::new(store.clone(), settings(), clock()).expect("new");
    let warnings = svc.take_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("vip.json")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("not loaded")),
        "{warnings:?}"
    );
    assert!(svc.take_warnings().is_empty(), "drained");
    assert!(svc.group("vip").is_none());
    assert_eq!(corrupt_files(&dir, "groups").len(), 1);
}

#[test]
fn corrupt_default_at_startup_is_reported_loudly_and_keeps_the_file() {
    let dir = TempDir::new();
    {
        let store = Arc::new(JsonStorage::open(dir.path()).expect("open"));
        let svc = PermsService::new(store, settings(), clock()).expect("new");
        deny_default(&svc);
    }
    let original = std::fs::read(dir.path().join("groups").join("default.json")).expect("read");
    break_file(&dir, "groups", "default");
    let store = Arc::new(JsonStorage::open(dir.path()).expect("open"));
    let svc = PermsService::new(store, settings(), clock()).expect("new");
    let warnings = svc.take_warnings();
    assert!(warnings.iter().any(|w| w.contains("EMPTY")), "{warnings:?}");
    assert!(svc.group("default").expect("default").nodes.is_empty());
    let quarantined = corrupt_files(&dir, "groups");
    assert_eq!(quarantined.len(), 1);
    // The quarantined file is the broken one and it is not deleted by later work.
    svc.reload().expect("reload");
    assert_eq!(corrupt_files(&dir, "groups"), quarantined);
    assert_ne!(original, b"{ not json");
}

#[test]
fn corrupt_default_at_reload_keeps_the_old_nodes() {
    let (dir, _store, svc) = json_service();
    deny_default(&svc);
    assert!(svc.take_warnings().is_empty());
    break_file(&dir, "groups", "default");
    svc.reload().expect("reload");
    let warnings = svc.take_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("keeping the previous")),
        "{warnings:?}"
    );
    let nodes = svc.group("default").expect("default").nodes;
    assert!(
        nodes.iter().any(|n| n.key == "secret.thing" && !n.value),
        "deny node survived: {nodes:?}"
    );
    assert_eq!(corrupt_files(&dir, "groups").len(), 1);
    // The previous version was written back, so the next reload sees a valid file and
    // reports nothing new; the set-aside file stays.
    svc.reload().expect("reload");
    assert!(svc.take_warnings().is_empty());
    assert!(
        svc.group("default")
            .expect("default")
            .nodes
            .iter()
            .any(|n| n.key == "secret.thing")
    );
    assert_eq!(corrupt_files(&dir, "groups").len(), 1);
}

#[test]
fn corrupt_track_at_reload_keeps_the_old_track() {
    let (dir, _store, svc) = json_service();
    svc.create_group("vip").expect("group");
    svc.create_track("ranks").expect("track");
    break_file(&dir, "tracks", "ranks");
    svc.reload().expect("reload");
    let warnings = svc.take_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("track ranks")),
        "{warnings:?}"
    );
    assert!(svc.track("ranks").is_some());
    assert_eq!(corrupt_files(&dir, "tracks").len(), 1);
    svc.reload().expect("reload");
    assert!(svc.take_warnings().is_empty());
    assert!(svc.track("ranks").is_some());
}

#[test]
fn two_corrupt_files_give_two_warnings() {
    let dir = TempDir::new();
    let store = Arc::new(JsonStorage::open(dir.path()).expect("open"));
    store.save_group(&Group::new("a")).expect("save");
    store.save_group(&Group::new("b")).expect("save");
    break_file(&dir, "groups", "a");
    break_file(&dir, "groups", "b");
    let svc = PermsService::new(store, settings(), clock()).expect("new");
    let warnings = svc.take_warnings();
    let about = |name: &str| {
        warnings
            .iter()
            .filter(|w| w.contains(&format!("group {name}:")))
            .count()
    };
    assert_eq!(about("a"), 1, "{warnings:?}");
    assert_eq!(about("b"), 1, "{warnings:?}");
    assert_eq!(corrupt_files(&dir, "groups").len(), 2);
}

#[test]
fn a_new_quarantine_is_reported_again() {
    let (dir, _store, svc) = json_service();
    deny_default(&svc);
    for round in 1..=2 {
        break_file(&dir, "groups", "default");
        svc.reload().expect("reload");
        assert!(!svc.take_warnings().is_empty(), "round {round}");
        assert_eq!(corrupt_files(&dir, "groups").len(), round);
    }
}

#[test]
fn warnings_found_outside_new_and_reload_are_drained_too() {
    let (dir, _store, svc) = json_service();
    let bad = dir
        .path()
        .join("users")
        .join(format!("{:032x}.json", 7u128));
    std::fs::write(&bad, b"garbage").expect("write");
    assert!(svc.user(7).expect("user").is_none());
    let warnings = svc.take_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

// --- issue 2: writes outside the lock --------------------------------------------------------

/// A store whose `save_user` can be made to wait, can fail, and logs every save.
struct Gated {
    inner: MemoryStorage,
    block: AtomicBool,
    entered: AtomicUsize,
    released: Mutex<bool>,
    cv: Condvar,
    fail: AtomicBool,
    delay: Mutex<Duration>,
    log: Mutex<Vec<(u128, String, usize)>>,
}

impl Gated {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryStorage::new(),
            block: AtomicBool::new(false),
            entered: AtomicUsize::new(0),
            released: Mutex::new(false),
            cv: Condvar::new(),
            fail: AtomicBool::new(false),
            delay: Mutex::new(Duration::ZERO),
            log: Mutex::new(Vec::new()),
        })
    }
    fn block_writes(&self) {
        *self.released.lock().expect("lock") = false;
        self.block.store(true, Ordering::SeqCst);
    }
    fn release(&self) {
        self.block.store(false, Ordering::SeqCst);
        *self.released.lock().expect("lock") = true;
        self.cv.notify_all();
    }
    fn wait_entered(&self, n: usize) {
        let start = Instant::now();
        while self.entered.load(Ordering::SeqCst) < n {
            assert!(start.elapsed() < TIMEOUT, "save_user was never called");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Storage for Gated {
    fn load_groups(&self) -> PermsResult<Vec<Group>> {
        self.inner.load_groups()
    }
    fn save_group(&self, group: &Group) -> PermsResult<()> {
        self.inner.save_group(group)
    }
    fn delete_group(&self, name: &str) -> PermsResult<()> {
        self.inner.delete_group(name)
    }
    fn load_tracks(&self) -> PermsResult<Vec<Track>> {
        self.inner.load_tracks()
    }
    fn save_track(&self, track: &Track) -> PermsResult<()> {
        self.inner.save_track(track)
    }
    fn delete_track(&self, name: &str) -> PermsResult<()> {
        self.inner.delete_track(name)
    }
    fn load_user(&self, uuid: u128) -> PermsResult<Option<User>> {
        self.inner.load_user(uuid)
    }
    fn save_user(&self, user: &User) -> PermsResult<()> {
        self.entered.fetch_add(1, Ordering::SeqCst);
        if self.block.load(Ordering::SeqCst) {
            let mut released = self.released.lock().expect("lock");
            while !*released {
                released = self.cv.wait(released).expect("wait");
            }
        }
        let delay = *self.delay.lock().expect("lock");
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(PermsError::Storage("disk full".to_owned()));
        }
        self.log
            .lock()
            .expect("lock")
            .push((user.uuid, user.name.clone(), user.nodes.len()));
        self.inner.save_user(user)
    }
    fn delete_user(&self, uuid: u128) -> PermsResult<()> {
        self.inner.delete_user(uuid)
    }
    fn list_users(&self) -> PermsResult<Vec<UserSummary>> {
        self.inner.list_users()
    }
    fn export(&self) -> PermsResult<Bundle> {
        self.inner.export()
    }
    fn import(&self, bundle: &Bundle) -> PermsResult<()> {
        self.inner.import(bundle)
    }
}

fn gated_service() -> (Arc<Gated>, Arc<PermsService>) {
    let store = Gated::new();
    let svc = Arc::new(PermsService::new(store.clone(), settings(), clock()).expect("new"));
    (store, svc)
}

/// Runs `f` on another thread and fails when it takes longer than the timeout.
fn within_timeout<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(TIMEOUT).expect("call was blocked")
}

#[test]
fn a_blocked_user_write_does_not_block_checks() {
    let (store, svc) = gated_service();
    svc.player_joined(2, "Bob", global()).expect("join");
    svc.set_node(
        &HolderRef::Group("default".into()),
        Node::permission("some.perm", true),
        TempMode::Replace,
    )
    .expect("node");
    store.block_writes();
    let joiner = {
        let svc = Arc::clone(&svc);
        thread::spawn(move || svc.player_joined(1, "Alice", global()).expect("join"))
    };
    store.wait_entered(2);
    for _ in 0..3 {
        let svc2 = Arc::clone(&svc);
        let result = within_timeout(move || svc2.check(2, "some.perm"));
        assert_eq!(result, Some(true));
    }
    // The joining player is already online with a view while its file is still unwritten.
    let svc2 = Arc::clone(&svc);
    assert_eq!(
        within_timeout(move || svc2.check(1, "some.perm")),
        Some(true)
    );
    assert!(store.inner.load_user(1).expect("load").is_none());
    store.release();
    joiner.join().expect("joiner");
    assert_eq!(
        store.inner.load_user(1).expect("load").expect("user").name,
        "Alice"
    );
}

#[test]
fn an_offline_read_sees_the_value_that_is_still_being_written() {
    let (store, svc) = gated_service();
    store.block_writes();
    let joiner = {
        let svc = Arc::clone(&svc);
        thread::spawn(move || svc.player_joined(1, "Alice", global()).expect("join"))
    };
    store.wait_entered(1);
    svc.player_left(1);
    let user = svc.user(1).expect("user").expect("pending value");
    assert_eq!(user.name, "Alice");
    store.release();
    joiner.join().expect("joiner");
    assert!(store.inner.load_user(1).expect("load").is_some());
}

#[test]
fn write_order_per_user_is_preserved() {
    let (store, svc) = gated_service();
    // The join's write is held back while an edit of the same user is requested.
    store.block_writes();
    let joiner = {
        let svc = Arc::clone(&svc);
        thread::spawn(move || svc.player_joined(1, "Alice", global()).expect("join"))
    };
    store.wait_entered(1);
    let editor = {
        let svc = Arc::clone(&svc);
        thread::spawn(move || {
            svc.set_node(
                &HolderRef::User(1),
                Node::permission("later.edit", true),
                TempMode::Replace,
            )
            .expect("edit");
        })
    };
    thread::sleep(Duration::from_millis(50));
    store.release();
    joiner.join().expect("joiner");
    editor.join().expect("editor");
    let stored = store.inner.load_user(1).expect("load").expect("user");
    assert!(
        stored.nodes.iter().any(|n| n.key == "later.edit"),
        "newest wins"
    );
    let log = store.log.lock().expect("lock").clone();
    let counts: Vec<usize> = log.iter().map(|(_, _, n)| *n).collect();
    assert!(counts.windows(2).all(|w| w[0] <= w[1]), "{log:?}");
    assert_eq!(svc.user(1).expect("user").expect("user"), stored);
}

#[test]
fn concurrent_edits_and_joins_end_with_memory_equal_to_storage() {
    let (store, svc) = gated_service();
    svc.player_joined(1, "Alice", global()).expect("join");
    let mut handles = Vec::new();
    for t in 0..6 {
        let svc = Arc::clone(&svc);
        handles.push(thread::spawn(move || {
            for i in 0..15 {
                if t % 2 == 0 {
                    svc.set_node(
                        &HolderRef::User(1),
                        Node::permission(&format!("p.{t}.{i}"), true),
                        TempMode::Replace,
                    )
                    .expect("edit");
                } else {
                    svc.player_joined(1, &format!("Name{t}{i}"), global())
                        .expect("join");
                }
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread");
    }
    let memory = svc.user(1).expect("user").expect("user");
    let stored = store.inner.load_user(1).expect("load").expect("user");
    assert_eq!(memory, stored);
    assert_eq!(stored.nodes.len(), 45);
}

#[test]
fn a_failing_deferred_write_is_a_warning_and_is_retried_on_rejoin() {
    let (store, svc) = gated_service();
    store.fail.store(true, Ordering::SeqCst);
    svc.player_joined(1, "Alice", global())
        .expect("join still works");
    assert!(svc.check(1, "anything").is_none());
    let warnings = svc.take_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("disk full"), "{warnings:?}");
    assert!(store.inner.load_user(1).expect("load").is_none());
    // Not lost: an offline read still sees it, and the next join writes it again.
    assert!(svc.user(1).expect("user").is_some());
    store.fail.store(false, Ordering::SeqCst);
    svc.player_left(1);
    svc.player_joined(1, "Alice", global()).expect("rejoin");
    assert!(svc.take_warnings().is_empty());
    assert!(store.inner.load_user(1).expect("load").is_some());
}

#[test]
fn a_failing_deferred_write_is_retried_by_the_next_change() {
    let (store, svc) = gated_service();
    store.fail.store(true, Ordering::SeqCst);
    svc.player_joined(1, "Alice", global()).expect("join");
    store.fail.store(false, Ordering::SeqCst);
    svc.set_node(
        &HolderRef::User(1),
        Node::permission("x", true),
        TempMode::Replace,
    )
    .expect("edit");
    let stored = store.inner.load_user(1).expect("load").expect("user");
    assert_eq!(stored.name, "Alice");
    assert_eq!(stored.nodes.len(), 1);
}

#[test]
fn joining_new_and_renamed_players_still_persists() {
    let (store, svc) = gated_service();
    let mut old = User::new(5, "OldName", "default");
    old.nodes.push(Node::permission("keep.me", true));
    store.inner.save_user(&old).expect("save");
    svc.player_joined(5, "NewName", global()).expect("join");
    svc.player_joined(6, "Fresh", global()).expect("join");
    let renamed = store.inner.load_user(5).expect("load").expect("user");
    assert_eq!(renamed.name, "NewName");
    assert!(renamed.nodes.iter().any(|n| n.key == "keep.me"));
    assert_eq!(
        store.inner.load_user(6).expect("load").expect("user").name,
        "Fresh"
    );
    // An unchanged rejoin writes nothing.
    let before = store.log.lock().expect("lock").len();
    svc.player_left(5);
    svc.player_joined(5, "NewName", global()).expect("join");
    assert_eq!(store.log.lock().expect("lock").len(), before);
}

/// Prints how long a permission check waits while a join writes slowly. Before the change the
/// write ran under the state lock, so the check waited for the whole write.
#[test]
#[ignore = "timing measurement, run with --ignored --nocapture"]
fn lock_hold_time_during_a_slow_join_write() {
    let (store, svc) = gated_service();
    svc.player_joined(2, "Bob", global()).expect("join");
    *store.delay.lock().expect("lock") = Duration::from_millis(200);
    let joiner = {
        let svc = Arc::clone(&svc);
        thread::spawn(move || svc.player_joined(1, "Alice", global()).expect("join"))
    };
    store.wait_entered(2);
    let start = Instant::now();
    let _ = svc.check(2, "some.perm");
    let waited = start.elapsed();
    joiner.join().expect("joiner");
    println!("check waited {waited:?} while the join write took 200ms");
    assert!(waited < Duration::from_millis(100));
}
