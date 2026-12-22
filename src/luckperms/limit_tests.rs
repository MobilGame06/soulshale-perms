//! Tests of `security.limit_grants` for the LuckPerms editor (issue 4): a batch is checked for
//! the player that applies it and the player that opened the session; one violation refuses the
//! whole batch.

use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::model::{ContextSet, Node};
use crate::service::{Clock, HolderRef, ServiceSettings, TempMode};
use crate::storage::memory::MemoryStorage;

const MOD: u128 = 0x1001;
const ADMIN: u128 = 0x2001;
const VICTIM: u128 = 0x4001;

fn g(name: &str) -> HolderRef {
    HolderRef::Group(name.to_owned())
}

fn u(uuid: u128) -> HolderRef {
    HolderRef::User(uuid)
}

fn uuid_text(uuid: u128) -> String {
    format!("{uuid:032x}")
}

fn fixture(limit: bool) -> PermsService {
    let clock: Clock = Arc::new(|| 1_000_000);
    let svc = PermsService::new(
        Arc::new(MemoryStorage::new()),
        ServiceSettings {
            server: "main".to_owned(),
            default_group: "default".to_owned(),
            limit_grants: limit,
        },
        clock,
    )
    .expect("service");
    for (name, weight) in [("vip", 20), ("mod", 50), ("admin", 100)] {
        svc.create_group(name).expect("group");
        svc.set_weight(name, weight).expect("weight");
    }
    for key in ["fly.use", "build.*"] {
        svc.set_node(&g("mod"), Node::permission(key, true), TempMode::Replace)
            .expect("set");
    }
    svc.set_node(&g("admin"), Node::permission("*", true), TempMode::Replace)
        .expect("set");
    for (uuid, name, group) in [
        (MOD, "Mod", Some("mod")),
        (ADMIN, "Admin", Some("admin")),
        (VICTIM, "Victim", None),
    ] {
        svc.player_joined(uuid, name, ContextSet::global())
            .expect("join");
        if let Some(group) = group {
            svc.add_parent(
                &u(uuid),
                group,
                ContextSet::global(),
                None,
                TempMode::Replace,
            )
            .expect("parent");
        }
    }
    svc
}

/// A group entry of the editor document with everything the group holds now plus `extra`.
fn group_entry(svc: &PermsService, id: &str, extra: &[(&str, bool)]) -> Value {
    let mut nodes: Vec<Value> = svc
        .own_nodes(&g(id))
        .unwrap_or_default()
        .iter()
        .map(|n| json!({ "key": n.key, "value": n.value }))
        .collect();
    nodes.extend(extra.iter().map(|(k, v)| json!({ "key": k, "value": v })));
    json!({ "type": "group", "id": id, "nodes": nodes })
}

fn user_entry(svc: &PermsService, uuid: u128, extra: &[(&str, bool)]) -> Value {
    let mut nodes: Vec<Value> = svc
        .own_nodes(&u(uuid))
        .unwrap_or_default()
        .iter()
        .map(|n| json!({ "key": n.key, "value": n.value }))
        .collect();
    nodes.extend(extra.iter().map(|(k, v)| json!({ "key": k, "value": v })));
    json!({ "type": "user", "id": uuid_text(uuid), "nodes": nodes })
}

fn doc(changes: Vec<Value>) -> Value {
    json!({ "sessionId": "sess", "changes": changes })
}

fn sessions(creator: Actor) -> Sessions {
    let s = Sessions::default();
    s.register_by("sess", 0, creator);
    s
}

fn apply_for(
    svc: &PermsService,
    s: &Sessions,
    doc: &Value,
    sender: Actor,
) -> Result<Report, LpError> {
    apply_saved_as(s, svc, doc, false, 1, &sender)
}

fn limit_of(result: Result<Report, LpError>) -> Violation {
    match result {
        Err(LpError::Limit(v)) => v,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn has(svc: &PermsService, holder: &HolderRef, key: &str) -> bool {
    svc.own_nodes(holder)
        .map(|nodes| nodes.iter().any(|n| n.key == key))
        .unwrap_or(false)
}

#[test]
fn a_good_batch_is_applied() {
    let svc = fixture(true);
    let batch = doc(vec![
        group_entry(&svc, "vip", &[("fly.use", true), ("build.place", true)]),
        user_entry(&svc, VICTIM, &[("fly.use", true)]),
    ]);
    let report = apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    )
    .expect("allowed");
    assert_eq!(report.nodes_set, 3);
    assert!(has(&svc, &g("vip"), "fly.use"));
    assert!(has(&svc, &u(VICTIM), "fly.use"));
}

#[test]
fn one_bad_change_leaves_everything_unchanged() {
    let svc = fixture(true);
    let batch = doc(vec![
        group_entry(&svc, "vip", &[("fly.use", true)]),
        user_entry(&svc, VICTIM, &[("other.thing", true)]),
        group_entry(&svc, "default", &[("fly.use", true)]),
    ]);
    let before = svc.export().expect("export");
    let v = limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    ));
    assert_eq!(
        v,
        Violation::Grant {
            node: "other.thing".into()
        }
    );
    assert_eq!(svc.export().expect("export"), before);
    assert!(!has(&svc, &g("vip"), "fly.use"));
}

#[test]
fn the_first_violation_is_named() {
    let svc = fixture(true);
    let batch = doc(vec![
        group_entry(&svc, "vip", &[("first.bad", true)]),
        group_entry(&svc, "default", &[("second.bad", true)]),
    ]);
    let v = limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    ));
    assert_eq!(
        v,
        Violation::Grant {
            node: "first.bad".into()
        }
    );
    let text = LpError::Limit(v).to_string();
    assert!(
        text.contains("nothing applied") && text.contains("first.bad"),
        "{text}"
    );
}

#[test]
fn editing_a_group_above_the_actor_refuses_the_batch() {
    let svc = fixture(true);
    let batch = doc(vec![
        group_entry(&svc, "vip", &[("fly.use", true)]),
        group_entry(&svc, "admin", &[("fly.use", true)]),
    ]);
    let before = svc.export().expect("export");
    let v = limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    ));
    assert!(matches!(
        v,
        Violation::Target {
            weight: 100,
            own: 50,
            ..
        }
    ));
    assert_eq!(svc.export().expect("export"), before);
}

#[test]
fn removing_a_node_the_actor_lacks_refuses_the_batch() {
    let svc = fixture(true);
    svc.set_node(
        &g("vip"),
        Node::permission("secret.node", true),
        TempMode::Replace,
    )
    .expect("set");
    // The saved list of `vip` no longer has `secret.node`.
    let batch = doc(vec![json!({ "type": "group", "id": "vip", "nodes": [] })]);
    let v = limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    ));
    assert_eq!(
        v,
        Violation::Grant {
            node: "secret.node".into()
        }
    );
    assert!(has(&svc, &g("vip"), "secret.node"));
}

#[test]
fn a_parent_at_the_actors_weight_refuses_the_batch() {
    let svc = fixture(true);
    let batch = doc(vec![user_entry(&svc, VICTIM, &[("group.mod", true)])]);
    let v = limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    ));
    assert!(matches!(
        v,
        Violation::Parent {
            weight: 50,
            own: 50,
            ..
        }
    ));
}

#[test]
fn a_weight_above_the_actor_refuses_the_batch() {
    let svc = fixture(true);
    let batch = doc(vec![group_entry(&svc, "vip", &[("weight.99", true)])]);
    let v = limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    ));
    assert_eq!(
        v,
        Violation::Weight {
            weight: 99,
            own: 50
        }
    );
}

#[test]
fn deleting_above_the_actor_refuses_the_batch() {
    let svc = fixture(true);
    for deletion in [
        json!({ "groupDeletions": ["admin"] }),
        json!({ "userDeletions": [uuid_text(ADMIN)] }),
    ] {
        let batch = json!({
            "sessionId": "sess",
            "changes": [group_entry(&svc, "vip", &[("fly.use", true)])],
            "groupDeletions": deletion.get("groupDeletions").cloned().unwrap_or(json!([])),
            "userDeletions": deletion.get("userDeletions").cloned().unwrap_or(json!([])),
        });
        let before = svc.export().expect("export");
        let v = limit_of(apply_for(
            &svc,
            &sessions(Actor::Player(MOD)),
            &batch,
            Actor::Player(MOD),
        ));
        assert!(matches!(v, Violation::Target { weight: 100, .. }), "{v:?}");
        assert_eq!(svc.export().expect("export"), before);
    }
}

#[test]
fn deleting_below_the_actor_is_applied() {
    let svc = fixture(true);
    let batch = json!({
        "sessionId": "sess",
        "changes": [],
        "groupDeletions": ["vip"],
        "userDeletions": [uuid_text(VICTIM)],
    });
    let report = apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    )
    .expect("allowed");
    assert_eq!(report.deleted, 2);
    assert!(svc.group("vip").is_none());
}

#[test]
fn a_new_group_with_held_nodes_is_created() {
    let svc = fixture(true);
    let batch = doc(vec![json!({ "type": "group", "id": "fresh", "nodes": [
        { "key": "fly.use", "value": true }
    ]})]);
    let report = apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    )
    .expect("allowed");
    assert_eq!(report.groups_created, 1);
    assert!(has(&svc, &g("fresh"), "fly.use"));
}

#[test]
fn a_new_group_with_an_unheld_node_is_not_created_at_all() {
    let svc = fixture(true);
    let batch = doc(vec![
        json!({ "type": "group", "id": "fresh", "nodes": [{ "key": "fly.use", "value": true }]}),
        group_entry(&svc, "vip", &[("other.thing", true)]),
    ]);
    limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    ));
    assert!(svc.group("fresh").is_none(), "the batch is atomic");
}

#[test]
fn the_console_applies_the_same_batch() {
    let svc = fixture(true);
    let batch = doc(vec![
        group_entry(&svc, "admin", &[("anything.goes", true)]),
        user_entry(&svc, VICTIM, &[("*", true)]),
    ]);
    apply_for(&svc, &sessions(Actor::Console), &batch, Actor::Console).expect("console");
    assert!(has(&svc, &u(VICTIM), "*"));
}

#[test]
fn the_option_off_applies_everything_for_a_player() {
    let svc = fixture(false);
    let batch = doc(vec![user_entry(&svc, VICTIM, &[("*", true)])]);
    apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Player(MOD),
    )
    .expect("off");
    assert!(has(&svc, &u(VICTIM), "*"));
}

#[test]
fn the_player_that_opened_the_session_is_limited_even_when_the_console_applies() {
    let svc = fixture(true);
    let batch = doc(vec![user_entry(&svc, VICTIM, &[("*", true)])]);
    limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &batch,
        Actor::Console,
    ));
    assert!(!has(&svc, &u(VICTIM), "*"));
}

#[test]
fn a_session_of_the_console_applied_by_a_player_is_limited_by_the_player() {
    let svc = fixture(true);
    let batch = doc(vec![user_entry(&svc, VICTIM, &[("*", true)])]);
    limit_of(apply_for(
        &svc,
        &sessions(Actor::Console),
        &batch,
        Actor::Player(MOD),
    ));
}

#[test]
fn both_the_creator_and_the_sender_must_pass() {
    let svc = fixture(true);
    // ADMIN holds `*`, MOD does not: the batch passes for ADMIN alone and fails for MOD.
    let batch = doc(vec![user_entry(&svc, VICTIM, &[("anything.goes", true)])]);
    limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(ADMIN)),
        &batch,
        Actor::Player(MOD),
    ));
    apply_for(
        &svc,
        &sessions(Actor::Player(ADMIN)),
        &batch,
        Actor::Player(ADMIN),
    )
    .expect("admin on both sides");
}

#[test]
fn a_refused_session_stays_open_for_an_unlimited_retry() {
    let svc = fixture(true);
    let batch = doc(vec![user_entry(&svc, VICTIM, &[("other.thing", true)])]);
    let s = sessions(Actor::Console);
    limit_of(apply_for(&svc, &s, &batch, Actor::Player(MOD)));
    // Not marked done: the console can still apply it.
    apply_for(&svc, &s, &batch, Actor::Console).expect("retry");
    assert!(has(&svc, &u(VICTIM), "other.thing"));
    // And now it is done.
    assert_eq!(
        apply_for(&svc, &s, &batch, Actor::Console),
        Err(LpError::SessionDone)
    );
}

#[test]
fn checking_never_touches_the_real_data() {
    let svc = fixture(true);
    let batch = doc(vec![
        group_entry(&svc, "vip", &[("fly.use", true)]),
        json!({ "type": "group", "id": "fresh", "nodes": [] }),
    ]);
    let before = svc.export().expect("export");
    let parsed = payload::parse_response(&batch).expect("parse");
    apply::check_batch(&svc, &parsed, &Actor::Player(MOD)).expect("passes");
    assert_eq!(svc.export().expect("export"), before);
    assert!(svc.group("fresh").is_none());
}

#[test]
fn an_offline_creator_is_judged_by_its_stored_data() {
    let svc = fixture(true);
    svc.player_left(MOD);
    let ok = doc(vec![group_entry(&svc, "vip", &[("fly.use", true)])]);
    apply_for(&svc, &sessions(Actor::Player(MOD)), &ok, Actor::Console).expect("still a mod");
    let bad = doc(vec![group_entry(&svc, "vip", &[("other.thing", true)])]);
    limit_of(apply_for(
        &svc,
        &sessions(Actor::Player(MOD)),
        &bad,
        Actor::Console,
    ));
}

#[test]
fn sessions_remember_who_opened_them() {
    let s = Sessions::default();
    s.register_by("a", 0, Actor::Player(7));
    s.register("b", 0);
    assert_eq!(s.claim_by("a", 1, false), Ok(Actor::Player(7)));
    assert_eq!(s.claim_by("b", 1, false), Ok(Actor::System));
    // A forced code this process does not know has no creator.
    assert_eq!(s.claim_by("zzz", 1, true), Ok(Actor::System));
    s.release("a");
    assert_eq!(s.claim_by("a", 2, false), Ok(Actor::Player(7)));
    assert_eq!(s.claim_by("a", 3, false), Err(LpError::SessionDone));
}

#[test]
fn an_upload_registers_the_uploader_as_creator() {
    struct Fake;
    impl Bytebin for Fake {
        fn upload(&self, _body: &[u8]) -> Result<String, LpError> {
            Ok("abc123".to_owned())
        }
        fn download(&self, _code: &str) -> Result<Vec<u8>, LpError> {
            Err(LpError::UnknownSession)
        }
    }
    let svc = fixture(true);
    let data = collect(&svc, Vec::new());
    let s = Sessions::default();
    let player = Uploader {
        name: "Mod".to_owned(),
        uuid: MOD,
    };
    upload(
        &Fake,
        &s,
        "https://luckperms.net/editor/",
        &data,
        &player,
        0,
    )
    .expect("upload");
    assert_eq!(s.claim_by("abc123", 1, false), Ok(Actor::Player(MOD)));
    upload(
        &Fake,
        &s,
        "https://luckperms.net/editor/",
        &data,
        &Uploader::console(),
        0,
    )
    .expect("upload");
    assert_eq!(s.claim_by("abc123", 1, false), Ok(Actor::Console));
}
