//! Applying what the LuckPerms editor saved.
//!
//! Every change goes through [`PermsService`], so validation, cycle detection and persistence
//! stay in one place. For each holder the saved node list is compared with the nodes the
//! holder has now and only the difference is written. Whatever cannot be applied is reported
//! as a warning; nothing is dropped silently.

use super::payload::{Change, EditedNode, HolderType, Response};
use crate::error::PermsError;
use crate::model::{Node, NodeKind};
use crate::service::{HolderRef, PermsService, SetOutcome, TempMode, parse_uuid};

/// What an application did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Groups, users and tracks whose data changed.
    pub holders_changed: usize,
    pub nodes_set: usize,
    pub nodes_removed: usize,
    pub tracks_changed: usize,
    pub groups_created: usize,
    /// Users, groups and tracks that were deleted.
    pub deleted: usize,
    pub warnings: Vec<String>,
}

impl Report {
    /// Whether anything changed at all.
    pub fn is_empty(&self) -> bool {
        self.holders_changed == 0
            && self.nodes_set == 0
            && self.nodes_removed == 0
            && self.tracks_changed == 0
            && self.groups_created == 0
            && self.deleted == 0
    }
}

/// A node as our service stores it: permission keys and group names in lower case.
fn normalized(mut node: Node) -> Node {
    let key = match node.kind() {
        NodeKind::Permission(k) => Some(k.to_ascii_lowercase()),
        NodeKind::Parent(p) => Some(format!("group.{}", p.to_ascii_lowercase())),
        _ => None,
    };
    if let Some(key) = key {
        node.key = key;
    }
    node
}

/// Whether the current node already says what the editor saved. The editor knows seconds only.
fn same_content(current: &Node, desired: &Node) -> bool {
    current.same_entry(desired)
        && current.value == desired.value
        && current.expiry_ms.map(|ms| ms.div_euclid(1000))
            == desired.expiry_ms.map(|ms| ms.div_euclid(1000))
}

/// The nodes of one holder to remove and to set.
#[derive(Debug, Default)]
struct Diff {
    remove: Vec<Node>,
    set: Vec<Node>,
}

fn diff(current: &[Node], edited: &[EditedNode]) -> Diff {
    let mut desired: Vec<Node> = Vec::new();
    for e in edited {
        let node = normalized(e.node.clone());
        match desired.iter_mut().find(|d| d.same_entry(&node)) {
            Some(existing) => *existing = node,
            None => desired.push(node),
        }
    }
    let mut out = Diff::default();
    for cur in current {
        let wanted = desired.iter().find(|d| d.same_entry(cur));
        match wanted {
            None => out.remove.push(cur.clone()),
            // A temporary node is only ever replaced by a later one, so a changed temporary
            // node is removed first.
            Some(d) if !same_content(cur, d) && cur.is_temporary() => out.remove.push(cur.clone()),
            Some(_) => {}
        }
    }
    for d in desired {
        if !current.iter().any(|c| same_content(c, &d)) {
            out.set.push(d);
        }
    }
    out
}

/// A holder with its saved nodes, ready to apply.
struct Planned {
    holder: HolderRef,
    label: String,
    diff: Diff,
}

fn plan_holders(service: &PermsService, response: &Response, report: &mut Report) -> Vec<Planned> {
    let mut planned: Vec<Planned> = Vec::new();
    for change in &response.changes {
        let Change::Holder { kind, id, nodes } = change else {
            continue;
        };
        let (holder, label) = match kind {
            HolderType::Group => {
                let name = id.to_ascii_lowercase();
                (HolderRef::Group(name.clone()), format!("group {name}"))
            }
            HolderType::User => match parse_uuid(id) {
                Ok(uuid) => (HolderRef::User(uuid), format!("user {id}")),
                Err(_) => {
                    report
                        .warnings
                        .push(format!("user {id}: not a valid UUID, skipped"));
                    continue;
                }
            },
        };
        if planned.iter().any(|p| p.holder == holder) {
            report.warnings.push(format!(
                "{label}: listed twice, the second entry was skipped"
            ));
            continue;
        }
        match service.own_nodes(&holder) {
            Ok(current) => planned.push(Planned {
                holder,
                label,
                diff: diff(&current, nodes),
            }),
            Err(PermsError::NotFound(_)) if *kind == HolderType::User => report.warnings.push(
                format!("{label}: unknown user (not online and not stored), skipped"),
            ),
            Err(e) => report.warnings.push(format!("{label}: {e}")),
        }
    }
    planned
}

/// Creates the groups the editor made and our service does not have yet.
fn create_groups(service: &PermsService, response: &Response, report: &mut Report) {
    for change in &response.changes {
        let Change::Holder {
            kind: HolderType::Group,
            id,
            ..
        } = change
        else {
            continue;
        };
        if service.group(id).is_some() {
            continue;
        }
        match service.create_group(id) {
            Ok(()) => report.groups_created += 1,
            Err(e) => report
                .warnings
                .push(format!("group {id}: not created ({e})")),
        }
    }
}

fn apply_holders(service: &PermsService, planned: &[Planned], report: &mut Report) {
    let mut touched = vec![false; planned.len()];
    // Removals first for every holder, so that no step of the sets can see a cycle that the
    // final state does not have.
    for (i, p) in planned.iter().enumerate() {
        for node in &p.diff.remove {
            match service.unset_node(&p.holder, &node.key, &node.context, false) {
                Ok(true) => {
                    report.nodes_removed += 1;
                    touched[i] = true;
                }
                Ok(false) => {}
                Err(e) => report
                    .warnings
                    .push(format!("{}: removing {}: {e}", p.label, node.key)),
            }
        }
    }
    for (i, p) in planned.iter().enumerate() {
        for node in &p.diff.set {
            match service.set_node(&p.holder, node.clone(), TempMode::Replace) {
                Ok(SetOutcome::Added | SetOutcome::Replaced | SetOutcome::Extended(_)) => {
                    report.nodes_set += 1;
                    touched[i] = true;
                }
                Ok(SetOutcome::Unchanged | SetOutcome::Denied) => {}
                Err(e) => report
                    .warnings
                    .push(format!("{}: setting {}: {e}", p.label, node.key)),
            }
        }
    }
    report.holders_changed += touched.iter().filter(|t| **t).count();
}

fn apply_track(service: &PermsService, id: &str, groups: &[String], report: &mut Report) {
    let name = id.to_ascii_lowercase();
    let mut changed = false;
    if service.track(&name).is_none() {
        match service.create_track(&name) {
            Ok(()) => changed = true,
            Err(e) => {
                report
                    .warnings
                    .push(format!("track {name}: not created ({e})"));
                return;
            }
        }
    }
    let mut target: Vec<String> = Vec::new();
    for group in groups {
        let group = group.to_ascii_lowercase();
        if service.group(&group).is_none() {
            report
                .warnings
                .push(format!("track {name}: unknown group {group} left out"));
        } else if !target.contains(&group) {
            target.push(group);
        }
    }
    let current = service.track(&name).map(|t| t.groups).unwrap_or_default();
    let common = current
        .iter()
        .zip(&target)
        .take_while(|(a, b)| a == b)
        .count();
    for group in &current[common..] {
        match service.track_remove(&name, group) {
            Ok(()) => changed = true,
            Err(e) => report
                .warnings
                .push(format!("track {name}: removing {group}: {e}")),
        }
    }
    for group in &target[common..] {
        match service.track_add(&name, group, None) {
            Ok(()) => changed = true,
            Err(e) => report
                .warnings
                .push(format!("track {name}: adding {group}: {e}")),
        }
    }
    if changed {
        report.tracks_changed += 1;
    }
}

fn apply_deletions(service: &PermsService, response: &Response, report: &mut Report) {
    for id in &response.user_deletions {
        match parse_uuid(id) {
            Ok(uuid) => match service.delete_user(uuid) {
                Ok(()) => report.deleted += 1,
                Err(e) => report
                    .warnings
                    .push(format!("user {id}: not deleted ({e})")),
            },
            Err(_) => report
                .warnings
                .push(format!("user {id}: not a valid UUID, not deleted")),
        }
    }
    let default = service.settings().default_group;
    for id in &response.group_deletions {
        if id.eq_ignore_ascii_case(&default) {
            report.warnings.push(format!(
                "group {id}: the default group cannot be deleted, refused"
            ));
            continue;
        }
        match service.delete_group(id) {
            Ok(()) => report.deleted += 1,
            Err(e) => report
                .warnings
                .push(format!("group {id}: not deleted ({e})")),
        }
    }
    for id in &response.track_deletions {
        match service.delete_track(id) {
            Ok(()) => report.deleted += 1,
            Err(e) => report
                .warnings
                .push(format!("track {id}: not deleted ({e})")),
        }
    }
}

/// Applies a converted response to the service.
pub fn apply(service: &PermsService, response: &Response) -> Report {
    let mut report = Report {
        warnings: response.warnings.clone(),
        ..Report::default()
    };
    create_groups(service, response, &mut report);
    let planned = plan_holders(service, response, &mut report);
    apply_holders(service, &planned, &mut report);
    for change in &response.changes {
        if let Change::Track { id, groups } = change {
            apply_track(service, id, groups, &mut report);
        }
    }
    apply_deletions(service, response, &mut report);
    report
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;
    use crate::luckperms::payload::parse_response;
    use crate::model::ContextSet;
    use crate::service::{Clock, ServiceSettings};
    use crate::storage::memory::MemoryStorage;
    use serde_json::json;

    const NOW: i64 = 1_000_000;

    fn service() -> PermsService {
        let now = Arc::new(AtomicI64::new(NOW));
        let clock: Clock = Arc::new(move || now.load(Ordering::SeqCst));
        PermsService::new(
            Arc::new(MemoryStorage::new()),
            ServiceSettings {
                server: "main".to_owned(),
                default_group: "default".to_owned(),
            },
            clock,
        )
        .expect("service")
    }

    fn run(svc: &PermsService, doc: serde_json::Value) -> Report {
        apply(svc, &parse_response(&doc).expect("parse"))
    }

    fn group_nodes(svc: &PermsService, name: &str) -> Vec<Node> {
        svc.own_nodes(&HolderRef::Group(name.to_owned()))
            .expect("group")
    }

    #[test]
    fn creates_a_group_and_sets_nodes() {
        let svc = service();
        let report = run(
            &svc,
            json!({ "sessionId": "s", "changes": [{ "type": "group", "id": "vip", "nodes": [
                { "key": "Essentials.Fly", "value": true },
                { "key": "group.default", "value": true },
                { "key": "prefix.10.&a[VIP] ", "value": true }
            ]}]}),
        );
        assert_eq!(report.groups_created, 1);
        assert_eq!(report.nodes_set, 3);
        assert_eq!(report.holders_changed, 1);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let nodes = group_nodes(&svc, "vip");
        assert!(nodes.iter().any(|n| n.key == "essentials.fly"));
        assert!(nodes.iter().any(|n| n.key == "group.default"));
    }

    #[test]
    fn expiry_seconds_become_milliseconds_with_context() {
        let svc = service();
        let at = NOW / 1000 + 3600;
        run(
            &svc,
            json!({ "sessionId": "s", "changes": [{ "type": "group", "id": "default", "nodes": [
                { "key": "kit.daily", "value": true, "expiry": at, "context": { "server": "main" } }
            ]}]}),
        );
        let nodes = group_nodes(&svc, "default");
        let node = nodes.iter().find(|n| n.key == "kit.daily").expect("node");
        assert_eq!(node.expiry_ms, Some(at * 1000));
        assert_eq!(node.context.server.as_deref(), Some("main"));
    }

    #[test]
    fn only_the_difference_is_written_and_unsaved_nodes_go() {
        let svc = service();
        let default = HolderRef::Group("default".to_owned());
        svc.set_node(&default, Node::permission("a", true), TempMode::Replace)
            .expect("a");
        svc.set_node(&default, Node::permission("b", true), TempMode::Replace)
            .expect("b");
        let report = run(
            &svc,
            json!({ "sessionId": "s", "changes": [{ "type": "group", "id": "default", "nodes": [
                { "key": "a", "value": true }, { "key": "c", "value": false }
            ]}]}),
        );
        assert_eq!((report.nodes_set, report.nodes_removed), (1, 1));
        let keys: Vec<String> = group_nodes(&svc, "default")
            .into_iter()
            .map(|n| n.key)
            .collect();
        assert_eq!(keys, ["a", "c"]);
        // Saving the same list again changes nothing.
        let again = run(
            &svc,
            json!({ "sessionId": "s", "changes": [{ "type": "group", "id": "default", "nodes": [
                { "key": "a", "value": true }, { "key": "c", "value": false }
            ]}]}),
        );
        assert!(again.is_empty(), "{again:?}");
    }

    #[test]
    fn a_shorter_temporary_node_replaces_a_longer_one() {
        let svc = service();
        let default = HolderRef::Group("default".to_owned());
        svc.set_node(
            &default,
            Node::permission("t", true).expiring_at(NOW + 7_200_000),
            TempMode::Replace,
        )
        .expect("t");
        let at = (NOW + 3_600_000) / 1000;
        run(
            &svc,
            json!({ "sessionId": "s", "changes": [{ "type": "group", "id": "default", "nodes": [
                { "key": "t", "value": true, "expiry": at }
            ]}]}),
        );
        assert_eq!(group_nodes(&svc, "default")[0].expiry_ms, Some(at * 1000));
    }

    #[test]
    fn unsupported_context_nodes_are_reported_not_applied() {
        let svc = service();
        let report = run(
            &svc,
            json!({ "sessionId": "s", "changes": [{ "type": "group", "id": "default", "nodes": [
                { "key": "x", "value": true, "context": { "dimension": "nether" } }
            ]}]}),
        );
        assert_eq!(report.warnings.len(), 1);
        assert!(group_nodes(&svc, "default").is_empty());
    }

    #[test]
    fn invalid_and_unknown_users_are_skipped_with_warnings() {
        let svc = service();
        let report = run(
            &svc,
            json!({ "sessionId": "s", "changes": [
                { "type": "user", "id": "not-a-uuid", "nodes": [] },
                { "type": "user", "id": "00000000-0000-0000-0000-000000000099", "nodes": [
                    { "key": "a", "value": true }] }
            ]}),
        );
        assert_eq!(report.warnings.len(), 2);
        assert!(report.warnings[0].contains("valid UUID"));
        assert!(report.warnings[1].contains("unknown user"));
        assert!(report.is_empty());
    }

    #[test]
    fn online_users_are_edited() {
        let svc = service();
        svc.player_joined(0xabc, "Steve", ContextSet::global())
            .expect("join");
        let report = run(
            &svc,
            json!({ "sessionId": "s", "changes": [{ "type": "user",
                "id": "00000000-0000-0000-0000-000000000abc",
                "nodes": [{ "key": "essentials.home", "value": true }] }]}),
        );
        assert_eq!((report.nodes_set, report.holders_changed), (1, 1));
        let nodes = svc.own_nodes(&HolderRef::User(0xabc)).expect("user");
        assert!(nodes.iter().any(|n| n.key == "essentials.home"));
    }

    #[test]
    fn cycles_are_refused_by_the_service() {
        let svc = service();
        svc.create_group("a").expect("a");
        svc.create_group("b").expect("b");
        let report = run(
            &svc,
            json!({ "sessionId": "s", "changes": [
                { "type": "group", "id": "a", "nodes": [{ "key": "group.b", "value": true }] },
                { "type": "group", "id": "b", "nodes": [{ "key": "group.a", "value": true }] }
            ]}),
        );
        assert_eq!(report.nodes_set, 1);
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    }

    #[test]
    fn tracks_are_created_and_reordered() {
        let svc = service();
        svc.create_group("vip").expect("vip");
        svc.create_group("mod").expect("mod");
        let doc = |groups: serde_json::Value| json!({ "sessionId": "s", "changes": [{ "type": "track", "id": "ranks", "groups": groups }]});
        let r = run(&svc, doc(json!(["default", "vip", "mod"])));
        assert_eq!(r.tracks_changed, 1);
        assert_eq!(
            svc.track("ranks").expect("track").groups,
            ["default", "vip", "mod"]
        );
        let r = run(&svc, doc(json!(["default", "mod", "ghost"])));
        assert_eq!(
            svc.track("ranks").expect("track").groups,
            ["default", "mod"]
        );
        assert_eq!(r.warnings.len(), 1);
    }

    #[test]
    fn deletions_work_and_the_default_group_is_refused() {
        let svc = service();
        svc.create_group("old").expect("old");
        svc.create_track("t").expect("t");
        svc.player_joined(7, "Gone", ContextSet::global())
            .expect("join");
        let report = run(
            &svc,
            json!({ "sessionId": "s",
                "userDeletions": ["00000000-0000-0000-0000-000000000007", "zzz"],
                "groupDeletions": ["old", "default", "missing"],
                "trackDeletions": ["t"] }),
        );
        assert_eq!(report.deleted, 3);
        assert!(svc.group("old").is_none());
        assert!(svc.group("default").is_some());
        assert!(svc.track("t").is_none());
        assert!(report.warnings.iter().any(|w| w.contains("default group")));
        assert_eq!(report.warnings.len(), 3, "{:?}", report.warnings);
    }
}
