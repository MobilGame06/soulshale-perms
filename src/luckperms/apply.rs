//! Applying what the LuckPerms editor saved.
//!
//! Every change goes through [`PermsService`], so validation, cycle detection and persistence
//! stay in one place. For each holder the saved node list is compared with the nodes the
//! holder has now and only the difference is written. Whatever cannot be applied is reported
//! as a warning; nothing is dropped silently.
//!
//! Decisions for the cases the editor never produces but a hand-made document can:
//!
//! * order: groups are created first, then the nodes of all holders (removals of every holder
//!   before the sets, so no step sees a cycle the final state does not have), then tracks,
//!   then deletions;
//! * a holder listed twice: the last entry wins (the earlier one is reported);
//! * a group, user or track that is saved and deleted in the same response is deleted; its
//!   changes are skipped, and so are `group.<x>` nodes that point to a deleted group;
//! * group and track ids must already be valid names (`a-z`, `0-9`, `_`, `-`, 64 characters at
//!   most, no upper case): others are reported and not created, changed or deleted;
//! * user ids must be UUIDs (32 hex digits, dashes optional);
//! * a node whose expiry has already passed is not added (the service refuses it and the
//!   refusal is reported; an existing node the editor saved with a past expiry is removed);
//! * a node with a storage error rolls the whole holder back to what it held before; if even
//!   that fails, the holder is reported as partly applied. Other errors (unknown group, cycle,
//!   invalid key) skip only that node.

use std::collections::{HashMap, HashSet};

use super::LpError;
use super::payload::{Change, EditedNode, HolderType, Response};
use crate::error::{PermsError, Violation};
use crate::model::{ContextSet, Node, NodeKind};
use crate::service::{Actor, HolderRef, PermsService, SetOutcome, TempMode, parse_uuid};
use crate::storage::json::valid_name;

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

/// What the response deletes, in the forms the changes are compared with.
#[derive(Default)]
struct Deleted {
    groups: HashSet<String>,
    users: HashSet<u128>,
    tracks: HashSet<String>,
}

impl Deleted {
    fn of(response: &Response) -> Self {
        Self {
            groups: response.group_deletions.iter().cloned().collect(),
            users: response
                .user_deletions
                .iter()
                .filter_map(|id| strict_uuid(id))
                .collect(),
            tracks: response.track_deletions.iter().cloned().collect(),
        }
    }
}

/// A UUID of 32 hex digits with optional dashes and nothing else (the service's parser also
/// takes a leading `+`).
fn strict_uuid(text: &str) -> Option<u128> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return None;
    }
    parse_uuid(text).ok()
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

type EntryKey = (String, ContextSet);

fn entry_key(node: &Node) -> EntryKey {
    (node.key.clone(), node.context.clone())
}

fn diff(current: &[Node], edited: &[EditedNode]) -> Diff {
    // The last saved node of an entry wins; the order of first appearance is kept.
    let mut desired: Vec<Node> = Vec::new();
    let mut at: HashMap<EntryKey, usize> = HashMap::new();
    for e in edited {
        let node = normalized(e.node.clone());
        match at.get(&entry_key(&node)) {
            Some(&i) => desired[i] = node,
            None => {
                at.insert(entry_key(&node), desired.len());
                desired.push(node);
            }
        }
    }
    let mut now: HashMap<EntryKey, Vec<&Node>> = HashMap::new();
    for cur in current {
        now.entry(entry_key(cur)).or_default().push(cur);
    }
    let mut out = Diff::default();
    for cur in current {
        match at.get(&entry_key(cur)).map(|&i| &desired[i]) {
            None => out.remove.push(cur.clone()),
            // A temporary node is only ever replaced by a later one, so a changed temporary
            // node is removed first.
            Some(d) if !same_content(cur, d) && cur.is_temporary() => out.remove.push(cur.clone()),
            Some(_) => {}
        }
    }
    for d in desired {
        let present = now
            .get(&entry_key(&d))
            .is_some_and(|nodes| nodes.iter().any(|c| same_content(c, &d)));
        if !present {
            out.set.push(d);
        }
    }
    out
}

/// A holder with its saved nodes, ready to apply.
struct Planned {
    holder: HolderRef,
    label: String,
    /// What the holder held before, for the roll back.
    before: Vec<Node>,
    diff: Diff,
}

/// Drops `group.<x>` nodes that point to a group the response deletes.
fn without_deleted_parents(
    nodes: &[EditedNode],
    deleted: &Deleted,
    label: &str,
    report: &mut Report,
) -> Vec<EditedNode> {
    nodes
        .iter()
        .filter(|e| match e.node.kind() {
            NodeKind::Parent(p) if deleted.groups.contains(&p.to_ascii_lowercase()) => {
                report.warnings.push(format!(
                    "{label}: {} left out, that group is deleted in the same response",
                    e.node.key
                ));
                false
            }
            _ => true,
        })
        .cloned()
        .collect()
}

fn plan_holders(
    service: &PermsService,
    response: &Response,
    deleted: &Deleted,
    report: &mut Report,
) -> Vec<Planned> {
    let mut planned: Vec<Planned> = Vec::new();
    for change in &response.changes {
        let Change::Holder { kind, id, nodes } = change else {
            continue;
        };
        let (holder, label) = match kind {
            HolderType::Group => {
                if !valid_name(id) {
                    report.warnings.push(format!(
                        "group {id:?}: not a valid group name (a-z, 0-9, _ and - only), skipped"
                    ));
                    continue;
                }
                if deleted.groups.contains(id) {
                    report.warnings.push(format!(
                        "group {id}: saved and deleted in the same response, the deletion wins"
                    ));
                    continue;
                }
                (HolderRef::Group(id.clone()), format!("group {id}"))
            }
            HolderType::User => match strict_uuid(id) {
                Some(uuid) if deleted.users.contains(&uuid) => {
                    report.warnings.push(format!(
                        "user {id}: saved and deleted in the same response, the deletion wins"
                    ));
                    continue;
                }
                Some(uuid) => (HolderRef::User(uuid), format!("user {id}")),
                None => {
                    report
                        .warnings
                        .push(format!("user {id:?}: not a valid UUID, skipped"));
                    continue;
                }
            },
        };
        let nodes = without_deleted_parents(nodes, deleted, &label, report);
        let current = match service.own_nodes(&holder) {
            Ok(current) => current,
            Err(PermsError::NotFound(_)) if *kind == HolderType::User => {
                report.warnings.push(format!(
                    "{label}: unknown user (not online and not stored), skipped"
                ));
                continue;
            }
            Err(e) => {
                report.warnings.push(format!("{label}: {e}"));
                continue;
            }
        };
        let entry = Planned {
            diff: diff(&current, &nodes),
            before: current,
            holder,
            label,
        };
        match planned.iter().position(|p| p.holder == entry.holder) {
            Some(i) => {
                report.warnings.push(format!(
                    "{}: listed twice, the last entry is used",
                    entry.label
                ));
                planned[i] = entry;
            }
            None => planned.push(entry),
        }
    }
    planned
}

/// Creates the groups the editor made and our service does not have yet.
fn create_groups(
    service: &PermsService,
    response: &Response,
    deleted: &Deleted,
    report: &mut Report,
) {
    for change in &response.changes {
        let Change::Holder {
            kind: HolderType::Group,
            id,
            ..
        } = change
        else {
            continue;
        };
        // Invalid and deleted ids are reported when the holders are planned.
        if !valid_name(id) || deleted.groups.contains(id) || service.group(id).is_some() {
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

/// What one holder got so far.
#[derive(Default)]
struct Progress {
    removed: usize,
    set: usize,
    /// A storage error happened: nothing more is written, the holder is rolled back.
    failed: bool,
}

/// Puts a holder back to what it held before.
fn roll_back(service: &PermsService, p: &Planned) -> Result<(), PermsError> {
    service.clear_nodes(&p.holder, None, false)?;
    // Parents last: their targets may need the other nodes of the holder to be there.
    let (parents, others): (Vec<&Node>, Vec<&Node>) = p
        .before
        .iter()
        .partition(|n| matches!(n.kind(), NodeKind::Parent(_)));
    for node in others.into_iter().chain(parents) {
        match service.set_node(&p.holder, node.clone(), TempMode::Replace) {
            // A node that expired in the meantime is not worth restoring.
            Err(PermsError::Invalid(_)) | Ok(_) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Passes a violation of `limit_grants` on (it aborts the batch); other errors are warnings.
fn refused(e: &PermsError) -> Result<(), Violation> {
    match e {
        PermsError::Limit(v) => Err(v.clone()),
        _ => Ok(()),
    }
}

fn apply_holders(
    service: &PermsService,
    actor: &Actor,
    planned: &[Planned],
    report: &mut Report,
) -> Result<(), Violation> {
    let mut progress: Vec<Progress> = planned.iter().map(|_| Progress::default()).collect();
    // Removals first for every holder, so that no step of the sets can see a cycle that the
    // final state does not have.
    for (p, pr) in planned.iter().zip(&mut progress) {
        for node in &p.diff.remove {
            if pr.failed {
                break;
            }
            match service.unset_node_as(actor, &p.holder, &node.key, &node.context, false) {
                Ok(true) => pr.removed += 1,
                Ok(false) => {}
                Err(e) => {
                    refused(&e)?;
                    pr.failed = matches!(e, PermsError::Storage(_));
                    report
                        .warnings
                        .push(format!("{}: removing {}: {e}", p.label, node.key));
                }
            }
        }
    }
    for (p, pr) in planned.iter().zip(&mut progress) {
        for node in &p.diff.set {
            if pr.failed {
                break;
            }
            match service.set_node_as(actor, &p.holder, node.clone(), TempMode::Replace) {
                Ok(SetOutcome::Added | SetOutcome::Replaced | SetOutcome::Extended(_)) => {
                    pr.set += 1;
                }
                Ok(SetOutcome::Unchanged | SetOutcome::Denied) => {}
                Err(e) => {
                    refused(&e)?;
                    pr.failed = matches!(e, PermsError::Storage(_));
                    report
                        .warnings
                        .push(format!("{}: setting {}: {e}", p.label, node.key));
                }
            }
        }
    }
    for (p, pr) in planned.iter().zip(&progress) {
        let mut keep = true;
        if pr.failed {
            match roll_back(service, p) {
                Ok(()) => {
                    keep = false;
                    report.warnings.push(format!(
                        "{}: a storage error stopped it, its changes were rolled back",
                        p.label
                    ));
                }
                Err(e) => report.warnings.push(format!(
                    "{}: a storage error stopped it and the roll back failed ({e}): \
                     the holder is only partly applied, check it",
                    p.label
                )),
            }
        }
        if keep {
            report.nodes_removed += pr.removed;
            report.nodes_set += pr.set;
            report.holders_changed += usize::from(pr.removed + pr.set > 0);
        }
    }
    Ok(())
}

fn apply_track(
    service: &PermsService,
    id: &str,
    groups: &[String],
    deleted: &Deleted,
    report: &mut Report,
) {
    if !valid_name(id) {
        report.warnings.push(format!(
            "track {id:?}: not a valid track name (a-z, 0-9, _ and - only), skipped"
        ));
        return;
    }
    if deleted.tracks.contains(id) {
        report.warnings.push(format!(
            "track {id}: saved and deleted in the same response, the deletion wins"
        ));
        return;
    }
    let name = id.to_owned();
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
        if deleted.groups.contains(&group) {
            report.warnings.push(format!(
                "track {name}: group {group} is deleted in the same response, left out"
            ));
        } else if service.group(&group).is_none() {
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

fn apply_deletions(
    service: &PermsService,
    actor: &Actor,
    response: &Response,
    report: &mut Report,
) -> Result<(), Violation> {
    for id in &response.user_deletions {
        match strict_uuid(id) {
            Some(uuid) => match service.delete_user_as(actor, uuid) {
                Ok(()) => report.deleted += 1,
                Err(e) => {
                    refused(&e)?;
                    report
                        .warnings
                        .push(format!("user {id}: not deleted ({e})"));
                }
            },
            None => report
                .warnings
                .push(format!("user {id:?}: not a valid UUID, not deleted")),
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
        if !valid_name(id) {
            report
                .warnings
                .push(format!("group {id:?}: not a valid group name, not deleted"));
            continue;
        }
        match service.delete_group_as(actor, id) {
            Ok(()) => report.deleted += 1,
            Err(e) => {
                refused(&e)?;
                report
                    .warnings
                    .push(format!("group {id}: not deleted ({e})"));
            }
        }
    }
    for id in &response.track_deletions {
        if !valid_name(id) {
            report
                .warnings
                .push(format!("track {id:?}: not a valid track name, not deleted"));
            continue;
        }
        match service.delete_track(id) {
            Ok(()) => report.deleted += 1,
            Err(e) => report
                .warnings
                .push(format!("track {id}: not deleted ({e})")),
        }
    }
    Ok(())
}

/// Applies a converted response to the service.
pub fn apply(service: &PermsService, response: &Response) -> Report {
    // The system is never limited, so there is no violation to report.
    apply_as(service, &Actor::System, response).unwrap_or_default()
}

/// Checks a whole batch for `actor` on a copy of the data: `Ok` when every change passes the
/// limits of `security.limit_grants`, the first violation otherwise. Nothing real changes.
pub fn check_batch(
    service: &PermsService,
    response: &Response,
    actor: &Actor,
) -> Result<(), LpError> {
    let scratch = service
        .scratch_copy()
        .map_err(|e| LpError::Check(e.to_string()))?;
    match apply_as(&scratch, actor, response) {
        Ok(_) => Ok(()),
        Err(violation) => Err(LpError::Limit(violation)),
    }
}

/// [`apply`] on behalf of an actor. The first change that breaks a limit of
/// `security.limit_grants` stops it with that violation; the caller then discards the data
/// (the batch is checked on a copy first, see [`check_batch`]).
pub fn apply_as(
    service: &PermsService,
    actor: &Actor,
    response: &Response,
) -> Result<Report, Violation> {
    let mut report = Report {
        warnings: response.warnings.clone(),
        ..Report::default()
    };
    let mut deleted = Deleted::of(response);
    // The default group is never deleted, so its changes stay.
    deleted
        .groups
        .remove(&service.settings().default_group.to_ascii_lowercase());
    create_groups(service, response, &deleted, &mut report);
    let planned = plan_holders(service, response, &deleted, &mut report);
    apply_holders(service, actor, &planned, &mut report)?;
    for change in &response.changes {
        if let Change::Track { id, groups } = change {
            apply_track(service, id, groups, &deleted, &mut report);
        }
    }
    apply_deletions(service, actor, response, &mut report)?;
    Ok(report)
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
                limit_grants: false,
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
