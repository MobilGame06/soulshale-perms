//! Tests of `security.limit_grants` (issue 4): a player may only grant what it holds and only
//! edit below its own weight; the console, command blocks and the system are never limited.
//!
//! The fixture has groups default (0), helper (10), vip (20), mod (50) and admin (100); `mod`
//! holds `build.*`, `fly.use` and the two `soulshale-perms.*.permission.set` command nodes,
//! `admin` holds `*`.

use std::sync::Arc;
use std::thread;

use super::*;
use crate::storage::memory::MemoryStorage;

const T0: i64 = 1_000;

const MOD: u128 = 0x1001;
const MOD2: u128 = 0x1002;
const ADMIN: u128 = 0x2001;
const HELP: u128 = 0x3001;
const VICTIM: u128 = 0x4001;
const VICTIM_B: u128 = 0x4002;
const VIPUSER: u128 = 0x5001;
const NOBODY: u128 = 0x9999;

fn g(name: &str) -> HolderRef {
    HolderRef::Group(name.to_owned())
}

fn u(uuid: u128) -> HolderRef {
    HolderRef::User(uuid)
}

fn perm(key: &str, value: bool) -> Node {
    Node::permission(key, value)
}

fn set(svc: &PermsService, holder: &HolderRef, key: &str) {
    svc.set_node(holder, perm(key, true), TempMode::Replace)
        .expect("set");
}

fn join(svc: &PermsService, uuid: u128, name: &str) {
    svc.player_joined(uuid, name, ContextSet::global())
        .expect("join");
}

fn parent(svc: &PermsService, uuid: u128, group: &str) {
    svc.add_parent(
        &u(uuid),
        group,
        ContextSet::global(),
        None,
        TempMode::Replace,
    )
    .expect("parent");
}

/// The fixture; `limit` is the option.
fn fixture(limit: bool) -> PermsService {
    let settings = ServiceSettings {
        server: "main".to_owned(),
        default_group: "default".to_owned(),
        limit_grants: limit,
    };
    let svc = PermsService::new(Arc::new(MemoryStorage::new()), settings, Arc::new(|| T0))
        .expect("service");
    for (name, weight) in [("helper", 10), ("vip", 20), ("mod", 50), ("admin", 100)] {
        svc.create_group(name).expect("group");
        svc.set_weight(name, weight).expect("weight");
    }
    for key in [
        "soulshale-perms.user.permission.set",
        "soulshale-perms.group.permission.set",
        "fly.use",
        "build.*",
        "chat.color",
        "vip.kit",
    ] {
        set(&svc, &g("mod"), key);
    }
    set(&svc, &g("admin"), "*");
    set(&svc, &g("helper"), "chat.color");
    set(&svc, &g("vip"), "vip.kit");
    for (uuid, name, group) in [
        (MOD, "Mod", Some("mod")),
        (MOD2, "Mod2", Some("mod")),
        (ADMIN, "Admin", Some("admin")),
        (HELP, "Help", Some("helper")),
        (VICTIM, "Victim", None),
        (VICTIM_B, "VictimB", None),
        (VIPUSER, "VipUser", Some("vip")),
    ] {
        join(&svc, uuid, name);
        if let Some(group) = group {
            parent(&svc, uuid, group);
        }
    }
    set(&svc, &u(VICTIM), "fly.use");
    set(&svc, &u(VICTIM_B), "secret.node");
    svc.create_track("ladder").expect("track");
    for group in ["helper", "mod", "admin"] {
        svc.track_add("ladder", group, None).expect("track add");
    }
    svc.create_track("top").expect("track");
    svc.track_add("top", "mod", None).expect("track add");
    svc
}

fn keys(svc: &PermsService, holder: &HolderRef) -> Vec<String> {
    svc.own_nodes(holder)
        .expect("nodes")
        .into_iter()
        .map(|n| n.key)
        .collect()
}

fn violation<T: std::fmt::Debug>(result: PermsResult<T>) -> Violation {
    match result {
        Err(PermsError::Limit(v)) => v,
        other => panic!("expected a limit violation, got {other:?}"),
    }
}

fn mod_actor() -> Actor {
    Actor::Player(MOD)
}

fn grant(svc: &PermsService, actor: &Actor, holder: &HolderRef, key: &str) -> PermsResult<()> {
    svc.set_node_as(actor, holder, perm(key, true), TempMode::Replace)
        .map(|_| ())
}

// --- granting permissions --------------------------------------------------------------------

#[test]
fn a_moderator_with_the_set_command_cannot_grant_the_star() {
    let svc = fixture(true);
    let v = violation(grant(&svc, &mod_actor(), &u(VICTIM), "*"));
    assert_eq!(v, Violation::Grant { node: "*".into() });
    assert!(!keys(&svc, &u(VICTIM)).contains(&"*".to_owned()));
}

#[test]
fn a_moderator_cannot_grant_a_node_it_lacks() {
    let svc = fixture(true);
    let v = violation(grant(&svc, &mod_actor(), &u(VICTIM), "other.thing"));
    assert_eq!(
        v,
        Violation::Grant {
            node: "other.thing".into()
        }
    );
}

#[test]
fn a_moderator_can_grant_a_node_it_holds() {
    let svc = fixture(true);
    grant(&svc, &mod_actor(), &u(VICTIM_B), "fly.use").expect("held");
    assert!(keys(&svc, &u(VICTIM_B)).contains(&"fly.use".to_owned()));
}

#[test]
fn the_node_is_compared_in_lower_case() {
    let svc = fixture(true);
    grant(&svc, &mod_actor(), &u(VICTIM_B), "FLY.Use").expect("held");
    violation(grant(&svc, &mod_actor(), &u(VICTIM_B), "OTHER.Thing"));
}

#[test]
fn a_wildcard_holder_may_grant_everything_below_it() {
    let svc = fixture(true);
    for key in ["build.place", "build.admin.deep", "build.*", "build"] {
        grant(&svc, &mod_actor(), &u(VICTIM_B), key).unwrap_or_else(|e| panic!("{key}: {e}"));
    }
    for key in ["other.*", "*", "builder.x", "bui.*"] {
        violation(grant(&svc, &mod_actor(), &u(VICTIM_B), key));
    }
}

#[test]
fn an_exact_node_does_not_allow_granting_its_wildcard() {
    let svc = fixture(true);
    // helper holds only `chat.color`.
    let helper = Actor::Player(HELP);
    // HELP has weight 10, so it needs a target below that: nobody is, make one.
    svc.create_group("low").expect("low");
    svc.set_weight("low", -5).expect("weight");
    parent(&svc, VICTIM, "low");
    svc.set_primary_group(VICTIM, "low").expect("primary");
    // VICTIM: top weight is max(default 0, low -5) = 0, not below 10? it is: 0 < 10.
    grant(&svc, &helper, &u(VICTIM), "chat.color").expect("held exactly");
    violation(grant(&svc, &helper, &u(VICTIM), "chat.*"));
    violation(grant(&svc, &helper, &u(VICTIM), "chat.other"));
}

#[test]
fn the_star_holder_may_grant_the_star_below_its_weight() {
    let svc = fixture(true);
    let admin = Actor::Player(ADMIN);
    grant(&svc, &admin, &u(VICTIM), "*").expect("star holder");
    grant(&svc, &admin, &u(VICTIM), "any.thing").expect("covered");
    grant(&svc, &admin, &g("vip"), "a.b.*").expect("covered wildcard");
}

#[test]
fn a_denied_node_is_not_held() {
    let svc = fixture(true);
    svc.set_node(&u(ADMIN), perm("secret.x", false), TempMode::Replace)
        .expect("deny");
    let admin = Actor::Player(ADMIN);
    violation(grant(&svc, &admin, &u(VICTIM), "secret.x"));
    grant(&svc, &admin, &u(VICTIM), "secret.y").expect("others pass");
}

#[test]
fn denying_follows_the_same_rule() {
    let svc = fixture(true);
    let deny = |key: &str| {
        svc.set_node_as(
            &mod_actor(),
            &u(VICTIM_B),
            perm(key, false),
            TempMode::Replace,
        )
    };
    deny("fly.use").expect("held, may deny");
    violation(deny("other.thing"));
}

#[test]
fn temporary_nodes_follow_the_same_rule() {
    let svc = fixture(true);
    let temp = |key: &str| {
        svc.set_node_as(
            &mod_actor(),
            &u(VICTIM_B),
            perm(key, true).expiring_at(T0 + 60_000),
            TempMode::Accumulate,
        )
    };
    temp("fly.use").expect("held");
    violation(temp("other.thing"));
}

#[test]
fn removing_a_node_needs_to_hold_it() {
    let svc = fixture(true);
    violation(svc.unset_node_as(
        &mod_actor(),
        &u(VICTIM_B),
        "secret.node",
        &ContextSet::global(),
        false,
    ));
    assert!(keys(&svc, &u(VICTIM_B)).contains(&"secret.node".to_owned()));
    assert!(
        svc.unset_node_as(
            &mod_actor(),
            &u(VICTIM),
            "fly.use",
            &ContextSet::global(),
            false
        )
        .expect("held")
    );
}

#[test]
fn removing_a_temporary_node_needs_to_hold_it() {
    let svc = fixture(true);
    let at = T0 + 60_000;
    svc.set_node(
        &u(VICTIM_B),
        perm("temp.node", true).expiring_at(at),
        TempMode::Replace,
    )
    .expect("temp");
    violation(svc.unset_node_as(
        &mod_actor(),
        &u(VICTIM_B),
        "temp.node",
        &ContextSet::global(),
        true,
    ));
}

#[test]
fn clearing_needs_to_hold_every_permission_removed() {
    let svc = fixture(true);
    violation(svc.clear_nodes_as(&mod_actor(), &u(VICTIM_B), None, false));
    assert!(keys(&svc, &u(VICTIM_B)).contains(&"secret.node".to_owned()));
    let removed = svc
        .clear_nodes_as(&mod_actor(), &u(VICTIM), None, false)
        .expect("only held nodes");
    assert_eq!(removed, 1);
}

#[test]
fn clearing_only_a_context_checks_only_that_context() {
    let svc = fixture(true);
    let lobby = ContextSet {
        server: Some("lobby".into()),
        world: None,
        gamemode: None,
    };
    svc.set_node(
        &u(VICTIM),
        perm("lobby.only", true).in_context(lobby.clone()),
        TempMode::Replace,
    )
    .expect("ctx");
    // The global `fly.use` is held, `lobby.only` is not: clearing the lobby context is refused,
    // clearing the global context is not touched by it.
    violation(svc.clear_nodes_as(&mod_actor(), &u(VICTIM), Some(&lobby), false));
    svc.clear_nodes_as(&mod_actor(), &u(VICTIM), Some(&ContextSet::global()), false)
        .expect("global");
}

#[test]
fn clearing_a_user_needs_to_hold_every_permission() {
    let svc = fixture(true);
    violation(svc.clear_user_as(&mod_actor(), VICTIM_B));
    svc.clear_user_as(&mod_actor(), VICTIM).expect("held");
    assert!(keys(&svc, &u(VICTIM)).is_empty());
}

#[test]
fn parents_and_meta_need_no_permission_checks() {
    let svc = fixture(true);
    svc.set_node_as(
        &mod_actor(),
        &g("vip"),
        Node::prefix(5, "&a[V] "),
        TempMode::Replace,
    )
    .expect("prefix");
    svc.set_node_as(
        &mod_actor(),
        &g("vip"),
        Node::meta("color", "green"),
        TempMode::Replace,
    )
    .expect("meta");
}

// --- weights ---------------------------------------------------------------------------------

#[test]
fn a_user_below_the_actors_weight_can_be_edited() {
    let svc = fixture(true);
    grant(&svc, &mod_actor(), &u(VIPUSER), "fly.use").expect("20 < 50");
    grant(&svc, &mod_actor(), &u(HELP), "fly.use").expect("10 < 50");
}

#[test]
fn a_user_at_the_actors_weight_cannot_be_edited() {
    let svc = fixture(true);
    let v = violation(grant(&svc, &mod_actor(), &u(MOD2), "fly.use"));
    assert_eq!(
        v,
        Violation::Target {
            target: "Mod2".into(),
            weight: 50,
            own: 50
        }
    );
}

#[test]
fn a_user_above_the_actors_weight_cannot_be_edited() {
    let svc = fixture(true);
    let v = violation(grant(&svc, &mod_actor(), &u(ADMIN), "fly.use"));
    assert!(matches!(
        v,
        Violation::Target {
            weight: 100,
            own: 50,
            ..
        }
    ));
}

#[test]
fn a_player_cannot_edit_itself() {
    let svc = fixture(true);
    violation(grant(&svc, &mod_actor(), &u(MOD), "fly.use"));
    violation(svc.promote_as(&mod_actor(), MOD, "ladder"));
    violation(svc.set_primary_group_as(&mod_actor(), MOD, "helper"));
}

#[test]
fn a_group_below_equal_and_above() {
    let svc = fixture(true);
    grant(&svc, &mod_actor(), &g("vip"), "fly.use").expect("20 < 50");
    let equal = violation(grant(&svc, &mod_actor(), &g("mod"), "fly.use"));
    assert_eq!(
        equal,
        Violation::Target {
            target: "mod".into(),
            weight: 50,
            own: 50
        }
    );
    violation(grant(&svc, &mod_actor(), &g("admin"), "fly.use"));
}

#[test]
fn the_highest_group_of_a_user_counts() {
    let svc = fixture(true);
    parent(&svc, VICTIM, "helper");
    parent(&svc, VICTIM, "vip");
    grant(&svc, &mod_actor(), &u(VICTIM), "fly.use").expect("top is 20");
    parent(&svc, VICTIM, "admin");
    violation(grant(&svc, &mod_actor(), &u(VICTIM), "fly.use"));
}

#[test]
fn a_user_without_groups_weighs_what_the_default_group_weighs() {
    let svc = fixture(true);
    assert!(
        svc.own_nodes(&u(VICTIM_B))
            .expect("nodes")
            .iter()
            .all(|n| !n.key.starts_with("group."))
    );
    grant(&svc, &mod_actor(), &u(VICTIM_B), "fly.use").expect("0 < 50");
    // A player without a group has the default weight and cannot edit anybody, not even
    // another player without a group.
    violation(grant(&svc, &Actor::Player(VICTIM), &u(VICTIM_B), "fly.use"));
}

#[test]
fn the_primary_group_counts_for_the_weight() {
    let svc = fixture(true);
    svc.set_primary_group(VICTIM, "admin").expect("primary");
    violation(grant(&svc, &mod_actor(), &u(VICTIM), "fly.use"));
}

#[test]
fn a_chain_of_parents_counts_for_the_weight() {
    let svc = fixture(true);
    svc.create_group("sub").expect("sub");
    svc.set_weight("sub", 5).expect("weight");
    svc.add_parent(
        &g("sub"),
        "admin",
        ContextSet::global(),
        None,
        TempMode::Replace,
    )
    .expect("chain");
    parent(&svc, VICTIM, "sub");
    violation(grant(&svc, &mod_actor(), &u(VICTIM), "fly.use"));
}

#[test]
fn a_player_with_an_inherited_weight_is_as_strong_as_that_group() {
    let svc = fixture(true);
    svc.create_group("senior").expect("senior");
    svc.add_parent(
        &g("senior"),
        "mod",
        ContextSet::global(),
        None,
        TempMode::Replace,
    )
    .expect("inherits");
    parent(&svc, VICTIM, "senior");
    // VICTIM now weighs 50 through `senior`: MOD cannot edit it.
    violation(grant(&svc, &mod_actor(), &u(VICTIM), "fly.use"));
}

#[test]
fn a_parent_must_be_below_the_actors_weight() {
    let svc = fixture(true);
    let add = |group: &str| {
        svc.add_parent_as(
            &mod_actor(),
            &u(VICTIM),
            group,
            ContextSet::global(),
            None,
            TempMode::Replace,
        )
    };
    add("vip").expect("20 < 50");
    let v = violation(add("mod"));
    assert_eq!(
        v,
        Violation::Parent {
            group: "mod".into(),
            weight: 50,
            own: 50
        }
    );
    violation(add("admin"));
}

#[test]
fn temporary_parents_and_set_parent_follow_the_parent_rule() {
    let svc = fixture(true);
    svc.add_parent_as(
        &mod_actor(),
        &u(VICTIM),
        "helper",
        ContextSet::global(),
        Some(T0 + 1000),
        TempMode::Replace,
    )
    .expect("temp");
    violation(svc.add_parent_as(
        &mod_actor(),
        &u(VICTIM),
        "admin",
        ContextSet::global(),
        Some(T0 + 1000),
        TempMode::Replace,
    ));
    svc.set_parent_as(&mod_actor(), &u(VICTIM), "vip", &ContextSet::global())
        .expect("set");
    violation(svc.set_parent_as(&mod_actor(), &u(VICTIM), "admin", &ContextSet::global()));
}

#[test]
fn parents_can_be_added_to_groups_too() {
    let svc = fixture(true);
    svc.add_parent_as(
        &mod_actor(),
        &g("vip"),
        "helper",
        ContextSet::global(),
        None,
        TempMode::Replace,
    )
    .expect("below");
    violation(svc.add_parent_as(
        &mod_actor(),
        &g("vip"),
        "admin",
        ContextSet::global(),
        None,
        TempMode::Replace,
    ));
}

#[test]
fn removing_a_parent_only_needs_the_target_below() {
    let svc = fixture(true);
    assert!(
        svc.remove_parent_as(
            &mod_actor(),
            &u(VIPUSER),
            "vip",
            &ContextSet::global(),
            false
        )
        .expect("below")
    );
    violation(svc.remove_parent_as(
        &mod_actor(),
        &u(ADMIN),
        "admin",
        &ContextSet::global(),
        false,
    ));
}

#[test]
fn the_primary_group_must_be_below_the_actors_weight() {
    let svc = fixture(true);
    svc.set_primary_group_as(&mod_actor(), VICTIM, "vip")
        .expect("below");
    violation(svc.set_primary_group_as(&mod_actor(), VICTIM, "mod"));
    violation(svc.set_primary_group_as(&mod_actor(), ADMIN, "vip"));
}

#[test]
fn promote_and_demote_follow_the_limits() {
    let svc = fixture(true);
    // helper is the first rung.
    let moved = svc
        .promote_as(&mod_actor(), VICTIM, "ladder")
        .expect("helper");
    assert_eq!(
        moved,
        Moved::To {
            from: None,
            to: "helper".into()
        }
    );
    // The next rung is `mod`, which is not below the actor.
    violation(svc.promote_as(&mod_actor(), VICTIM, "ladder"));
    assert_eq!(
        svc.user(VICTIM)
            .expect("user")
            .expect("exists")
            .primary_group,
        "helper"
    );
    // Demoting from the first rung is always allowed for a user below.
    svc.demote_as(&mod_actor(), VICTIM, "ladder")
        .expect("demote");
    // The user above cannot be touched at all.
    violation(svc.promote_as(&mod_actor(), ADMIN, "ladder"));
    violation(svc.demote_as(&mod_actor(), ADMIN, "ladder"));
    violation(svc.promote_as(&mod_actor(), MOD2, "ladder"));
}

#[test]
fn promoting_into_a_group_at_the_actors_weight_is_refused() {
    let svc = fixture(true);
    let v = violation(svc.promote_as(&mod_actor(), VICTIM, "top"));
    assert!(matches!(
        v,
        Violation::Parent {
            weight: 50,
            own: 50,
            ..
        }
    ));
    assert!(
        !keys(&svc, &u(VICTIM)).contains(&"group.mod".to_owned()),
        "nothing changed"
    );
}

#[test]
fn a_weight_above_the_actors_own_is_refused() {
    let svc = fixture(true);
    let v = violation(svc.set_weight_as(&mod_actor(), "vip", 60));
    assert_eq!(
        v,
        Violation::Weight {
            weight: 60,
            own: 50
        }
    );
    assert_eq!(svc.group("vip").expect("vip").weight(), 20);
    svc.set_weight_as(&mod_actor(), "vip", 50)
        .expect("own weight");
    svc.set_weight_as(&mod_actor(), "helper", 0).expect("lower");
}

#[test]
fn a_member_cannot_raise_its_own_group_above_its_own_weight() {
    let svc = fixture(true);
    // VIPUSER (weight 20) may not even edit groups at its level: vip is at 20.
    violation(svc.set_weight_as(&Actor::Player(VIPUSER), "vip", 99));
    // A weight node set directly follows the same rule.
    violation(svc.set_node_as(&mod_actor(), &g("vip"), Node::weight(51), TempMode::Replace));
    svc.set_node_as(&mod_actor(), &g("vip"), Node::weight(49), TempMode::Replace)
        .expect("below own");
}

#[test]
fn groups_can_be_renamed_deleted_and_labelled_only_below_the_actor() {
    let svc = fixture(true);
    svc.set_display_name_as(&mod_actor(), "vip", Some("VIP"))
        .expect("label");
    violation(svc.set_display_name_as(&mod_actor(), "admin", Some("Boss")));
    violation(svc.rename_group_as(&mod_actor(), "mod", "mod2"));
    violation(svc.rename_group_as(&mod_actor(), "admin", "boss"));
    violation(svc.delete_group_as(&mod_actor(), "mod"));
    violation(svc.delete_group_as(&mod_actor(), "admin"));
    svc.rename_group_as(&mod_actor(), "vip", "vip2")
        .expect("rename");
    svc.delete_group_as(&mod_actor(), "vip2").expect("delete");
    assert!(svc.group("vip2").is_none());
    assert!(svc.group("mod").is_some() && svc.group("admin").is_some());
}

#[test]
fn users_can_be_deleted_only_below_the_actor() {
    let svc = fixture(true);
    violation(svc.delete_user_as(&mod_actor(), ADMIN));
    violation(svc.delete_user_as(&mod_actor(), MOD2));
    svc.delete_user_as(&mod_actor(), VICTIM).expect("below");
}

#[test]
fn creating_and_cloning_groups_is_not_limited() {
    let svc = fixture(true);
    // These have no `_as` form: they are reachable through the acting wrapper and the service.
    let acting = svc.acting(mod_actor());
    acting.create_group("new").expect("create");
    acting.clone_group("vip", "vip-copy").expect("clone");
    acting.create_track("t").expect("track");
}

// --- who is limited --------------------------------------------------------------------------

#[test]
fn the_console_and_the_system_are_never_limited() {
    for actor in [Actor::Console, Actor::System] {
        let svc = fixture(true);
        grant(&svc, &actor, &u(VICTIM), "*").expect("star");
        grant(&svc, &actor, &g("admin"), "any.thing").expect("admin");
        svc.set_weight_as(&actor, "vip", 1000).expect("weight");
        svc.add_parent_as(
            &actor,
            &u(VICTIM),
            "admin",
            ContextSet::global(),
            None,
            TempMode::Replace,
        )
        .expect("parent");
        svc.delete_group_as(&actor, "admin").expect("delete");
        svc.import_as(&actor, &svc.export().expect("export"))
            .expect("import");
    }
}

#[test]
fn with_the_option_off_a_player_can_do_everything() {
    let svc = fixture(false);
    let actor = mod_actor();
    grant(&svc, &actor, &u(VICTIM), "*").expect("star");
    grant(&svc, &actor, &g("admin"), "any.thing").expect("admin");
    svc.set_weight_as(&actor, "vip", 1000).expect("weight");
    svc.delete_user_as(&actor, ADMIN).expect("delete");
    svc.import_as(&actor, &svc.export().expect("export"))
        .expect("import");
}

#[test]
fn an_offline_player_is_judged_by_its_stored_data() {
    let svc = fixture(true);
    svc.player_left(MOD);
    grant(&svc, &mod_actor(), &u(VICTIM_B), "fly.use").expect("still a moderator");
    violation(grant(&svc, &mod_actor(), &u(VICTIM_B), "other.thing"));
    violation(grant(&svc, &mod_actor(), &u(ADMIN), "fly.use"));
}

#[test]
fn an_unknown_player_may_do_nothing() {
    let svc = fixture(true);
    let nobody = Actor::Player(NOBODY);
    violation(grant(&svc, &nobody, &u(VICTIM_B), "fly.use"));
    violation(grant(&svc, &nobody, &g("vip"), "fly.use"));
}

#[test]
fn unknown_targets_are_reported_as_unknown() {
    let svc = fixture(true);
    let r = grant(&svc, &mod_actor(), &g("nope"), "fly.use");
    assert!(matches!(r, Err(PermsError::NotFound(_))), "{r:?}");
    let r = grant(&svc, &mod_actor(), &u(0xdead), "fly.use");
    assert!(matches!(r, Err(PermsError::NotFound(_))), "{r:?}");
}

#[test]
fn refusals_change_nothing() {
    let svc = fixture(true);
    let before = svc.export().expect("export");
    let _ = grant(&svc, &mod_actor(), &u(VICTIM), "other.thing");
    let _ = svc.set_weight_as(&mod_actor(), "vip", 99);
    let _ = svc.delete_group_as(&mod_actor(), "admin");
    let _ = svc.clear_nodes_as(&mod_actor(), &u(VICTIM_B), None, false);
    let _ = svc.promote_as(&mod_actor(), VICTIM, "top");
    assert_eq!(svc.export().expect("export"), before);
}

#[test]
fn a_refusal_does_not_notify_listeners() {
    let svc = fixture(true);
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    svc.on_change(Box::new(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
    }));
    let _ = grant(&svc, &mod_actor(), &u(VICTIM), "other.thing");
    assert_eq!(count.load(Ordering::SeqCst), 0);
    grant(&svc, &mod_actor(), &u(VICTIM_B), "fly.use").expect("held");
    assert!(count.load(Ordering::SeqCst) > 0);
}

// --- import ------------------------------------------------------------------------------------

#[test]
fn a_player_cannot_import_while_the_option_is_on() {
    let svc = fixture(true);
    let bundle = svc.export().expect("export");
    assert_eq!(
        violation(svc.import_as(&mod_actor(), &bundle)),
        Violation::Import
    );
    svc.import_as(&Actor::Console, &bundle).expect("console");
}

// --- the acting wrapper --------------------------------------------------------------------------

#[test]
fn the_acting_wrapper_acts_for_its_actor() {
    let svc = fixture(true);
    let player = svc.acting(mod_actor());
    violation(player.set_node(&u(VICTIM), perm("other.thing", true), TempMode::Replace));
    player
        .set_node(&u(VICTIM), perm("fly.use", true), TempMode::Replace)
        .expect("held");
    let console = svc.acting(Actor::Console);
    console
        .set_node(&u(VICTIM), perm("other.thing", true), TempMode::Replace)
        .expect("console");
    // Reads go through to the service.
    assert!(console.group("mod").is_some());
}

// --- the off state is identical -----------------------------------------------------------------

type Path = (&'static str, fn(&PermsService, &Actor) -> PermsResult<()>);

fn ok<T>(r: PermsResult<T>) -> PermsResult<()> {
    r.map(|_| ())
}

/// Every mutating path, each with a case that `limit_grants` allows for the moderator.
const ALLOWED: &[Path] = &[
    ("set", |s, a| {
        ok(s.set_node_as(a, &u(VICTIM_B), perm("fly.use", true), TempMode::Replace))
    }),
    ("settemp", |s, a| {
        ok(s.set_node_as(
            a,
            &u(VICTIM_B),
            perm("fly.use", true).expiring_at(T0 + 5000),
            TempMode::Accumulate,
        ))
    }),
    ("unset", |s, a| {
        ok(s.unset_node_as(a, &u(VICTIM), "fly.use", &ContextSet::global(), false))
    }),
    ("unsettemp", |s, a| {
        ok(s.unset_node_as(a, &u(VICTIM), "fly.use", &ContextSet::global(), true))
    }),
    ("clear nodes", |s, a| {
        ok(s.clear_nodes_as(a, &u(VICTIM), None, false))
    }),
    ("clear group", |s, a| {
        ok(s.clear_nodes_as(a, &g("helper"), None, true))
    }),
    ("clear user", |s, a| ok(s.clear_user_as(a, VICTIM))),
    ("add parent", |s, a| {
        ok(s.add_parent_as(
            a,
            &u(VICTIM),
            "vip",
            ContextSet::global(),
            None,
            TempMode::Replace,
        ))
    }),
    ("add temp parent", |s, a| {
        ok(s.add_parent_as(
            a,
            &u(VICTIM),
            "vip",
            ContextSet::global(),
            Some(T0 + 5000),
            TempMode::Replace,
        ))
    }),
    ("remove parent", |s, a| {
        ok(s.remove_parent_as(a, &u(VIPUSER), "vip", &ContextSet::global(), false))
    }),
    ("set parent", |s, a| {
        ok(s.set_parent_as(a, &u(VICTIM), "helper", &ContextSet::global()))
    }),
    ("primary group", |s, a| {
        ok(s.set_primary_group_as(a, VICTIM, "vip"))
    }),
    ("weight", |s, a| ok(s.set_weight_as(a, "vip", 30))),
    ("display name", |s, a| {
        ok(s.set_display_name_as(a, "vip", Some("V")))
    }),
    ("rename", |s, a| ok(s.rename_group_as(a, "vip", "vip2"))),
    ("delete group", |s, a| ok(s.delete_group_as(a, "vip"))),
    ("delete user", |s, a| ok(s.delete_user_as(a, VICTIM))),
    ("promote", |s, a| ok(s.promote_as(a, VICTIM, "ladder"))),
    ("demote", |s, a| ok(s.demote_as(a, HELP, "ladder"))),
];

/// Every mutating path with a case that `limit_grants` refuses for the moderator.
const REFUSED: &[Path] = &[
    ("set", |s, a| {
        ok(s.set_node_as(a, &u(VICTIM), perm("other.thing", true), TempMode::Replace))
    }),
    ("set star", |s, a| {
        ok(s.set_node_as(a, &u(VICTIM), perm("*", true), TempMode::Replace))
    }),
    ("set on group", |s, a| {
        ok(s.set_node_as(a, &g("vip"), perm("other.thing", true), TempMode::Replace))
    }),
    ("settemp", |s, a| {
        ok(s.set_node_as(
            a,
            &u(VICTIM),
            perm("other.thing", true).expiring_at(T0 + 5000),
            TempMode::Replace,
        ))
    }),
    ("set above", |s, a| {
        ok(s.set_node_as(a, &u(ADMIN), perm("fly.use", true), TempMode::Replace))
    }),
    ("set equal", |s, a| {
        ok(s.set_node_as(a, &u(MOD2), perm("fly.use", true), TempMode::Replace))
    }),
    ("unset", |s, a| {
        ok(s.unset_node_as(a, &u(VICTIM_B), "secret.node", &ContextSet::global(), false))
    }),
    ("unsettemp", |s, a| {
        ok(s.unset_node_as(a, &u(VICTIM_B), "secret.node", &ContextSet::global(), true))
    }),
    ("clear nodes", |s, a| {
        ok(s.clear_nodes_as(a, &u(VICTIM_B), None, false))
    }),
    ("clear group", |s, a| {
        ok(s.clear_nodes_as(a, &g("admin"), None, false))
    }),
    ("clear user", |s, a| ok(s.clear_user_as(a, VICTIM_B))),
    ("add parent", |s, a| {
        ok(s.add_parent_as(
            a,
            &u(VICTIM),
            "admin",
            ContextSet::global(),
            None,
            TempMode::Replace,
        ))
    }),
    ("add parent equal", |s, a| {
        ok(s.add_parent_as(
            a,
            &u(VICTIM),
            "mod",
            ContextSet::global(),
            None,
            TempMode::Replace,
        ))
    }),
    ("remove parent", |s, a| {
        ok(s.remove_parent_as(a, &u(ADMIN), "admin", &ContextSet::global(), false))
    }),
    ("set parent", |s, a| {
        ok(s.set_parent_as(a, &u(VICTIM), "admin", &ContextSet::global()))
    }),
    ("primary group", |s, a| {
        ok(s.set_primary_group_as(a, VICTIM, "mod"))
    }),
    ("weight above", |s, a| ok(s.set_weight_as(a, "vip", 60))),
    ("weight of admin", |s, a| ok(s.set_weight_as(a, "admin", 1))),
    ("display name", |s, a| {
        ok(s.set_display_name_as(a, "admin", Some("A")))
    }),
    ("rename", |s, a| ok(s.rename_group_as(a, "admin", "boss"))),
    ("delete group", |s, a| ok(s.delete_group_as(a, "mod"))),
    ("delete user", |s, a| ok(s.delete_user_as(a, ADMIN))),
    ("promote", |s, a| ok(s.promote_as(a, VICTIM, "top"))),
    ("promote above", |s, a| ok(s.promote_as(a, ADMIN, "ladder"))),
    ("demote above", |s, a| ok(s.demote_as(a, ADMIN, "ladder"))),
    ("import", |s, a| {
        let bundle = s.export()?;
        s.import_as(a, &bundle)
    }),
];

#[test]
fn matrix_of_actors_option_and_paths() {
    let actors = [Actor::Console, Actor::System, mod_actor()];
    for limit in [false, true] {
        for actor in actors {
            for (name, path) in ALLOWED {
                let svc = fixture(limit);
                let r = path(&svc, &actor);
                assert!(r.is_ok(), "allowed {name} limit={limit} {actor:?}: {r:?}");
            }
            for (name, path) in REFUSED {
                let svc = fixture(limit);
                let r = path(&svc, &actor);
                let limited = limit && matches!(actor, Actor::Player(_));
                if limited {
                    assert!(
                        matches!(r, Err(PermsError::Limit(_))),
                        "refused {name} {actor:?}: {r:?}"
                    );
                } else {
                    assert!(r.is_ok(), "unlimited {name} limit={limit} {actor:?}: {r:?}");
                }
            }
        }
    }
}

#[test]
fn a_refused_path_leaves_the_data_as_it_was() {
    for (name, path) in REFUSED {
        let svc = fixture(true);
        let before = svc.export().expect("export");
        let r = path(&svc, &mod_actor());
        assert!(matches!(r, Err(PermsError::Limit(_))), "{name}: {r:?}");
        assert_eq!(svc.export().expect("export"), before, "{name} changed data");
    }
}

#[test]
fn the_off_state_gives_the_same_result_as_the_system_for_every_path() {
    for (name, path) in ALLOWED.iter().chain(REFUSED) {
        let plain = fixture(false);
        let as_player = fixture(false);
        let a = path(&plain, &Actor::System);
        let b = path(&as_player, &mod_actor());
        assert_eq!(a, b, "{name}: result differs");
        assert_eq!(
            plain.export().expect("export"),
            as_player.export().expect("export"),
            "{name}: data differs"
        );
    }
}

#[test]
fn the_default_option_is_off() {
    // The plain methods (callers that know no actor) are never limited, whatever the option.
    let svc = fixture(true);
    svc.set_node(&u(VICTIM), perm("*", true), TempMode::Replace)
        .expect("system");
    svc.delete_group("admin").expect("system");
}

// --- concurrency -----------------------------------------------------------------------------

#[test]
fn concurrent_actors_are_checked_under_the_lock() {
    let svc = Arc::new(fixture(true));
    let mut handles = Vec::new();
    for i in 0..8u128 {
        let svc = Arc::clone(&svc);
        handles.push(thread::spawn(move || {
            let victim = 0x7000 + i;
            svc.player_joined(victim, &format!("V{i}"), ContextSet::global())
                .expect("join");
            for round in 0..20 {
                let held = svc.set_node_as(
                    &mod_actor(),
                    &u(victim),
                    perm("fly.use", true),
                    TempMode::Replace,
                );
                assert!(held.is_ok(), "{held:?}");
                let bad = svc.set_node_as(
                    &mod_actor(),
                    &u(victim),
                    perm(&format!("bad.node{round}"), true),
                    TempMode::Replace,
                );
                assert!(matches!(bad, Err(PermsError::Limit(_))), "{bad:?}");
                let star = svc.set_node_as(
                    &Actor::Player(victim),
                    &u(victim),
                    perm("*", true),
                    TempMode::Replace,
                );
                assert!(matches!(star, Err(PermsError::Limit(_))), "{star:?}");
            }
        }));
    }
    for h in handles {
        h.join().expect("thread");
    }
    for i in 0..8u128 {
        let nodes = keys(&svc, &u(0x7000 + i));
        assert_eq!(nodes, vec!["fly.use".to_owned()]);
    }
}

#[test]
fn losing_a_node_while_granting_is_decided_atomically() {
    // One thread takes `fly.use` away from the moderator's group while another grants it:
    // every grant either happened while the moderator still held it or is refused; no
    // grant slips through afterwards.
    let svc = Arc::new(fixture(true));
    let granter = {
        let svc = Arc::clone(&svc);
        thread::spawn(move || {
            let mut outcomes = Vec::new();
            for _ in 0..200 {
                outcomes.push(
                    svc.set_node_as(
                        &mod_actor(),
                        &u(VICTIM_B),
                        perm("fly.use", true),
                        TempMode::Replace,
                    )
                    .is_ok(),
                );
            }
            outcomes
        })
    };
    let remover = {
        let svc = Arc::clone(&svc);
        thread::spawn(move || {
            svc.unset_node(&g("mod"), "fly.use", &ContextSet::global(), false)
                .expect("remove")
        })
    };
    let outcomes = granter.join().expect("granter");
    assert!(remover.join().expect("remover"));
    // Once refused, always refused: the removal is permanent.
    let first_refusal = outcomes.iter().position(|ok| !ok);
    if let Some(at) = first_refusal {
        assert!(outcomes[at..].iter().all(|ok| !ok), "{outcomes:?}");
    }
    assert!(!outcomes.is_empty());
    violation(grant(&svc, &mod_actor(), &u(VICTIM_B), "fly.use"));
}

// --- messages ----------------------------------------------------------------------------------

#[test]
fn the_error_texts_name_the_node_and_the_weights() {
    assert_eq!(
        Violation::Grant { node: "a.b".into() }.to_string(),
        "You cannot grant a permission you do not have: a.b"
    );
    assert_eq!(
        Violation::Target {
            target: "Bob".into(),
            weight: 100,
            own: 50
        }
        .to_string(),
        "You cannot edit Bob: its weight (100) is not below yours (50)"
    );
    let e = PermsError::Limit(Violation::Import);
    assert!(e.to_string().contains("limit_grants"));
}

#[test]
fn the_localized_messages_escape_their_arguments() {
    use crate::lang::{Lang, violation as text};
    let attack = "<click:run_command:/op x>";
    for lang in [Lang::En, Lang::De] {
        for v in [
            Violation::Grant {
                node: attack.into(),
            },
            Violation::Target {
                target: attack.into(),
                weight: 1,
                own: 0,
            },
            Violation::Parent {
                group: attack.into(),
                weight: 1,
                own: 0,
            },
            Violation::Weight { weight: 2, own: 1 },
            Violation::Import,
        ] {
            let out = text(lang, &v);
            assert!(!out.contains(&format!(" {attack}")), "{out}");
            assert!(!out.contains(&format!(">{attack}")), "{out}");
            if out.contains("click") {
                assert!(out.contains("\\<click"), "{out}");
            }
        }
    }
    let de = text(Lang::De, &Violation::Grant { node: "x.y".into() });
    assert!(de.contains("Berechtigung") && de.contains("x.y"), "{de}");
}
