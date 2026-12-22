//! Tests of the user index: the periodic sweep and membership queries must not read user
//! files that are not due, and the index must follow every change the service makes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use super::*;
use crate::storage::json::JsonStorage;
use crate::storage::json::testutil::TempDir;
use crate::storage::memory::MemoryStorage;

const T0: i64 = 1_000;

/// Counts the reads of user data and forwards everything to a memory store.
struct Counting {
    inner: MemoryStorage,
    loads: AtomicUsize,
    lists: AtomicUsize,
    id_lists: AtomicUsize,
    fail_import: AtomicBool,
}

impl Counting {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryStorage::new(),
            loads: AtomicUsize::new(0),
            lists: AtomicUsize::new(0),
            id_lists: AtomicUsize::new(0),
            fail_import: AtomicBool::new(false),
        })
    }
    fn loads(&self) -> usize {
        self.loads.load(Ordering::SeqCst)
    }
    fn lists(&self) -> usize {
        self.lists.load(Ordering::SeqCst)
    }
    fn reset(&self) {
        self.loads.store(0, Ordering::SeqCst);
        self.lists.store(0, Ordering::SeqCst);
        self.id_lists.store(0, Ordering::SeqCst);
    }
}

impl Storage for Counting {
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
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.inner.load_user(uuid)
    }
    fn save_user(&self, user: &User) -> PermsResult<()> {
        self.inner.save_user(user)
    }
    fn delete_user(&self, uuid: u128) -> PermsResult<()> {
        self.inner.delete_user(uuid)
    }
    fn list_users(&self) -> PermsResult<Vec<UserSummary>> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        self.inner.list_users()
    }
    fn user_ids(&self) -> PermsResult<Vec<u128>> {
        self.id_lists.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .inner
            .list_users()?
            .into_iter()
            .map(|u| u.uuid)
            .collect())
    }
    fn export(&self) -> PermsResult<Bundle> {
        self.inner.export()
    }
    fn import(&self, bundle: &Bundle) -> PermsResult<()> {
        self.inner.import(bundle)?;
        if self.fail_import.load(Ordering::SeqCst) {
            // Applied, then reported as failed: the worst case for a cache.
            return Err(PermsError::Storage("late failure".into()));
        }
        Ok(())
    }
}

struct World {
    svc: PermsService,
    store: Arc<Counting>,
    now: Arc<AtomicI64>,
}

fn settings() -> ServiceSettings {
    ServiceSettings {
        server: "main".to_owned(),
        default_group: "default".to_owned(),
        limit_grants: false,
    }
}

/// `n` offline users with ids 1..=n, none with a temporary node, in group `vip`.
fn world(n: u128) -> World {
    let store = Counting::new();
    store.inner.save_group(&Group::new("default")).expect("g");
    store.inner.save_group(&Group::new("vip")).expect("g");
    for uuid in 1..=n {
        let mut user = User::new(uuid, &format!("user{uuid}"), "default");
        user.nodes.push(Node::permission("perm.permanent", true));
        if uuid % 2 == 0 {
            user.nodes.push(Node::parent("vip"));
        }
        store.inner.save_user(&user).expect("u");
    }
    let now = Arc::new(AtomicI64::new(T0));
    let clock_now = Arc::clone(&now);
    let svc = PermsService::new(
        store.clone(),
        settings(),
        Arc::new(move || clock_now.load(Ordering::SeqCst)),
    )
    .expect("new");
    World { svc, store, now }
}

fn put_temp(store: &Counting, uuid: u128, key: &str, expiry: i64) {
    let mut user = store.inner.load_user(uuid).expect("l").expect("exists");
    user.nodes
        .push(Node::permission(key, true).expiring_at(expiry));
    store.inner.save_user(&user).expect("s");
}

fn stored_keys(store: &Counting, uuid: u128) -> Vec<String> {
    let user = store.inner.load_user(uuid).expect("l").expect("exists");
    user.nodes.into_iter().map(|n| n.key).collect()
}

#[test]
fn a_sweep_with_nothing_due_reads_no_user_after_the_index_exists() {
    let w = world(500);
    put_temp(&w.store, 7, "later", T0 + 1_000_000);
    assert_eq!(w.svc.sweep_expired().expect("first sweep"), 0);
    assert_eq!(w.svc.idx().len(), 500);
    w.store.reset();
    for _ in 0..5 {
        assert_eq!(w.svc.sweep_expired().expect("sweep"), 0);
    }
    assert_eq!(w.store.loads(), 0, "no user is loaded");
    assert_eq!(w.store.lists(), 0, "no listing of summaries");
    assert_eq!(
        w.store.id_lists.load(Ordering::SeqCst),
        0,
        "no directory pass"
    );
}

#[test]
fn the_index_is_built_once_with_one_pass() {
    let w = world(20);
    w.svc.sweep_expired().expect("sweep");
    assert_eq!(w.store.id_lists.load(Ordering::SeqCst), 1);
    assert_eq!(w.store.loads(), 20);
    w.svc.members_of("vip").expect("members");
    w.svc.find_user_by_name("user3").expect("find");
    assert_eq!(w.store.id_lists.load(Ordering::SeqCst), 1);
    assert_eq!(w.store.loads(), 20);
}

#[test]
fn only_due_users_are_loaded_and_swept_and_the_index_follows() {
    let w = world(100);
    put_temp(&w.store, 5, "gone", T0 + 10);
    put_temp(&w.store, 6, "stays", T0 + 5_000);
    put_temp(&w.store, 8, "gone2", T0 + 20);
    w.svc.sweep_expired().expect("build");
    assert_eq!(w.svc.idx().earliest(5), Some(T0 + 10));
    w.store.reset();
    w.now.store(T0 + 100, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 2);
    assert_eq!(w.store.loads(), 2, "only the two due users");
    assert!(!stored_keys(&w.store, 5).contains(&"gone".to_owned()));
    assert!(!stored_keys(&w.store, 8).contains(&"gone2".to_owned()));
    assert!(stored_keys(&w.store, 6).contains(&"stays".to_owned()));
    assert_eq!(w.svc.idx().earliest(5), None);
    assert_eq!(w.svc.idx().earliest(6), Some(T0 + 5_000));
    w.store.reset();
    assert_eq!(w.svc.sweep_expired().expect("again"), 0);
    assert_eq!(w.store.loads(), 0);
    w.now.store(T0 + 6_000, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("later"), 1);
    assert_eq!(w.store.loads(), 1);
}

#[test]
fn a_user_with_two_expiries_is_swept_in_two_steps() {
    let w = world(3);
    put_temp(&w.store, 2, "first", T0 + 10);
    put_temp(&w.store, 2, "second", T0 + 500);
    w.svc.sweep_expired().expect("build");
    assert_eq!(w.svc.idx().earliest(2), Some(T0 + 10));
    w.now.store(T0 + 20, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 1);
    assert_eq!(w.svc.idx().earliest(2), Some(T0 + 500));
    w.now.store(T0 + 600, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 1);
    assert_eq!(w.svc.idx().earliest(2), None);
}

#[test]
fn a_node_set_through_the_service_is_swept_without_a_rescan() {
    let w = world(50);
    w.svc.sweep_expired().expect("build");
    w.svc
        .set_node(
            &HolderRef::User(9),
            Node::permission("temp", true).expiring_at(T0 + 50),
            TempMode::Replace,
        )
        .expect("set");
    assert_eq!(w.svc.idx().earliest(9), Some(T0 + 50));
    w.store.reset();
    w.now.store(T0 + 60, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 1);
    assert_eq!(w.store.loads(), 1);
}

#[test]
fn online_users_are_swept_from_memory_and_indexed() {
    let w = world(3);
    w.svc.sweep_expired().expect("build");
    w.svc
        .player_joined(2, "user2", ContextSet::global())
        .expect("join");
    w.svc
        .set_node(
            &HolderRef::User(2),
            Node::permission("temp", true).expiring_at(T0 + 50),
            TempMode::Replace,
        )
        .expect("set");
    assert_eq!(w.svc.idx().earliest(2), Some(T0 + 50));
    w.store.reset();
    w.now.store(T0 + 60, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 1);
    assert_eq!(w.store.loads(), 0);
    assert_eq!(w.svc.idx().earliest(2), None);
}

#[test]
fn save_delete_and_clear_keep_the_index_correct() {
    let w = world(6);
    w.svc.sweep_expired().expect("build");
    let vip = |w: &World| -> Vec<u128> {
        w.svc
            .members_of("vip")
            .expect("members")
            .iter()
            .map(|m| m.uuid)
            .collect()
    };
    assert_eq!(vip(&w), vec![2, 4, 6]);
    w.svc
        .add_parent(
            &HolderRef::User(1),
            "vip",
            ContextSet::global(),
            None,
            TempMode::Replace,
        )
        .expect("add");
    assert_eq!(vip(&w), vec![1, 2, 4, 6]);
    w.svc
        .clear_nodes(&HolderRef::User(2), None, false)
        .expect("clear");
    assert_eq!(vip(&w), vec![1, 4, 6]);
    w.svc.delete_user(4).expect("delete");
    assert_eq!(vip(&w), vec![1, 6]);
    assert!(w.svc.find_user_by_name("user4").expect("find").is_none());
    assert!(w.svc.idx().entry(4).is_none());
    w.svc.set_primary_group(5, "vip").expect("primary");
    assert_eq!(vip(&w), vec![1, 5, 6]);
    assert_eq!(w.store.id_lists.load(Ordering::SeqCst), 1);
}

#[test]
fn members_of_ignores_expired_and_denied_parents_like_before() {
    let w = world(3);
    let mut user = w.store.inner.load_user(1).expect("l").expect("u");
    user.nodes.push(Node::parent("vip").expiring_at(T0 + 100));
    w.store.inner.save_user(&user).expect("s");
    let mut other = w.store.inner.load_user(3).expect("l").expect("u");
    other.nodes.push(Node::new("group.vip", false));
    w.store.inner.save_user(&other).expect("s");
    let ids = |w: &World| -> Vec<u128> {
        w.svc
            .members_of("vip")
            .expect("members")
            .iter()
            .map(|m| m.uuid)
            .collect()
    };
    assert_eq!(ids(&w), vec![1, 2]);
    w.now.store(T0 + 200, Ordering::SeqCst);
    assert_eq!(ids(&w), vec![2]);
}

#[test]
fn group_delete_and_rename_load_only_referring_users() {
    let w = world(200);
    w.svc.sweep_expired().expect("build");
    w.store.reset();
    w.svc.rename_group("vip", "gold").expect("rename");
    assert_eq!(w.store.loads(), 100, "the 100 members, not the 200 users");
    assert_eq!(w.store.lists(), 0);
    let members = w.svc.members_of("gold").expect("members");
    assert_eq!(members.len(), 100);
    assert!(w.svc.members_of("vip").is_err());
    assert!(stored_keys(&w.store, 2).contains(&"group.gold".to_owned()));
    w.store.reset();
    w.svc.delete_group("gold").expect("delete");
    assert_eq!(w.store.loads(), 100);
    assert!(!stored_keys(&w.store, 2).contains(&"group.gold".to_owned()));
    assert!(w.svc.idx().entry(2).is_some());
}

#[test]
fn rename_moves_a_primary_group_in_the_index() {
    let w = world(4);
    w.svc.sweep_expired().expect("build");
    w.svc.set_primary_group(1, "vip").expect("primary");
    w.svc.rename_group("vip", "gold").expect("rename");
    let gold: Vec<u128> = w
        .svc
        .members_of("gold")
        .expect("members")
        .iter()
        .map(|m| m.uuid)
        .collect();
    assert_eq!(gold, vec![1, 2, 4]);
}

#[test]
fn import_replaces_the_index_without_reading_the_files() {
    let w = world(10);
    w.svc.sweep_expired().expect("build");
    let mut bundle = w.svc.export().expect("export");
    bundle.users.truncate(3);
    let mut temp = User::new(0x99, "late", "default");
    temp.nodes
        .push(Node::permission("t", true).expiring_at(T0 + 10));
    bundle.users.push(temp);
    w.store.reset();
    w.svc.import(&bundle).expect("import");
    assert_eq!(w.svc.idx().len(), 4);
    assert_eq!(w.svc.idx().earliest(0x99), Some(T0 + 10));
    w.now.store(T0 + 50, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 1);
    assert_eq!(w.store.id_lists.load(Ordering::SeqCst), 0, "no rebuild");
    assert_eq!(w.store.loads(), 1);
}

#[test]
fn reload_picks_up_a_file_edited_behind_the_service() {
    let w = world(10);
    w.svc.sweep_expired().expect("build");
    // Another (older) instance writes a temporary node and a membership.
    put_temp(&w.store, 4, "foreign", T0 + 10);
    let mut user = w.store.inner.load_user(5).expect("l").expect("u");
    user.nodes.push(Node::parent("vip"));
    w.store.inner.save_user(&user).expect("s");
    w.now.store(T0 + 50, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("stale"), 0, "documented limit");
    w.svc.reload().expect("reload");
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 1);
    assert!(!stored_keys(&w.store, 4).contains(&"foreign".to_owned()));
    let ids: Vec<u128> = w
        .svc
        .members_of("vip")
        .expect("m")
        .iter()
        .map(|m| m.uuid)
        .collect();
    assert!(ids.contains(&5));
}

#[test]
fn a_failed_user_load_is_reported_and_skipped_in_the_build() {
    struct Broken(Counting);
    // A store whose load of user 3 fails.
    impl Storage for Broken {
        fn load_groups(&self) -> PermsResult<Vec<Group>> {
            self.0.load_groups()
        }
        fn save_group(&self, g: &Group) -> PermsResult<()> {
            self.0.save_group(g)
        }
        fn delete_group(&self, n: &str) -> PermsResult<()> {
            self.0.delete_group(n)
        }
        fn load_tracks(&self) -> PermsResult<Vec<Track>> {
            self.0.load_tracks()
        }
        fn save_track(&self, t: &Track) -> PermsResult<()> {
            self.0.save_track(t)
        }
        fn delete_track(&self, n: &str) -> PermsResult<()> {
            self.0.delete_track(n)
        }
        fn load_user(&self, uuid: u128) -> PermsResult<Option<User>> {
            if uuid == 3 {
                return Err(PermsError::Storage("disk error".into()));
            }
            self.0.load_user(uuid)
        }
        fn save_user(&self, u: &User) -> PermsResult<()> {
            self.0.save_user(u)
        }
        fn delete_user(&self, uuid: u128) -> PermsResult<()> {
            self.0.delete_user(uuid)
        }
        fn list_users(&self) -> PermsResult<Vec<UserSummary>> {
            self.0.list_users()
        }
        fn export(&self) -> PermsResult<Bundle> {
            self.0.export()
        }
        fn import(&self, b: &Bundle) -> PermsResult<()> {
            self.0.import(b)
        }
    }
    let inner = world(5).store;
    put_temp(&inner, 4, "gone", T0 + 10);
    let store = Arc::new(Broken(Counting {
        inner: MemoryStorage::new(),
        loads: AtomicUsize::new(0),
        lists: AtomicUsize::new(0),
        id_lists: AtomicUsize::new(0),
        fail_import: AtomicBool::new(false),
    }));
    let bundle = inner.inner.export().expect("export");
    store.0.inner.import(&bundle).expect("import");
    let svc = PermsService::new(store, settings(), Arc::new(|| T0 + 100)).expect("new");
    assert_eq!(svc.sweep_expired().expect("sweep"), 1);
    let warnings = svc.take_index_warnings();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("disk error"), "{warnings:?}");
    assert!(svc.take_index_warnings().is_empty());
    // The index misses user 3, so it must not answer questions about all users: a group
    // delete has to see the unreadable file (and fail) instead of leaving a dangling parent.
    assert!(svc.delete_group("vip").is_err());
    assert!(svc.group("vip").is_some());
    assert!(svc.members_of("vip").is_err());
}

#[test]
fn a_corrupt_user_file_is_set_aside_and_the_sweep_goes_on() {
    let dir = TempDir::new();
    let store = Arc::new(JsonStorage::open(dir.path()).expect("open"));
    let mut a = User::new(0xa1, "alpha", "default");
    a.nodes
        .push(Node::permission("t", true).expiring_at(T0 + 10));
    store.save_user(&a).expect("save");
    store
        .save_user(&User::new(0xb2, "beta", "default"))
        .expect("save");
    let bad = dir
        .path()
        .join("users")
        .join(format!("{:032x}.json", 0xc3u128));
    std::fs::write(&bad, b"{ this is not json").expect("write");
    let svc = PermsService::new(store.clone(), settings(), Arc::new(|| T0 + 100)).expect("new");
    assert_eq!(svc.sweep_expired().expect("sweep"), 1);
    assert!(!bad.exists(), "moved aside");
    let warnings = svc.take_index_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(!store.take_warnings().is_empty());
    assert_eq!(svc.idx().len(), 2);
    assert_eq!(svc.sweep_expired().expect("again"), 0);
}

#[test]
fn json_user_ids_lists_names_without_opening_files() {
    let dir = TempDir::new();
    let store = JsonStorage::open(dir.path()).expect("open");
    for id in [3u128, 1, 2] {
        store.save_user(&User::new(id, "x", "default")).expect("s");
    }
    let users = dir.path().join("users");
    std::fs::write(users.join("notes.json"), b"garbage").expect("w");
    std::fs::write(users.join(format!("{:032x}.json", 9u128)), b"garbage").expect("w");
    assert_eq!(store.user_ids().expect("ids"), vec![1, 2, 3, 9]);
    // Nothing was read, so nothing was set aside.
    assert!(store.take_warnings().is_empty());
}

#[test]
fn a_failed_import_does_not_leave_a_stale_index() {
    let w = world(6);
    w.svc.sweep_expired().expect("build");
    let mut bundle = w.svc.export().expect("export");
    bundle.users.truncate(2);
    w.store.fail_import.store(true, Ordering::SeqCst);
    assert!(w.svc.import(&bundle).is_err());
    w.store.fail_import.store(false, Ordering::SeqCst);
    // The store holds the import; the index must agree with it.
    assert_eq!(w.store.inner.list_users().expect("l").len(), 2);
    assert!(w.svc.find_user_by_name("user5").expect("find").is_none());
    assert!(w.svc.find_user_by_name("user1").expect("find").is_some());
}

#[test]
fn a_renamed_player_is_found_under_the_new_name_only() {
    let w = world(3);
    w.svc.sweep_expired().expect("build");
    w.svc
        .player_joined(2, "NewName", ContextSet::global())
        .expect("join");
    assert!(w.svc.find_user_by_name("user2").expect("f").is_none());
    assert_eq!(
        w.svc
            .find_user_by_name("NEWNAME")
            .expect("f")
            .map(|u| u.uuid),
        Some(2)
    );
}

#[test]
fn extreme_expiries_and_a_clock_going_backwards() {
    let w = world(4);
    put_temp(&w.store, 1, "min", i64::MIN);
    put_temp(&w.store, 2, "max", i64::MAX);
    put_temp(&w.store, 3, "soon", T0 + 10);
    w.svc.sweep_expired().expect("build");
    assert!(!stored_keys(&w.store, 1).contains(&"min".to_owned()));
    assert!(stored_keys(&w.store, 2).contains(&"max".to_owned()));
    w.now.store(T0 + 20, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 1);
    // The clock jumps back: nothing is due, nothing breaks, the permanent data stays.
    w.now.store(0, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 0);
    w.now.store(i64::MAX, Ordering::SeqCst);
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 1);
    assert!(!stored_keys(&w.store, 2).contains(&"max".to_owned()));
}

#[test]
fn json_user_ids_skips_upper_case_directories_and_temp_files() {
    let dir = TempDir::new();
    let store = JsonStorage::open(dir.path()).expect("open");
    store.save_user(&User::new(1, "x", "default")).expect("s");
    let users = dir.path().join("users");
    std::fs::write(users.join(format!("{:032X}.json", 0xabu128)), b"{}").expect("w");
    std::fs::create_dir(users.join(format!("{:032x}.json", 5u128))).expect("dir");
    std::fs::write(users.join(format!("{:032x}.json.tmp", 6u128)), b"{}").expect("w");
    std::fs::write(users.join(format!("{:032x}.json.corrupt-1", 7u128)), b"{}").expect("w");
    assert_eq!(store.user_ids().expect("ids"), vec![1]);
}

#[test]
#[ignore = "timing run for 100k users; run with --ignored --nocapture"]
fn timing_with_100k_users() {
    use std::time::Instant;
    let w = world(100_000);
    for uuid in [10u128, 20, 30] {
        put_temp(&w.store, uuid, "t", T0 + 10);
    }
    let t = Instant::now();
    w.svc.sweep_expired().expect("build");
    println!("build: {:?}", t.elapsed());
    let t = Instant::now();
    for _ in 0..100 {
        w.svc.sweep_expired().expect("sweep");
    }
    println!("100 idle sweeps: {:?}", t.elapsed());
    w.now.store(T0 + 20, Ordering::SeqCst);
    let t = Instant::now();
    assert_eq!(w.svc.sweep_expired().expect("sweep"), 3);
    println!("sweep with 3 due: {:?}", t.elapsed());
    let t = Instant::now();
    let m = w.svc.members_of("vip").expect("m");
    println!("members_of: {} in {:?}", m.len(), t.elapsed());
    let t = Instant::now();
    w.svc.find_user_by_name("user99999").expect("f");
    println!("find by name: {:?}", t.elapsed());
}
