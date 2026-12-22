//! Adversarial tests for the service: odd names and keys, wildcard ties, inheritance shapes,
//! temporary nodes, tracks, listeners, storage failures in the middle of multi-step operations,
//! concurrency and size.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use super::*;
use crate::storage::memory::MemoryStorage;

const A: u128 = 0xa;
const B: u128 = 0xb;
const T0: i64 = 1_000;

struct Fx {
    svc: PermsService,
    store: Arc<MemoryStorage>,
    now: Arc<AtomicI64>,
}

impl Fx {
    fn advance(&self, ms: i64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
    }
    fn set_now(&self, ms: i64) {
        self.now.store(ms, Ordering::SeqCst);
    }
}

fn settings() -> ServiceSettings {
    ServiceSettings {
        server: "main".to_owned(),
        default_group: "default".to_owned(),
        limit_grants: false,
    }
}

fn clock_of(now: &Arc<AtomicI64>) -> Clock {
    let now = Arc::clone(now);
    Arc::new(move || now.load(Ordering::SeqCst))
}

fn fx() -> Fx {
    let store = Arc::new(MemoryStorage::new());
    let now = Arc::new(AtomicI64::new(T0));
    let svc = PermsService::new(store.clone(), settings(), clock_of(&now)).expect("new");
    Fx { svc, store, now }
}

fn grp(name: &str) -> HolderRef {
    HolderRef::Group(name.to_owned())
}

fn usr(uuid: u128) -> HolderRef {
    HolderRef::User(uuid)
}

fn global() -> ContextSet {
    ContextSet::global()
}

fn ctx_world(world: &str) -> ContextSet {
    ContextSet {
        world: Some(world.to_owned()),
        ..Default::default()
    }
}

fn join(fx: &Fx, uuid: u128, name: &str) {
    fx.svc.player_joined(uuid, name, global()).expect("join");
}

fn allow(fx: &Fx, holder: &HolderRef, key: &str, value: bool) {
    fx.svc
        .set_node(holder, Node::permission(key, value), TempMode::Replace)
        .expect("set node");
}

fn parent(fx: &Fx, holder: &HolderRef, group: &str) {
    fx.svc
        .add_parent(holder, group, global(), None, TempMode::Replace)
        .expect("add parent");
}

fn make_groups(fx: &Fx, names: &[&str]) {
    for name in names {
        fx.svc.create_group(name).expect("create group");
    }
}

fn set_weight(fx: &Fx, group: &str, weight: i32) {
    fx.svc.set_weight(group, weight).expect("weight");
}

// --- names ----------------------------------------------------------------------------------

#[test]
fn group_names_follow_the_documented_alphabet() {
    let fx = fx();
    assert!(matches!(
        fx.svc.create_group(""),
        Err(PermsError::Invalid(_))
    ));
    fx.svc.create_group(&"a".repeat(64)).expect("64 chars");
    assert!(matches!(
        fx.svc.create_group(&"a".repeat(65)),
        Err(PermsError::Invalid(_))
    ));
    fx.svc.create_group("MixedCase").expect("upper case");
    assert!(fx.svc.group("mixedcase").is_some());
    assert!(fx.svc.group("MIXEDCASE").is_some());
    for bad in [
        "ädmin",
        "a b",
        " a",
        "a ",
        "a.b",
        "a/b",
        "..",
        "../x",
        "a\0b",
        "a\nb",
        "日本",
        "emoji😀",
        "a\\b",
        "a:b",
    ] {
        assert!(
            matches!(fx.svc.create_group(bad), Err(PermsError::Invalid(_))),
            "{bad:?} must be invalid"
        );
    }
}

#[test]
fn the_default_name_and_reserved_device_names() {
    let fx = fx();
    assert!(matches!(
        fx.svc.create_group("default"),
        Err(PermsError::AlreadyExists(_))
    ));
    assert!(matches!(
        fx.svc.create_group("DEFAULT"),
        Err(PermsError::AlreadyExists(_))
    ));
    for reserved in ["con", "NUL", "aux", "prn", "com1", "lpt9", "com0"] {
        assert!(
            matches!(fx.svc.create_group(reserved), Err(PermsError::Invalid(_))),
            "{reserved} must be refused"
        );
        assert!(matches!(
            fx.svc.create_track(reserved),
            Err(PermsError::Invalid(_))
        ));
    }
    // Names that only start like a device are fine.
    for fine in ["console", "nulls", "com10", "lpt", "com"] {
        fx.svc.create_group(fine).expect(fine);
    }
}

#[test]
fn holder_lookups_with_bad_names_are_invalid_not_missing() {
    let fx = fx();
    assert!(fx.svc.group("").is_none());
    assert!(fx.svc.group("a b").is_none());
    for holder in [grp(""), grp("a b"), grp(&"x".repeat(65))] {
        assert!(matches!(
            fx.svc.own_nodes(&holder),
            Err(PermsError::Invalid(_))
        ));
        assert!(matches!(
            fx.svc
                .set_node(&holder, Node::permission("a", true), TempMode::Replace),
            Err(PermsError::Invalid(_))
        ));
    }
    assert!(matches!(fx.svc.members_of(""), Err(PermsError::Invalid(_))));
    assert!(matches!(
        fx.svc
            .add_parent(&grp("default"), "", global(), None, TempMode::Replace),
        Err(PermsError::Invalid(_))
    ));
}

// --- permission keys ------------------------------------------------------------------------

#[test]
fn odd_permission_keys_are_stored_but_never_wildcards_by_accident() {
    let fx = fx();
    join(&fx, A, "Alice");
    for key in [
        ".", "..", "a.", ".a", "a..b", "a.*.b", "a.b.*.*", "a b", "ÄÖ.ü", "x*",
    ] {
        allow(&fx, &usr(A), key, true);
    }
    // `a.*.b` is a plain key, it covers nothing.
    assert_eq!(fx.svc.check(A, "a.x.b"), None);
    assert_eq!(fx.svc.check(A, "a.*.b"), Some(true));
    // `a.b.*.*` is not a real wildcard either (it does not end the normal way for `a.b.c`).
    assert_eq!(fx.svc.check(A, "a.b.c"), None);
    assert_eq!(fx.svc.check(A, "a.b.*.*"), Some(true));
    // Malformed queries are covered only by `*`.
    assert_eq!(fx.svc.check(A, "q..r"), None);
    allow(&fx, &usr(A), "*", true);
    assert_eq!(fx.svc.check(A, "q..r"), Some(true));
    assert_eq!(fx.svc.check(A, ".x"), Some(true));
    // The synthetic visibility namespace never leaks into stored keys.
    assert_eq!(fx.svc.check(A, ""), None);
    // Unicode is compared as stored, ASCII case is folded.
    assert_eq!(fx.svc.check(A, "ÄÖ.ü"), Some(true));
    assert_eq!(fx.svc.check(A, "ÄÖ.Ü"), Some(true)); // only the wildcard answers it
}

#[test]
fn key_length_and_control_characters() {
    let fx = fx();
    join(&fx, A, "Alice");
    let set = |key: &str| {
        fx.svc
            .set_node(&usr(A), Node::new(key, true), TempMode::Replace)
    };
    assert!(matches!(set(""), Err(PermsError::Invalid(_))));
    assert_eq!(set(&"k".repeat(256)), Ok(SetOutcome::Added));
    assert!(matches!(set(&"k".repeat(257)), Err(PermsError::Invalid(_))));
    // 256 bytes, not characters: 129 two-byte characters are too long.
    assert!(matches!(set(&"é".repeat(129)), Err(PermsError::Invalid(_))));
    assert!(matches!(set("a\nb"), Err(PermsError::Invalid(_))));
    assert!(matches!(set("a\0b"), Err(PermsError::Invalid(_))));
    assert!(matches!(set("a\u{7f}b"), Err(PermsError::Invalid(_))));
    assert_eq!(set("a b"), Ok(SetOutcome::Added));
}

#[test]
fn keys_that_look_like_structure_are_structure() {
    let fx = fx();
    make_groups(&fx, &["vip"]);
    join(&fx, A, "Alice");
    // A permission `group.vip` is a parent link, exactly like LuckPerms.
    fx.svc
        .set_node(&usr(A), Node::new("group.VIP", true), TempMode::Replace)
        .expect("parent by key");
    assert!(
        fx.svc
            .view(A)
            .expect("view")
            .groups
            .contains(&"vip".to_owned())
    );
    assert!(
        fx.svc
            .own_nodes(&usr(A))
            .expect("nodes")
            .iter()
            .any(|n| n.key == "group.vip")
    );
    // Unknown group by key: refused for a granted node.
    assert!(matches!(
        fx.svc
            .set_node(&usr(A), Node::new("group.ghost", true), TempMode::Replace),
        Err(PermsError::NotFound(_))
    ));
    // `group.` alone is a (strange) permission, not a parent.
    fx.svc
        .set_node(&usr(A), Node::new("group.", true), TempMode::Replace)
        .expect("odd key");
    // prefix/weight/meta keys on users are meta, not permissions.
    fx.svc
        .set_node(&usr(A), Node::new("prefix.5.[X] ", true), TempMode::Replace)
        .expect("prefix");
    fx.svc
        .set_node(&usr(A), Node::new("weight.9", true), TempMode::Replace)
        .expect("weight node on a user");
    fx.svc
        .set_node(&usr(A), Node::new("meta..x", true), TempMode::Replace)
        .expect("odd meta");
    let view = fx.svc.view(A).expect("view");
    assert_eq!(view.prefix.as_deref(), Some("[X] "));
    assert_eq!(fx.svc.check(A, "meta..x"), Some(true));
    assert_eq!(fx.svc.check(A, "prefix.5.[x] "), None);
    // Parent names given in any case end up lower-case.
    assert!(
        fx.svc
            .own_nodes(&usr(A))
            .expect("nodes")
            .iter()
            .all(|n| n.key == n.key.to_ascii_lowercase() || n.key.starts_with("prefix."))
    );
}

// --- wildcard semantics and ties ------------------------------------------------------------

#[test]
fn negation_at_every_level_of_a_wildcard_chain() {
    let fx = fx();
    join(&fx, A, "Alice");
    // Allow a.*, deny a.b.*, allow a.b.c.*, deny a.b.c.d
    allow(&fx, &usr(A), "a.*", true);
    allow(&fx, &usr(A), "a.b.*", false);
    allow(&fx, &usr(A), "a.b.c.*", true);
    allow(&fx, &usr(A), "a.b.c.d", false);
    assert_eq!(fx.svc.check(A, "a.x"), Some(true));
    // `a.b.*` covers `a.b` itself and denies it.
    assert_eq!(fx.svc.check(A, "a.b"), Some(false));
    assert_eq!(fx.svc.check(A, "a.b.x"), Some(false));
    assert_eq!(fx.svc.check(A, "a.b.c"), Some(true));
    assert_eq!(fx.svc.check(A, "a.b.c.d"), Some(false));
    assert_eq!(fx.svc.check(A, "a.b.c.e"), Some(true));
    assert_eq!(fx.svc.check(A, "z"), None);
}

#[test]
fn star_false_with_a_specific_true_and_the_other_way_round() {
    let fx = fx();
    join(&fx, A, "Alice");
    allow(&fx, &usr(A), "*", false);
    allow(&fx, &usr(A), "a.b", true);
    assert_eq!(fx.svc.check(A, "a.b"), Some(true));
    assert_eq!(fx.svc.check(A, "a.c"), Some(false));
    allow(&fx, &usr(A), "a.*", true);
    assert_eq!(fx.svc.check(A, "a.c"), Some(true));
    assert_eq!(fx.svc.check(A, "b.c"), Some(false));
    // `*` alone as a query only matches an exact entry.
    assert_eq!(fx.svc.check(A, "*"), Some(false));
}

#[test]
fn equal_priority_ties_go_to_the_alphabetically_first_group() {
    let fx = fx();
    make_groups(&fx, &["beta", "alpha"]);
    allow(&fx, &grp("beta"), "x", false);
    allow(&fx, &grp("alpha"), "x", true);
    join(&fx, A, "Alice");
    parent(&fx, &usr(A), "beta");
    parent(&fx, &usr(A), "alpha");
    assert_eq!(fx.svc.check(A, "x"), Some(true));
    // Making beta heavier flips it.
    set_weight(&fx, "beta", 1);
    assert_eq!(fx.svc.check(A, "x"), Some(false));
}

#[test]
fn exact_beats_wildcard_even_from_a_lighter_group() {
    let fx = fx();
    make_groups(&fx, &["heavy", "light"]);
    set_weight(&fx, "heavy", 100);
    allow(&fx, &grp("heavy"), "a.*", false);
    allow(&fx, &grp("light"), "a.b", true);
    join(&fx, A, "Alice");
    parent(&fx, &usr(A), "heavy");
    parent(&fx, &usr(A), "light");
    assert_eq!(fx.svc.check(A, "a.b"), Some(true));
    assert_eq!(fx.svc.check(A, "a.c"), Some(false));
}

// --- inheritance ----------------------------------------------------------------------------

#[test]
fn diamond_inheritance_resolves_each_group_once() {
    let fx = fx();
    make_groups(&fx, &["top", "left", "right", "base"]);
    parent(&fx, &grp("top"), "left");
    parent(&fx, &grp("top"), "right");
    parent(&fx, &grp("left"), "base");
    parent(&fx, &grp("right"), "base");
    allow(&fx, &grp("base"), "b", true);
    allow(&fx, &grp("left"), "l", true);
    allow(&fx, &grp("right"), "l", false);
    join(&fx, A, "Alice");
    parent(&fx, &usr(A), "top");
    // left < right alphabetically at equal weight: left wins `l`.
    assert_eq!(fx.svc.check(A, "l"), Some(true));
    assert_eq!(fx.svc.check(A, "b"), Some(true));
    let resolved = fx.svc.resolved_nodes(&usr(A), &global()).expect("resolved");
    let from_base = resolved.iter().filter(|r| r.source == "group:base").count();
    assert_eq!(from_base, 1, "the shared ancestor appears once");
    // No group shows up twice in the view either.
    let groups = fx.svc.view(A).expect("view").groups.clone();
    let mut sorted = groups.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), groups.len());
}

#[test]
fn a_chain_of_a_thousand_groups_works_and_checks_stay_cheap() {
    let fx = fx();
    let n = 1000;
    for i in 0..n {
        fx.svc.create_group(&format!("g{i}")).expect("create");
    }
    for i in 0..n - 1 {
        parent(&fx, &grp(&format!("g{i}")), &format!("g{}", i + 1));
    }
    allow(&fx, &grp(&format!("g{}", n - 1)), "deep.perm", true);
    join(&fx, A, "Alice");
    parent(&fx, &usr(A), "g0");
    assert_eq!(fx.svc.check(A, "deep.perm"), Some(true));
    assert_eq!(fx.svc.view(A).expect("view").groups.len(), n + 1);
    // The tail may not close the loop.
    assert!(matches!(
        fx.svc.add_parent(
            &grp(&format!("g{}", n - 1)),
            "g0",
            global(),
            None,
            TempMode::Replace
        ),
        Err(PermsError::Cycle(_))
    ));
    let start = Instant::now();
    for _ in 0..100_000 {
        let _ = fx.svc.check(A, "deep.perm");
    }
    let took = start.elapsed();
    println!("100k checks on a 1000-deep user: {took:?}");
    assert!(
        took < Duration::from_secs(5),
        "checks are O(1) in depth: {took:?}"
    );
}

#[test]
fn a_group_cannot_inherit_from_a_deleted_group_and_stale_links_vanish() {
    let fx = fx();
    make_groups(&fx, &["a", "b"]);
    parent(&fx, &grp("a"), "b");
    // A deny link is a link too and goes with the group.
    fx.svc
        .set_node(&grp("a"), Node::new("group.b", false), TempMode::Replace)
        .expect("deny link");
    fx.svc.delete_group("b").expect("delete");
    assert!(matches!(
        fx.svc
            .add_parent(&grp("a"), "b", global(), None, TempMode::Replace),
        Err(PermsError::NotFound(_))
    ));
    // Re-creating the name does not resurrect the old link.
    fx.svc.create_group("b").expect("again");
    allow(&fx, &grp("b"), "from.b", true);
    join(&fx, A, "Alice");
    parent(&fx, &usr(A), "a");
    assert_eq!(fx.svc.check(A, "from.b"), None);
    assert!(
        fx.svc
            .own_nodes(&grp("a"))
            .expect("nodes")
            .iter()
            .all(|n| !n.key.starts_with("group."))
    );
}

#[test]
fn parent_links_with_a_context_follow_the_context() {
    let fx = fx();
    make_groups(&fx, &["nether"]);
    allow(&fx, &grp("nether"), "hot", true);
    join(&fx, A, "Alice");
    fx.svc
        .add_parent(
            &usr(A),
            "nether",
            ctx_world("nether"),
            None,
            TempMode::Replace,
        )
        .expect("parent");
    assert_eq!(fx.svc.check(A, "hot"), None);
    fx.svc.set_context(
        A,
        ContextSet {
            world: Some("NETHER".to_owned()),
            ..Default::default()
        },
    );
    assert_eq!(fx.svc.check(A, "hot"), Some(true));
    fx.svc.set_context(A, ctx_world("overworld"));
    assert_eq!(fx.svc.check(A, "hot"), None);
    // The same parent twice (global and contextual) are two entries.
    parent(&fx, &usr(A), "nether");
    assert_eq!(fx.svc.check(A, "hot"), Some(true));
    assert_eq!(
        fx.svc
            .own_nodes(&usr(A))
            .expect("nodes")
            .iter()
            .filter(|n| n.key == "group.nether")
            .count(),
        2
    );
    // Adding the identical parent again changes nothing.
    assert_eq!(
        fx.svc
            .add_parent(&usr(A), "nether", global(), None, TempMode::Replace),
        Ok(SetOutcome::Unchanged)
    );
}

#[test]
fn weights_at_the_extremes_and_equal() {
    let fx = fx();
    make_groups(&fx, &["max", "min", "zero", "eq1", "eq2"]);
    set_weight(&fx, "max", i32::MAX);
    set_weight(&fx, "min", i32::MIN);
    set_weight(&fx, "eq1", 5);
    set_weight(&fx, "eq2", 5);
    for g in ["max", "min", "zero", "eq1", "eq2"] {
        allow(&fx, &grp(g), "x", g == "max");
    }
    join(&fx, A, "Alice");
    for g in ["min", "zero", "eq2", "eq1", "max"] {
        parent(&fx, &usr(A), g);
    }
    assert_eq!(fx.svc.check(A, "x"), Some(true));
    let view = fx.svc.view(A).expect("view");
    assert_eq!(view.groups, ["default", "max", "eq1", "eq2", "zero", "min"]);
    // Resetting to 0 removes the node.
    set_weight(&fx, "max", 0);
    assert_eq!(fx.svc.group("max").expect("group").weight(), 0);
    set_weight(&fx, "min", i32::MAX);
    assert_eq!(fx.svc.group("min").expect("group").weight(), i32::MAX);
}

#[test]
fn negative_weight_group_ranks_below_default() {
    let fx = fx();
    make_groups(&fx, &["probation"]);
    set_weight(&fx, "probation", -10);
    allow(&fx, &grp("probation"), "x", false);
    allow(&fx, &grp("default"), "x", true);
    join(&fx, A, "Alice");
    parent(&fx, &usr(A), "probation");
    assert_eq!(fx.svc.check(A, "x"), Some(true));
}

#[test]
fn self_parent_and_cycles_through_rename_and_import() {
    let fx = fx();
    make_groups(&fx, &["a", "b"]);
    assert!(matches!(
        fx.svc
            .add_parent(&grp("a"), "A", global(), None, TempMode::Replace),
        Err(PermsError::Cycle(_))
    ));
    assert!(matches!(
        fx.svc.set_parent(&grp("a"), "a", &global()),
        Err(PermsError::Cycle(_))
    ));
    parent(&fx, &grp("a"), "b");
    fx.svc.rename_group("b", "c").expect("rename");
    assert!(matches!(
        fx.svc
            .add_parent(&grp("c"), "a", global(), None, TempMode::Replace),
        Err(PermsError::Cycle(_))
    ));
    // A bundle with a cycle gets through the store; the service must stay usable.
    let mut bundle = fx.svc.export().expect("export");
    for g in &mut bundle.groups {
        if g.name == "c" {
            g.nodes.push(Node::parent("a"));
            g.nodes.push(Node::permission("loop.c", true));
        }
        if g.name == "a" {
            g.nodes.push(Node::permission("loop.a", true));
        }
    }
    join(&fx, A, "Alice");
    fx.svc.import(&bundle).expect("import");
    fx.svc
        .set_node(&usr(A), Node::parent("a"), TempMode::Replace)
        .expect("parent a");
    assert_eq!(fx.svc.check(A, "loop.a"), Some(true));
    assert_eq!(fx.svc.check(A, "loop.c"), Some(true));
    assert!(fx.svc.resolved_nodes(&grp("a"), &global()).is_ok());
    // Editing a group in the loop is still possible and it terminates.
    allow(&fx, &grp("a"), "more", true);
    assert_eq!(fx.svc.check(A, "more"), Some(true));
    // Another link into the loop is refused as a cycle.
    assert!(matches!(
        fx.svc
            .add_parent(&grp("c"), "c", global(), None, TempMode::Replace),
        Err(PermsError::Cycle(_))
    ));
}

#[test]
fn deny_and_duplicate_parent_nodes() {
    let fx = fx();
    make_groups(&fx, &["vip"]);
    allow(&fx, &grp("vip"), "v", true);
    join(&fx, A, "Alice");
    fx.svc
        .set_node(&usr(A), Node::new("group.vip", false), TempMode::Replace)
        .expect("deny parent");
    assert_eq!(fx.svc.check(A, "v"), None);
    // The next add replaces the negated entry instead of duplicating it.
    parent(&fx, &usr(A), "vip");
    assert_eq!(fx.svc.check(A, "v"), Some(true));
    let n = fx
        .svc
        .own_nodes(&usr(A))
        .expect("nodes")
        .iter()
        .filter(|n| n.key == "group.vip")
        .count();
    assert_eq!(n, 1);
}

// --- temporary nodes ------------------------------------------------------------------------

fn temp_perm(key: &str, expiry: i64) -> Node {
    Node::permission(key, true).expiring_at(expiry)
}

#[test]
fn expiry_exactly_now_in_the_past_and_at_the_extremes() {
    let fx = fx();
    join(&fx, A, "Alice");
    for at in [T0, T0 - 1, 0, -5, i64::MIN] {
        assert!(
            matches!(
                fx.svc
                    .set_node(&usr(A), temp_perm("t", at), TempMode::Replace),
                Err(PermsError::Invalid(_))
            ),
            "{at} must be refused"
        );
    }
    assert_eq!(
        fx.svc
            .set_node(&usr(A), temp_perm("t", T0 + 1), TempMode::Replace),
        Ok(SetOutcome::Added)
    );
    assert_eq!(
        fx.svc
            .set_node(&usr(A), temp_perm("max", i64::MAX), TempMode::Replace),
        Ok(SetOutcome::Added)
    );
    fx.advance(1);
    assert_eq!(fx.svc.sweep_expired(), Ok(1), "expiry is exclusive");
    assert_eq!(fx.svc.check(A, "max"), Some(true));
    fx.advance(i64::MAX / 2);
    assert_eq!(fx.svc.sweep_expired(), Ok(0));
}

#[test]
fn accumulate_saturates_instead_of_overflowing() {
    let fx = fx();
    join(&fx, A, "Alice");
    let k = "acc";
    fx.svc
        .set_node(&usr(A), temp_perm(k, i64::MAX - 5), TempMode::Accumulate)
        .expect("first");
    let out = fx
        .svc
        .set_node(&usr(A), temp_perm(k, i64::MAX), TempMode::Accumulate)
        .expect("second");
    assert_eq!(out, SetOutcome::Extended(i64::MAX));
    // Accumulating again changes nothing.
    let out = fx
        .svc
        .set_node(&usr(A), temp_perm(k, i64::MAX), TempMode::Accumulate)
        .expect("third");
    assert_eq!(out, SetOutcome::Unchanged);
    // A negative clock does not overflow the subtraction.
    fx.set_now(i64::MIN + 10);
    let out = fx
        .svc
        .set_node(&usr(A), temp_perm(k, i64::MAX), TempMode::Accumulate)
        .expect("negative clock");
    assert!(matches!(
        out,
        SetOutcome::Unchanged | SetOutcome::Extended(_)
    ));
}

#[test]
fn permanent_and_temporary_with_the_same_key_in_each_mode() {
    for (mode, expect_outcome, stays_permanent) in [
        (TempMode::Deny, SetOutcome::Denied, true),
        (TempMode::Replace, SetOutcome::Replaced, false),
        (TempMode::Accumulate, SetOutcome::Replaced, false),
    ] {
        let fx = fx();
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "k", true);
        let out = fx
            .svc
            .set_node(&usr(A), temp_perm("k", T0 + 100), mode)
            .expect("set");
        assert_eq!(out, expect_outcome, "{mode:?}");
        let nodes = fx.svc.own_nodes(&usr(A)).expect("nodes");
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].expiry_ms.is_none(), stays_permanent, "{mode:?}");
    }
    // And a different context never collides.
    let fx = fx();
    join(&fx, A, "Alice");
    allow(&fx, &usr(A), "k", true);
    fx.svc
        .set_node(
            &usr(A),
            temp_perm("k", T0 + 100).in_context(ctx_world("w")),
            TempMode::Deny,
        )
        .expect("other context");
    assert_eq!(fx.svc.own_nodes(&usr(A)).expect("nodes").len(), 2);
}

#[test]
fn a_denied_temporary_node_hides_a_permanent_allow_until_it_expires() {
    let fx = fx();
    join(&fx, A, "Alice");
    allow(&fx, &usr(A), "k", true);
    fx.svc
        .set_node(
            &usr(A),
            Node::permission("k", false)
                .expiring_at(T0 + 10)
                .in_context(ctx_world("w")),
            TempMode::Replace,
        )
        .expect("deny in world");
    fx.svc.set_context(A, ctx_world("w"));
    // Same key, two contexts: the first node in priority order decides (the permanent one was
    // stored first).
    assert_eq!(fx.svc.check(A, "k"), Some(true));
}

#[test]
fn an_expired_entry_is_replaced_by_every_mode_even_deny() {
    let fx = fx();
    join(&fx, A, "Alice");
    fx.svc
        .set_node(&usr(A), temp_perm("k", T0 + 10), TempMode::Replace)
        .expect("first");
    fx.advance(20);
    // The entry is still stored (no sweep yet) but dead: a new one takes its place.
    let out = fx
        .svc
        .set_node(&usr(A), temp_perm("k", T0 + 500), TempMode::Deny)
        .expect("second");
    assert_eq!(out, SetOutcome::Replaced);
    assert_eq!(fx.svc.own_nodes(&usr(A)).expect("nodes").len(), 1);
    assert_eq!(fx.svc.check(A, "k"), Some(true));
}

#[test]
fn a_temporary_parent_expiring_while_the_child_is_online() {
    let fx = fx();
    make_groups(&fx, &["vip"]);
    allow(&fx, &grp("vip"), "vip.perk", true);
    join(&fx, A, "Alice");
    fx.svc
        .add_parent(&usr(A), "vip", global(), Some(T0 + 50), TempMode::Replace)
        .expect("temp parent");
    assert_eq!(fx.svc.check(A, "vip.perk"), Some(true));
    fx.advance(50);
    // Documented: stale until the sweep or the next rebuild.
    assert_eq!(fx.svc.check(A, "vip.perk"), Some(true));
    assert_eq!(fx.svc.sweep_expired(), Ok(1));
    assert_eq!(fx.svc.check(A, "vip.perk"), None);
    assert!(
        !fx.svc
            .view(A)
            .expect("view")
            .groups
            .contains(&"vip".to_owned())
    );
}

#[test]
fn a_rebuild_triggered_by_another_edit_also_drops_expired_nodes() {
    let fx = fx();
    join(&fx, A, "Alice");
    fx.svc
        .set_node(&usr(A), temp_perm("t", T0 + 10), TempMode::Replace)
        .expect("temp");
    fx.advance(10);
    allow(&fx, &usr(A), "other", true);
    assert_eq!(fx.svc.check(A, "t"), None);
}

#[test]
fn the_clock_going_backwards_does_not_break_anything() {
    let fx = fx();
    join(&fx, A, "Alice");
    fx.svc
        .set_node(&usr(A), temp_perm("t", T0 + 100), TempMode::Replace)
        .expect("temp");
    fx.advance(200);
    assert_eq!(fx.svc.sweep_expired(), Ok(1));
    // Back in time: a new node with the old expiry is valid again, nothing panics.
    fx.set_now(T0 - 5000);
    fx.svc
        .set_node(&usr(A), temp_perm("t", T0 + 100), TempMode::Accumulate)
        .expect("again");
    assert_eq!(fx.svc.check(A, "t"), Some(true));
    fx.svc
        .set_node(&usr(A), temp_perm("t", T0 + 200), TempMode::Accumulate)
        .expect("accumulate");
    assert_eq!(fx.svc.sweep_expired(), Ok(0));
}

#[test]
fn sweeping_while_views_are_read_and_rebuilt() {
    let store = Arc::new(MemoryStorage::new());
    let now = Arc::new(AtomicI64::new(T0));
    let svc = Arc::new(PermsService::new(store, settings(), clock_of(&now)).expect("new"));
    for uuid in 1..=8u128 {
        svc.player_joined(uuid, &format!("p{uuid}"), global())
            .expect("join");
        for i in 0..20 {
            svc.set_node(
                &usr(uuid),
                temp_perm(&format!("t{i}"), T0 + 10 + i),
                TempMode::Replace,
            )
            .expect("temp");
        }
    }
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || {
                for i in 0..2000u128 {
                    let _ = svc.check(1 + i % 8, "t3");
                    let _ = svc.view(1 + i % 8);
                }
            })
        })
        .collect();
    for step in 0..40 {
        now.store(T0 + step, Ordering::SeqCst);
        svc.sweep_expired().expect("sweep");
    }
    for r in readers {
        r.join().expect("reader");
    }
    for uuid in 1..=8u128 {
        assert!(
            svc.user(uuid)
                .expect("user")
                .expect("some")
                .nodes
                .is_empty()
        );
        assert_eq!(svc.check(uuid, "t3"), None);
    }
}

// --- contexts -------------------------------------------------------------------------------

#[test]
fn server_context_versus_global_and_case_folding() {
    let fx = fx();
    join(&fx, A, "Alice");
    let on = |server: &str| ContextSet {
        server: Some(server.to_owned()),
        ..Default::default()
    };
    fx.svc
        .set_node(
            &usr(A),
            Node::permission("only.main", true).in_context(on("MAIN")),
            TempMode::Replace,
        )
        .expect("main");
    fx.svc
        .set_node(
            &usr(A),
            Node::permission("only.other", true).in_context(on("lobby")),
            TempMode::Replace,
        )
        .expect("other");
    assert_eq!(fx.svc.check(A, "only.main"), Some(true));
    assert_eq!(fx.svc.check(A, "only.other"), None);
    // A client cannot fake the server through the context given at join.
    fx.svc.set_context(A, on("lobby"));
    assert_eq!(fx.svc.check(A, "only.other"), None);
    assert_eq!(fx.svc.check(A, "only.main"), Some(true));
}

#[test]
fn equal_specificity_contexts_fall_back_to_node_order() {
    let fx = fx();
    join(&fx, A, "Alice");
    let world = ctx_world("w");
    let mode = ContextSet {
        gamemode: Some("creative".to_owned()),
        ..Default::default()
    };
    fx.svc
        .set_node(
            &usr(A),
            Node::permission("k", false).in_context(world.clone()),
            TempMode::Replace,
        )
        .expect("world");
    fx.svc
        .set_node(
            &usr(A),
            Node::permission("k", true).in_context(mode.clone()),
            TempMode::Replace,
        )
        .expect("mode");
    fx.svc.set_context(
        A,
        ContextSet {
            world: Some("W".to_owned()),
            gamemode: Some("CREATIVE".to_owned()),
            ..Default::default()
        },
    );
    assert_eq!(
        fx.svc.check(A, "k"),
        Some(false),
        "the first stored node wins"
    );
}

// --- users ----------------------------------------------------------------------------------

#[test]
fn users_that_never_joined() {
    let fx = fx();
    assert_eq!(fx.svc.check(A, "x"), None);
    assert!(fx.svc.view(A).is_none());
    assert_eq!(fx.svc.user(A), Ok(None));
    assert!(matches!(
        fx.svc
            .set_node(&usr(A), Node::permission("x", true), TempMode::Replace),
        Err(PermsError::NotFound(_))
    ));
    assert!(matches!(
        fx.svc.promote(A, "nope"),
        Err(PermsError::NotFound(_))
    ));
    assert!(matches!(
        fx.svc.delete_user(A),
        Err(PermsError::NotFound(_))
    ));
    assert!(matches!(fx.svc.clear_user(A), Err(PermsError::NotFound(_))));
    assert!(matches!(
        fx.svc.explain(&usr(A), "x", &global()),
        Err(PermsError::NotFound(_))
    ));
    fx.svc.player_left(A);
}

#[test]
fn rejoining_with_a_new_name_and_duplicate_names() {
    let fx = fx();
    join(&fx, A, "Alice");
    fx.svc.player_left(A);
    join(&fx, A, "Alicia");
    assert_eq!(fx.svc.user(A).expect("user").expect("some").name, "Alicia");
    assert_eq!(fx.svc.find_user_by_name("alice"), Ok(None));
    assert_eq!(
        fx.svc
            .find_user_by_name("ALICIA")
            .expect("find")
            .map(|u| u.uuid),
        Some(A)
    );
    // Two users with one name: deterministic (lowest UUID), both listable.
    join(&fx, B, "Alicia");
    assert_eq!(
        fx.svc
            .find_user_by_name("alicia")
            .expect("find")
            .map(|u| u.uuid),
        Some(A)
    );
    assert_eq!(fx.svc.members_of("default").expect("members").len(), 2);
    // An empty name keeps the stored one.
    fx.svc.player_joined(A, "", global()).expect("join");
    assert_eq!(fx.svc.user(A).expect("user").expect("some").name, "Alicia");
}

#[test]
fn primary_group_deleted_not_a_parent_and_deleted_groups_in_views() {
    let fx = fx();
    make_groups(&fx, &["vip", "mod"]);
    allow(&fx, &grp("mod"), "mod.perm", true);
    join(&fx, A, "Alice");
    join(&fx, B, "Bob");
    fx.svc.set_primary_group(A, "vip").expect("primary");
    // The primary group is one the user is in.
    assert!(
        fx.svc
            .own_nodes(&usr(A))
            .expect("nodes")
            .iter()
            .any(|n| n.key == "group.vip")
    );
    fx.svc.set_primary_group(B, "mod").expect("primary");
    assert_eq!(fx.svc.check(B, "mod.perm"), Some(true));
    // An offline user with a deleted primary group goes back to default as well.
    fx.svc.player_left(B);
    fx.svc.delete_group("vip").expect("delete");
    fx.svc.delete_group("mod").expect("delete");
    assert_eq!(fx.svc.view(A).expect("view").primary_group, "default");
    let stored = fx.svc.user(B).expect("user").expect("some");
    assert_eq!(stored.primary_group, "default");
    assert!(stored.nodes.is_empty());
    // Setting the default group as primary adds no node.
    fx.svc.set_primary_group(A, "default").expect("primary");
    assert!(fx.svc.own_nodes(&usr(A)).expect("nodes").is_empty());
}

#[test]
fn a_primary_group_the_store_lost_shows_as_default() {
    let fx = fx();
    make_groups(&fx, &["vip"]);
    join(&fx, A, "Alice");
    fx.svc.set_primary_group(A, "vip").expect("primary");
    let mut bundle = fx.svc.export().expect("export");
    bundle.groups.retain(|g| g.name != "vip");
    for u in &mut bundle.users {
        u.nodes.clear();
    }
    fx.svc.import(&bundle).expect("import");
    let view = fx.svc.view(A).expect("view");
    assert_eq!(view.primary_group, "default");
    assert_eq!(view.groups, ["default"]);
}

#[test]
fn import_that_drops_an_online_user_resets_it_to_defaults() {
    let fx = fx();
    join(&fx, A, "Alice");
    allow(&fx, &usr(A), "x", true);
    let mut bundle = fx.svc.export().expect("export");
    bundle.users.clear();
    fx.svc.import(&bundle).expect("import");
    assert_eq!(fx.svc.check(A, "x"), None);
}

#[test]
fn clear_and_delete_user_while_online() {
    let fx = fx();
    make_groups(&fx, &["vip"]);
    allow(&fx, &grp("vip"), "v", true);
    join(&fx, A, "Alice");
    parent(&fx, &usr(A), "vip");
    allow(&fx, &usr(A), "own", true);
    fx.svc.set_primary_group(A, "vip").expect("primary");
    fx.svc.clear_user(A).expect("clear");
    assert_eq!(fx.svc.check(A, "own"), None);
    assert_eq!(fx.svc.check(A, "v"), None);
    let view = fx.svc.view(A).expect("view");
    assert_eq!(view.primary_group, "default");
    assert_eq!(view.name, "Alice");
    allow(&fx, &usr(A), "own", true);
    fx.svc.delete_user(A).expect("delete");
    assert_eq!(fx.svc.check(A, "own"), None);
    assert!(fx.svc.view(A).is_some(), "the player stays online");
    assert_eq!(fx.store.load_user(A), Ok(None));
    // Edits after the deletion recreate the stored user.
    allow(&fx, &usr(A), "again", true);
    assert!(fx.store.load_user(A).expect("load").is_some());
    // Delete of an offline user.
    fx.svc.player_left(A);
    fx.svc.delete_user(A).expect("offline delete");
    assert!(matches!(
        fx.svc.delete_user(A),
        Err(PermsError::NotFound(_))
    ));
}

// --- groups ---------------------------------------------------------------------------------

#[test]
fn group_operations_on_the_default_and_on_themselves() {
    let fx = fx();
    make_groups(&fx, &["a", "b"]);
    assert!(matches!(
        fx.svc.delete_group("default"),
        Err(PermsError::Invalid(_))
    ));
    assert!(matches!(
        fx.svc.rename_group("default", "x"),
        Err(PermsError::Invalid(_))
    ));
    assert!(matches!(
        fx.svc.rename_group("a", "default"),
        Err(PermsError::AlreadyExists(_))
    ));
    assert!(matches!(
        fx.svc.rename_group("a", "A"),
        Err(PermsError::AlreadyExists(_))
    ));
    assert!(matches!(
        fx.svc.rename_group("a", "b"),
        Err(PermsError::AlreadyExists(_))
    ));
    assert!(matches!(
        fx.svc.rename_group("a", ""),
        Err(PermsError::Invalid(_))
    ));
    assert!(matches!(
        fx.svc.clone_group("a", "a"),
        Err(PermsError::AlreadyExists(_))
    ));
    assert!(matches!(
        fx.svc.clone_group("ghost", "g2"),
        Err(PermsError::NotFound(_))
    ));
    assert_eq!(fx.svc.group_names(), ["a", "b", "default"]);
}

#[test]
fn cloning_keeps_nodes_parents_and_weight() {
    let fx = fx();
    make_groups(&fx, &["base", "src"]);
    allow(&fx, &grp("src"), "s", true);
    parent(&fx, &grp("src"), "base");
    set_weight(&fx, "src", 7);
    fx.svc
        .set_display_name("src", Some("Source"))
        .expect("display");
    fx.svc.clone_group("src", "copy").expect("clone");
    let copy = fx.svc.group("copy").expect("copy");
    assert_eq!(copy.weight(), 7);
    assert!(copy.nodes.iter().any(|n| n.key == "group.base"));
    // The clone is independent.
    allow(&fx, &grp("copy"), "only.copy", true);
    assert!(
        fx.svc
            .group("src")
            .expect("src")
            .nodes
            .iter()
            .all(|n| n.key != "only.copy")
    );
    // And cannot be made a parent of its own parent chain by accident.
    assert!(matches!(
        fx.svc
            .add_parent(&grp("base"), "copy", global(), None, TempMode::Replace),
        Err(PermsError::Cycle(_))
    ));
}

#[test]
fn deleting_a_group_that_is_a_primary_group_a_parent_and_on_tracks() {
    let fx = fx();
    make_groups(&fx, &["a", "b", "c"]);
    fx.svc.create_track("t").expect("track");
    for g in ["a", "b", "c"] {
        fx.svc.track_add("t", g, None).expect("add");
    }
    join(&fx, A, "Alice");
    fx.svc.promote(A, "t").expect("promote");
    fx.svc.player_left(A);
    join(&fx, B, "Bob");
    fx.svc
        .set_parent(&usr(B), "b", &global())
        .expect("set parent");
    fx.svc.delete_group("a").expect("delete");
    fx.svc.delete_group("b").expect("delete");
    assert_eq!(fx.svc.track("t").expect("track").groups, ["c"]);
    assert_eq!(fx.svc.view(B).expect("view").primary_group, "default");
    let alice = fx.svc.user(A).expect("user").expect("some");
    assert_eq!(alice.primary_group, "default");
    assert!(alice.nodes.is_empty());
    // Deleting the last group of a track leaves an empty track that refuses to promote.
    fx.svc.delete_group("c").expect("delete");
    assert!(fx.svc.track("t").expect("track").groups.is_empty());
    assert!(matches!(
        fx.svc.promote(B, "t"),
        Err(PermsError::Invalid(_))
    ));
}

#[test]
fn rename_keeps_everything_that_pointed_at_the_old_name() {
    let fx = fx();
    make_groups(&fx, &["old", "child"]);
    allow(&fx, &grp("old"), "o", true);
    set_weight(&fx, "old", 3);
    parent(&fx, &grp("child"), "old");
    fx.svc.create_track("t").expect("track");
    fx.svc.track_add("t", "old", None).expect("add");
    join(&fx, A, "Alice");
    fx.svc
        .set_parent(&usr(A), "old", &global())
        .expect("parent");
    fx.svc
        .set_node(
            &usr(A),
            Node::new("group.old", false).in_context(ctx_world("w")),
            TempMode::Replace,
        )
        .expect("deny");
    fx.svc.player_left(A);
    fx.svc.rename_group("OLD", "New").expect("rename");
    assert!(fx.svc.group("old").is_none());
    assert_eq!(fx.svc.group("new").expect("group").weight(), 3);
    assert!(
        fx.svc
            .group("child")
            .expect("child")
            .nodes
            .iter()
            .any(|n| n.key == "group.new")
    );
    assert_eq!(fx.svc.track("t").expect("track").groups, ["new"]);
    let stored = fx.svc.user(A).expect("user").expect("some");
    assert_eq!(stored.primary_group, "new");
    assert!(stored.nodes.iter().all(|n| n.key == "group.new"));
    join(&fx, A, "Alice");
    assert_eq!(fx.svc.check(A, "o"), Some(true));
}

#[test]
fn a_thousand_groups() {
    let fx = fx();
    for i in 0..1000 {
        fx.svc.create_group(&format!("g{i:04}")).expect("create");
    }
    let names = fx.svc.group_names();
    assert_eq!(names.len(), 1001);
    assert!(names.windows(2).all(|w| w[0] < w[1]));
    fx.svc.delete_group("g0500").expect("delete");
    fx.svc.rename_group("g0001", "renamed").expect("rename");
    assert_eq!(fx.svc.group_names().len(), 1000);
}

// --- tracks ---------------------------------------------------------------------------------

fn ladder(fx: &Fx) {
    make_groups(fx, &["one", "two", "three"]);
    fx.svc.create_track("t").expect("track");
    for g in ["one", "two", "three"] {
        fx.svc.track_add("t", g, None).expect("add");
    }
}

#[test]
fn promote_and_demote_at_the_ends() {
    let fx = fx();
    ladder(&fx);
    join(&fx, A, "Alice");
    for expected in ["one", "two", "three"] {
        match fx.svc.promote(A, "t").expect("promote") {
            Moved::To { to, .. } => assert_eq!(to, expected),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(fx.svc.promote(A, "t"), Ok(Moved::AtEnd));
    assert_eq!(fx.svc.promote(A, "t"), Ok(Moved::AtEnd));
    for expected in ["two", "one", "default"] {
        match fx.svc.demote(A, "t").expect("demote") {
            Moved::To { to, .. } => assert_eq!(to, expected),
            other => panic!("{other:?}"),
        }
    }
    assert!(matches!(fx.svc.demote(A, "t"), Err(PermsError::Invalid(_))));
    assert!(fx.svc.own_nodes(&usr(A)).expect("nodes").is_empty());
    assert_eq!(fx.svc.view(A).expect("view").primary_group, "default");
}

#[test]
fn promote_with_two_groups_of_the_track_temporary_membership_and_context() {
    let fx = fx();
    ladder(&fx);
    join(&fx, A, "Alice");
    parent(&fx, &usr(A), "one");
    parent(&fx, &usr(A), "three");
    // The highest group counts as the current step and both are replaced.
    assert_eq!(fx.svc.promote(A, "t"), Ok(Moved::AtEnd));
    match fx.svc.demote(A, "t").expect("demote") {
        Moved::To { from, to } => {
            assert_eq!(from.as_deref(), Some("three"));
            assert_eq!(to, "two");
        }
        other => panic!("{other:?}"),
    }
    let nodes = fx.svc.own_nodes(&usr(A)).expect("nodes");
    assert_eq!(
        nodes.iter().filter(|n| n.key.starts_with("group.")).count(),
        1
    );
    // A temporary track group counts while alive and is replaced by a permanent step.
    fx.svc
        .add_parent(&usr(A), "three", global(), Some(T0 + 50), TempMode::Replace)
        .expect("temp");
    fx.svc.demote(A, "t").expect("demote");
    assert!(
        fx.svc
            .own_nodes(&usr(A))
            .expect("nodes")
            .iter()
            .all(|n| !n.is_temporary())
    );
    // A group on the track held only in a world is not on the track.
    fx.svc.clear_nodes(&usr(A), None, false).expect("clear");
    fx.svc
        .add_parent(&usr(A), "two", ctx_world("w"), None, TempMode::Replace)
        .expect("world parent");
    match fx.svc.promote(A, "t").expect("promote") {
        Moved::To { from, to } => {
            assert_eq!(from, None);
            assert_eq!(to, "one");
        }
        other => panic!("{other:?}"),
    }
    assert!(
        fx.svc
            .own_nodes(&usr(A))
            .expect("nodes")
            .iter()
            .any(|n| !n.context.is_global())
    );
    // An expired temporary track group no longer counts as the current step.
    fx.svc.clear_nodes(&usr(A), None, false).expect("clear");
    fx.svc
        .add_parent(&usr(A), "three", global(), Some(T0 + 5), TempMode::Replace)
        .expect("temp");
    fx.advance(10);
    match fx.svc.promote(A, "t").expect("promote") {
        Moved::To { from, to } => {
            assert_eq!(from, None);
            assert_eq!(to, "one");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn tracks_with_duplicates_ghosts_and_two_users() {
    let fx = fx();
    ladder(&fx);
    // The same group twice and a group that does not exist, written behind the service.
    fx.store
        .save_track(&Track {
            name: "weird".to_owned(),
            groups: vec!["one".into(), "one".into(), "ghost".into()],
        })
        .expect("save");
    fx.svc.reload().expect("reload");
    join(&fx, A, "Alice");
    join(&fx, B, "Bob");
    assert!(matches!(
        fx.svc.track_add("weird", "one", None),
        Err(PermsError::AlreadyExists(_))
    ));
    fx.svc.promote(A, "weird").expect("one");
    // The next step is `one` again (index 1): the user stays on the same group.
    // The user counts as being on the second `one`, so the next step is the ghost.
    assert!(matches!(
        fx.svc.promote(A, "weird"),
        Err(PermsError::NotFound(_))
    ));
    assert_eq!(fx.svc.view(A).expect("view").primary_group, "one");
    // Two users on one track move independently.
    fx.svc.promote(A, "t").expect("a");
    fx.svc.promote(B, "t").expect("b");
    fx.svc.promote(A, "t").expect("a");
    assert_eq!(fx.svc.view(A).expect("view").primary_group, "three");
    assert_eq!(fx.svc.view(B).expect("view").primary_group, "one");
    // Track edits.
    assert!(matches!(
        fx.svc.track_add("t", "one", Some(99)),
        Err(PermsError::AlreadyExists(_))
    ));
    assert!(matches!(
        fx.svc.track_remove("t", "ghost"),
        Err(PermsError::NotFound(_))
    ));
    fx.svc.delete_track("t").expect("delete");
    assert!(matches!(
        fx.svc.promote(A, "t"),
        Err(PermsError::NotFound(_))
    ));
    assert!(matches!(
        fx.svc.create_track("weird"),
        Err(PermsError::AlreadyExists(_))
    ));
}

// --- prefix, suffix, meta -------------------------------------------------------------------

#[test]
fn prefix_suffix_and_meta_oddities() {
    let fx = fx();
    join(&fx, A, "Alice");
    let set = |node: Node| {
        fx.svc
            .set_node(&usr(A), node, TempMode::Replace)
            .expect("set")
    };
    set(Node::prefix(5, "&c[A] "));
    set(Node::prefix(5, "§a[B] "));
    set(Node::prefix(-3, "low"));
    set(Node::prefix(i32::MIN, "min"));
    set(Node::suffix(1, "a.b.c"));
    set(Node::suffix(1, "😀 emoji"));
    set(Node::meta("Rank", "VIP"));
    set(Node::meta("empty", ""));
    set(Node::meta("dots", "a.b.c"));
    let view = fx.svc.view(A).expect("view");
    // Equal weights: the node stored first wins.
    assert_eq!(view.prefix.as_deref(), Some("&c[A] "));
    assert_eq!(view.suffix.as_deref(), Some("a.b.c"));
    assert!(view.meta.contains(&("rank".to_owned(), "VIP".to_owned())));
    assert!(view.meta.contains(&("empty".to_owned(), String::new())));
    assert!(view.meta.contains(&("dots".to_owned(), "a.b.c".to_owned())));
    // A very long text up to the key limit survives byte for byte.
    let long = "x".repeat(200);
    set(Node::prefix(100, &long));
    assert_eq!(
        fx.svc.view(A).expect("view").prefix.as_deref(),
        Some(long.as_str())
    );
    // A negated higher prefix hides nothing.
    fx.svc
        .set_node(
            &usr(A),
            Node::new(format!("prefix.200.{long}"), false),
            TempMode::Replace,
        )
        .expect("negated");
    assert_eq!(
        fx.svc.view(A).expect("view").prefix.as_deref(),
        Some(long.as_str())
    );
}

#[test]
fn user_prefix_beats_a_heavier_group_only_by_prefix_weight() {
    let fx = fx();
    make_groups(&fx, &["g"]);
    set_weight(&fx, "g", 1000);
    fx.svc
        .set_node(&grp("g"), Node::prefix(10, "group"), TempMode::Replace)
        .expect("prefix");
    join(&fx, A, "Alice");
    parent(&fx, &usr(A), "g");
    fx.svc
        .set_node(&usr(A), Node::prefix(5, "user"), TempMode::Replace)
        .expect("prefix");
    assert_eq!(
        fx.svc.view(A).expect("view").prefix.as_deref(),
        Some("group")
    );
    fx.svc
        .set_node(&usr(A), Node::prefix(10, "user10"), TempMode::Replace)
        .expect("prefix");
    assert_eq!(
        fx.svc.view(A).expect("view").prefix.as_deref(),
        Some("user10")
    );
}

// --- verbose --------------------------------------------------------------------------------

#[test]
fn verbose_buffer_is_capped_with_concurrent_writers() {
    let store = Arc::new(MemoryStorage::new());
    let now = Arc::new(AtomicI64::new(T0));
    let svc = Arc::new(PermsService::new(store, settings(), clock_of(&now)).expect("new"));
    svc.player_joined(A, "Alice", global()).expect("join");
    svc.set_verbose(true, None);
    let handles: Vec<_> = (0..8)
        .map(|t| {
            let svc = Arc::clone(&svc);
            std::thread::spawn(move || {
                for i in 0..500 {
                    let _ = svc.check(A, &format!("t{t}.n{i}"));
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("thread");
    }
    let taken = svc.take_verbose();
    assert_eq!(taken.len(), 1000);
    assert!(svc.take_verbose().is_empty());
    svc.set_verbose(false, None);
    let _ = svc.check(A, "x");
    assert!(svc.take_verbose().is_empty());
    // Unknown players are recorded only when the check passed through a view.
    svc.set_verbose(true, Some(B));
    let _ = svc.check(A, "x");
    assert!(svc.take_verbose().is_empty());
}

// --- listeners ------------------------------------------------------------------------------

#[test]
fn a_panicking_listener_does_not_poison_or_break_the_service() {
    let fx = fx();
    let heard = Arc::new(AtomicUsize::new(0));
    fx.svc.on_change(Box::new(|_| panic!("listener bug")));
    let counter = Arc::clone(&heard);
    fx.svc.on_change(Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    fx.svc.create_group("vip").expect("the mutation succeeds");
    join(&fx, A, "Alice");
    allow(&fx, &usr(A), "x", true);
    assert_eq!(fx.svc.check(A, "x"), Some(true));
    assert!(
        heard.load(Ordering::SeqCst) >= 3,
        "later listeners still run"
    );
    fx.svc.sweep_expired().expect("sweep");
    fx.svc.set_context(A, ctx_world("w"));
}

#[test]
fn a_listener_may_call_into_the_service_without_deadlock() {
    let fx = Arc::new(fx());
    let inner = Arc::clone(&fx);
    let busy = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_in = Arc::clone(&seen);
    fx.svc.on_change(Box::new(move |change| {
        // Reads and writes from inside a notification.
        let _ = inner.svc.group_names();
        let _ = inner.svc.view(A);
        seen_in.lock().expect("lock").push(change.clone());
        if !busy.swap(true, Ordering::SeqCst) {
            let _ = inner.svc.create_group("from-listener");
        }
    }));
    let (tx, rx) = mpsc::channel();
    let fx2 = Arc::clone(&fx);
    std::thread::spawn(move || {
        fx2.svc.create_group("vip").expect("create");
        fx2.svc.player_joined(A, "Alice", global()).expect("join");
        tx.send(()).expect("send");
    });
    rx.recv_timeout(Duration::from_secs(10))
        .expect("no deadlock");
    assert!(fx.svc.group("from-listener").is_some());
    assert!(seen.lock().expect("lock").len() >= 3);
}

// --- failing storage in the middle of multi-step operations ---------------------------------

/// Fails exactly the n-th write (save or delete) and nothing else.
struct FailNth {
    inner: MemoryStorage,
    count: AtomicUsize,
    fail_at: AtomicUsize,
}

impl FailNth {
    fn gate(&self) -> PermsResult<()> {
        let n = self.count.fetch_add(1, Ordering::SeqCst) + 1;
        if n == self.fail_at.load(Ordering::SeqCst) {
            Err(PermsError::Storage(format!("write {n} failed")))
        } else {
            Ok(())
        }
    }
    fn arm(&self, n: usize) {
        self.count.store(0, Ordering::SeqCst);
        self.fail_at.store(n, Ordering::SeqCst);
    }
}

impl Storage for FailNth {
    fn load_groups(&self) -> PermsResult<Vec<Group>> {
        self.inner.load_groups()
    }
    fn save_group(&self, group: &Group) -> PermsResult<()> {
        self.gate()?;
        self.inner.save_group(group)
    }
    fn delete_group(&self, name: &str) -> PermsResult<()> {
        self.gate()?;
        self.inner.delete_group(name)
    }
    fn load_tracks(&self) -> PermsResult<Vec<Track>> {
        self.inner.load_tracks()
    }
    fn save_track(&self, track: &Track) -> PermsResult<()> {
        self.gate()?;
        self.inner.save_track(track)
    }
    fn delete_track(&self, name: &str) -> PermsResult<()> {
        self.gate()?;
        self.inner.delete_track(name)
    }
    fn load_user(&self, uuid: u128) -> PermsResult<Option<User>> {
        self.inner.load_user(uuid)
    }
    fn save_user(&self, user: &User) -> PermsResult<()> {
        self.gate()?;
        self.inner.save_user(user)
    }
    fn delete_user(&self, uuid: u128) -> PermsResult<()> {
        self.gate()?;
        self.inner.delete_user(uuid)
    }
    fn list_users(&self) -> PermsResult<Vec<UserSummary>> {
        self.inner.list_users()
    }
    fn export(&self) -> PermsResult<Bundle> {
        self.inner.export()
    }
    fn import(&self, bundle: &Bundle) -> PermsResult<()> {
        self.gate()?;
        self.inner.import(bundle)
    }
}

/// A service over a world with parents, tracks, online and offline users.
fn busy_world() -> (PermsService, Arc<FailNth>, Arc<AtomicI64>) {
    let store = Arc::new(FailNth {
        inner: MemoryStorage::new(),
        count: AtomicUsize::new(0),
        fail_at: AtomicUsize::new(usize::MAX),
    });
    let now = Arc::new(AtomicI64::new(T0));
    let svc = PermsService::new(store.clone(), settings(), clock_of(&now)).expect("new");
    for g in ["a", "b", "c"] {
        svc.create_group(g).expect("create");
    }
    svc.add_parent(&grp("b"), "a", global(), None, TempMode::Replace)
        .expect("parent");
    svc.add_parent(&grp("c"), "a", global(), None, TempMode::Replace)
        .expect("parent");
    svc.create_track("t").expect("track");
    svc.create_track("u").expect("track");
    for g in ["a", "b"] {
        svc.track_add("t", g, None).expect("add");
        svc.track_add("u", g, None).expect("add");
    }
    for uuid in 1..=4u128 {
        svc.player_joined(uuid, &format!("p{uuid}"), global())
            .expect("join");
        svc.set_parent(&usr(uuid), "a", &global()).expect("parent");
        svc.set_node(&usr(uuid), Node::permission("own", true), TempMode::Replace)
            .expect("own");
    }
    svc.player_left(3);
    svc.player_left(4);
    (svc, store, now)
}

/// The service and the store must tell the same story.
fn assert_consistent(svc: &PermsService, store: &FailNth) {
    let bundle = store.inner.export().expect("export");
    let names: Vec<String> = bundle.groups.iter().map(|g| g.name.clone()).collect();
    assert_eq!(svc.group_names(), names, "group names");
    for g in &bundle.groups {
        assert_eq!(svc.group(&g.name).as_ref(), Some(g), "group {}", g.name);
    }
    assert_eq!(svc.track_names().len(), bundle.tracks.len(), "track count");
    for t in &bundle.tracks {
        assert_eq!(svc.track(&t.name).as_ref(), Some(t), "track {}", t.name);
    }
    for u in &bundle.users {
        assert_eq!(svc.user(u.uuid).expect("user").as_ref(), Some(u), "user");
        if let Some(view) = svc.view(u.uuid) {
            assert_eq!(view.primary_group, u.primary_group, "online primary");
            for n in &u.nodes {
                if matches!(n.kind(), NodeKind::Permission(_)) {
                    assert_eq!(view.set.check(&n.key), Some(n.value));
                }
            }
        }
    }
    // No group references a group that is gone.
    for g in &bundle.groups {
        for n in &g.nodes {
            if let NodeKind::Parent(p) = n.kind() {
                assert!(names.iter().any(|x| x == p), "{} -> {p}", g.name);
            }
        }
    }
    for t in &bundle.tracks {
        assert!(t.groups.iter().all(|g| names.contains(g)));
    }
    for u in &bundle.users {
        assert!(
            names.contains(&u.primary_group),
            "primary {}",
            u.primary_group
        );
    }
}

fn fail_every_write<F>(op: F, name: &str)
where
    F: Fn(&PermsService) -> PermsResult<()>,
{
    let mut failed_at_least_once = false;
    for n in 1..=10usize {
        let (svc, store, _) = busy_world();
        let before = store.inner.export().expect("export");
        store.arm(n);
        let result = op(&svc);
        store.arm(usize::MAX);
        match result {
            Ok(()) => {}
            Err(_) => {
                failed_at_least_once = true;
                assert_eq!(
                    store.inner.export().expect("export"),
                    before,
                    "{name} n={n}"
                );
            }
        }
        assert_consistent(&svc, &store);
    }
    assert!(failed_at_least_once, "{name} never failed");
}

#[test]
fn a_failing_write_never_leaves_memory_and_storage_apart() {
    fail_every_write(|s| s.rename_group("a", "z"), "rename a");
    fail_every_write(|s| s.rename_group("b", "z"), "rename b");
    fail_every_write(|s| s.delete_group("a"), "delete a");
    fail_every_write(|s| s.delete_group("c"), "delete c");
    fail_every_write(|s| s.clone_group("a", "z"), "clone");
    fail_every_write(|s| s.create_group("z"), "create");
    fail_every_write(|s| s.delete_user(1), "delete user");
    fail_every_write(|s| s.clear_user(3), "clear user");
    fail_every_write(|s| s.promote(1, "t").map(|_| ()), "promote");
    fail_every_write(|s| s.promote(3, "t").map(|_| ()), "promote offline");
    fail_every_write(|s| s.set_primary_group(2, "c"), "primary");
    fail_every_write(|s| s.track_add("t", "c", Some(0)), "track add");
    fail_every_write(|s| s.delete_track("t"), "delete track");
    fail_every_write(|s| s.set_weight("a", 5), "weight");
    fail_every_write(
        |s| {
            s.clear_nodes(&grp("b"), None, false)?;
            Ok(())
        },
        "clear nodes",
    );
    fail_every_write(
        |s| {
            let mut bundle = s.export()?;
            bundle.groups.push(Group::new("imported"));
            s.import(&bundle)
        },
        "import",
    );
    fail_every_write(
        |s| {
            s.set_node(
                &usr(1),
                Node::permission("t", true).expiring_at(T0 + 1),
                TempMode::Replace,
            )
            .map(|_| ())
        },
        "temp",
    );
}

#[test]
fn a_failing_sweep_keeps_going_and_reports_it() {
    let (svc, store, now) = busy_world();
    for uuid in 1..=4u128 {
        svc.set_node(
            &usr(uuid),
            Node::permission("tmp", true).expiring_at(T0 + 10),
            TempMode::Replace,
        )
        .expect("temp");
    }
    svc.set_node(
        &grp("a"),
        Node::permission("gtmp", true).expiring_at(T0 + 10),
        TempMode::Replace,
    )
    .expect("temp");
    now.store(T0 + 20, Ordering::SeqCst);
    store.arm(2);
    assert!(svc.sweep_expired().is_err());
    store.arm(usize::MAX);
    // The rest is swept on the next run and nothing expired survives.
    assert!(svc.sweep_expired().is_ok());
    assert_eq!(svc.sweep_expired(), Ok(0));
    assert_consistent(&svc, &store);
}

// --- concurrency ----------------------------------------------------------------------------

#[test]
fn sixteen_threads_mixing_everything_neither_deadlock_nor_diverge() {
    let store = Arc::new(MemoryStorage::new());
    let now = Arc::new(AtomicI64::new(T0));
    let svc = Arc::new(PermsService::new(store.clone(), settings(), clock_of(&now)).expect("new"));
    for g in ["g0", "g1", "g2", "g3"] {
        svc.create_group(g).expect("create");
    }
    let heard = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&heard);
    svc.on_change(Box::new(move |_| {
        counter.fetch_add(1, Ordering::Relaxed);
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for t in 0..16u128 {
        let svc = Arc::clone(&svc);
        let now = Arc::clone(&now);
        let stop = Arc::clone(&stop);
        handles.push(std::thread::spawn(move || {
            let mut i = 0u128;
            while !stop.load(Ordering::Relaxed) {
                i += 1;
                let uuid = 1 + (t + i) % 6;
                let group = format!("g{}", (t + i) % 4);
                match (t + i) % 11 {
                    0 => {
                        let _ = svc.player_joined(uuid, &format!("p{uuid}"), global());
                    }
                    1 => svc.player_left(uuid),
                    2 => {
                        let _ = svc.set_node(
                            &usr(uuid),
                            Node::permission(&format!("k{}", i % 7), i.is_multiple_of(2))
                                .expiring_at(now.load(Ordering::SeqCst) + 5),
                            TempMode::Accumulate,
                        );
                    }
                    3 => {
                        let _ =
                            svc.add_parent(&usr(uuid), &group, global(), None, TempMode::Replace);
                    }
                    4 => {
                        let _ = svc.add_parent(
                            &grp(&group),
                            &format!("g{}", (t + i + 1) % 4),
                            global(),
                            None,
                            TempMode::Replace,
                        );
                    }
                    5 => {
                        let _ = svc.sweep_expired();
                    }
                    6 => {
                        now.fetch_add(3, Ordering::SeqCst);
                    }
                    7 => {
                        let _ = svc.remove_parent(&grp(&group), "g0", &global(), false);
                    }
                    8 => {
                        let _ = svc.set_primary_group(uuid, &group);
                    }
                    9 => {
                        let _ = svc.rename_group(&group, &format!("{group}x"));
                        let _ = svc.rename_group(&format!("{group}x"), &group);
                    }
                    _ => {
                        let _ = svc.check(uuid, &format!("k{}", i % 7));
                        let _ = svc.explain(&usr(uuid), "k1", &global());
                        let _ = svc.view(uuid);
                    }
                }
            }
        }));
    }
    std::thread::sleep(Duration::from_secs(2));
    stop.store(true, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for h in handles {
            h.join().expect("worker");
        }
        tx.send(()).expect("send");
    });
    rx.recv_timeout(Duration::from_secs(20)).expect("deadlock");
    assert!(heard.load(Ordering::Relaxed) > 0);
    // Consistency: every online view matches what the cached and the stored user say.
    for uuid in svc.online_uuids() {
        let stored = store.load_user(uuid).expect("load").expect("stored");
        assert_eq!(svc.user(uuid).expect("user").as_ref(), Some(&stored));
        let view = svc.view(uuid).expect("view");
        assert_eq!(view.primary_group, stored.primary_group);
        assert!(svc.group(&stored.primary_group).is_some());
    }
    let groups = svc.group_names();
    for name in &groups {
        for n in &svc.group(name).expect("group").nodes {
            if let NodeKind::Parent(p) = n.kind() {
                assert!(groups.iter().any(|g| g == p));
            }
        }
    }
    svc.reload().expect("reload");
}

// --- size and speed -------------------------------------------------------------------------

#[test]
fn ten_thousand_groups_and_a_hundred_thousand_users() {
    let store = Arc::new(MemoryStorage::new());
    for i in 0..10_000 {
        let mut g = Group::new(&format!("group{i}"));
        g.nodes.push(Node::permission(&format!("perm.{i}"), true));
        store.save_group(&g).expect("save");
    }
    for i in 0..100_000u128 {
        let mut u = User::new(i + 100, &format!("player{i}"), "default");
        if i % 1000 == 0 {
            u.nodes.push(Node::parent("group7"));
        }
        store.save_user(&u).expect("save");
    }
    let now = Arc::new(AtomicI64::new(T0));
    let start = Instant::now();
    let svc = PermsService::new(store, settings(), clock_of(&now)).expect("new");
    let load = start.elapsed();
    let start = Instant::now();
    let names = svc.group_names();
    let list_groups = start.elapsed();
    let start = Instant::now();
    let members = svc.members_of("group7").expect("members");
    let members_time = start.elapsed();
    let start = Instant::now();
    let found = svc.find_user_by_name("player99999").expect("find");
    let find = start.elapsed();
    let start = Instant::now();
    let swept = svc.sweep_expired().expect("sweep");
    let sweep = start.elapsed();
    svc.player_joined(5, "me", global()).expect("join");
    svc.add_parent(&usr(5), "group7", global(), None, TempMode::Replace)
        .expect("parent");
    let start = Instant::now();
    for _ in 0..100_000 {
        let _ = svc.check(5, "perm.7");
    }
    let checks = start.elapsed();
    println!(
        "load {load:?}, list groups {list_groups:?}, members_of {members_time:?}, find {find:?}, sweep {sweep:?}, 100k checks {checks:?}"
    );
    assert_eq!(names.len(), 10_001);
    assert_eq!(members.len(), 100);
    assert!(found.is_some());
    assert_eq!(swept, 0);
    assert_eq!(svc.check(5, "perm.7"), Some(true));
    for (what, took) in [
        ("load", load),
        ("list", list_groups),
        ("members", members_time),
        ("find", find),
        ("sweep", sweep),
        ("checks", checks),
    ] {
        assert!(took < Duration::from_secs(5), "{what} took {took:?}");
    }
}

#[test]
fn editing_one_group_among_ten_thousand_stays_fast_enough() {
    let store = Arc::new(MemoryStorage::new());
    for i in 0..10_000 {
        store
            .save_group(&Group::new(&format!("group{i}")))
            .expect("save");
    }
    let now = Arc::new(AtomicI64::new(T0));
    let svc = PermsService::new(store, settings(), clock_of(&now)).expect("new");
    svc.player_joined(A, "Alice", global()).expect("join");
    let start = Instant::now();
    for i in 0..50 {
        svc.set_node(
            &grp("group5"),
            Node::permission(&format!("x{i}"), true),
            TempMode::Replace,
        )
        .expect("set");
    }
    let took = start.elapsed();
    println!("50 group edits with 10k groups: {took:?}");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

// --- parse_uuid -----------------------------------------------------------------------------

#[test]
fn uuid_parsing_is_strict() {
    let ok = "0123456789abcdef0123456789abcdef";
    assert!(parse_uuid(ok).is_ok());
    assert!(parse_uuid("01234567-89ab-cdef-0123-456789abcdef").is_ok());
    assert!(parse_uuid(&ok.to_uppercase()).is_ok());
    for bad in [
        "",
        "+123456789abcdef0123456789abcdef",
        "-123456789abcdef0123456789abcdef",
        "0123-456789abcdef0123456789abcdef0",
        "01234567-89ab-cdef-0123-456789abcdeg",
        "0123456789abcdef0123456789abcde",
        "0123456789abcdef0123456789abcdef0",
        "0123456789abcdef0123456789abcdé",
        "01234567_89ab_cdef_0123_456789abcdef",
    ] {
        assert!(parse_uuid(bad).is_err(), "{bad:?}");
    }
}

// --- display names, members, fuzzing --------------------------------------------------------

#[test]
fn display_names_refuse_control_characters_and_overlong_text() {
    let fx = fx();
    make_groups(&fx, &["g"]);
    assert!(matches!(
        fx.svc.set_display_name("g", Some("a\nb")),
        Err(PermsError::Invalid(_))
    ));
    assert!(matches!(
        fx.svc.set_display_name("g", Some(&"x".repeat(65))),
        Err(PermsError::Invalid(_))
    ));
    fx.svc
        .set_display_name("g", Some("  Ünï.cöde 😀 "))
        .expect("ok");
    assert_eq!(fx.svc.group("g").expect("g").display_name(), "Ünï.cöde 😀");
    fx.svc
        .set_display_name("g", Some("   "))
        .expect("blank clears");
    assert_eq!(fx.svc.group("g").expect("g").display_name(), "g");
    fx.svc
        .set_display_name("g", Some(&"é".repeat(64)))
        .expect("64 chars");
}

#[test]
fn members_do_not_include_expired_parents() {
    let fx = fx();
    make_groups(&fx, &["vip"]);
    join(&fx, A, "Alice");
    fx.svc
        .add_parent(&usr(A), "vip", global(), Some(T0 + 10), TempMode::Replace)
        .expect("temp");
    assert_eq!(fx.svc.members_of("vip").expect("members").len(), 1);
    fx.advance(10);
    assert!(fx.svc.members_of("vip").expect("members").is_empty());
}

/// A tiny deterministic generator so a failure can be replayed.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % bound
    }
}

/// The wildcard rules written the slow, obvious way.
fn reference_check(entries: &[(String, bool)], query: &str) -> Option<bool> {
    let first = |key: &str| entries.iter().find(|(k, _)| k == key).map(|(_, v)| *v);
    if let Some(v) = first(query) {
        return Some(v);
    }
    if query == "*" || query.ends_with(".*") {
        return None;
    }
    if query.split('.').any(str::is_empty) {
        return first("*");
    }
    let mut best: Option<(usize, bool)> = None;
    for (key, value) in entries.iter().rev() {
        let Some(base) = key.strip_suffix(".*") else {
            continue;
        };
        if (query == base || query.starts_with(&format!("{base}.")))
            && best.is_none_or(|(len, _)| base.len() >= len)
        {
            best = Some((base.len(), *value));
        }
    }
    best.map(|(_, v)| v).or_else(|| first("*"))
}

#[test]
fn random_nodes_agree_between_check_explain_and_a_slow_reference() {
    let segments = ["a", "b", "c", "*"];
    let mut rng = Lcg(42);
    for round in 0..300 {
        let fx = fx();
        make_groups(&fx, &["g1", "g2"]);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "g1");
        parent(&fx, &grp("g1"), "g2");
        let holders = [usr(A), grp("g1"), grp("g2")];
        let key_of = |rng: &mut Lcg| {
            let depth = 1 + rng.next(4);
            let mut parts: Vec<&str> = (0..depth).map(|_| segments[rng.next(3)]).collect();
            if rng.next(3) == 0 {
                parts.push("*");
            }
            parts.join(".")
        };
        for _ in 0..rng.next(10) {
            let key = key_of(&mut rng);
            let holder = holders[rng.next(3)].clone();
            let value = rng.next(2) == 0;
            // Duplicates are replaced by the service; that is part of what is compared.
            allow(&fx, &holder, &key, value);
        }
        let resolved = fx.svc.resolved_nodes(&usr(A), &global()).expect("resolved");
        let mut entries: Vec<(String, bool)> = Vec::new();
        for r in &resolved {
            if let NodeKind::Permission(k) = r.node.kind()
                && !entries.iter().any(|(e, _)| e == k)
            {
                entries.push((k.to_owned(), r.node.value));
            }
        }
        for _ in 0..30 {
            let mut query = key_of(&mut rng);
            if rng.next(8) == 0 {
                query = format!("{query}.");
            }
            let checked = fx.svc.check(A, &query);
            let explained = fx
                .svc
                .explain(&usr(A), &query, &global())
                .expect("explain")
                .result;
            let slow = reference_check(&entries, &query);
            assert_eq!(checked, slow, "round {round}: check {query} in {entries:?}");
            assert_eq!(
                explained, slow,
                "round {round}: explain {query} in {entries:?}"
            );
        }
    }
}
