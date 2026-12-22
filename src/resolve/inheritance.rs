//! Inheritance: which nodes a user or group ends up with, in priority order.
//!
//! Rules:
//! * `flatten` walks the holder's own nodes first, then its parents. Parents come from
//!   `group.<name>` nodes with `value == true` that apply in `ctx` and have not expired.
//!   Negated parent nodes are ignored. Unknown parent names are skipped.
//! * Parents of one holder are visited by group weight, highest first, then by name.
//! * A group is visited once, at its first (highest priority) place: later references
//!   are skipped, which also makes cycles harmless.
//! * Expired nodes and nodes whose context does not apply are dropped.
//! * `depth` is 0 for the holder, 1 for its parents, and so on; `source` is `user` for the
//!   holder's own nodes (the caller names it) or `group:<name>`.
//! * Parent nodes are ordinary nodes and are emitted too, so callers can display them.
//! * Each group's nodes follow right after the group is visited (depth-first), so a
//!   high-weight parent and all of its ancestors precede a lower-weight sibling.
//! * `would_cycle(groups, child, parent)` is true when making `parent` a parent of `child`
//!   would put `child` among its own ancestors (including `child == parent`). It follows
//!   every `value == true` parent link, whatever its expiry or context, because a cycle is
//!   a structural problem. Names compare case-insensitively.
//!
//! The walk is iterative, so very deep group chains cannot overflow the stack.

use std::collections::{HashMap, HashSet};

use crate::model::{ContextSet, Group, Node, NodeKind};

/// A node with where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedNode {
    pub node: Node,
    /// `user`, or `group:<name>`.
    pub source: String,
    pub depth: usize,
}

/// Groups by lower-case name.
pub type GroupIndex = HashMap<String, Group>;

/// All nodes that apply, in priority order (earlier beats later).
pub fn flatten(
    own: &[Node],
    own_source: &str,
    groups: &GroupIndex,
    ctx: &ContextSet,
    now_ms: i64,
) -> Vec<ResolvedNode> {
    let mut out = Vec::new();
    emit(&mut out, own, own_source, 0, ctx, now_ms);

    let mut visited: HashSet<String> = HashSet::new();
    // Names still to visit with their depth; the top of the stack is visited next.
    let mut stack: Vec<(String, usize)> = Vec::new();
    push_parents(&mut stack, own, groups, ctx, now_ms, 1);

    while let Some((name, depth)) = stack.pop() {
        let Some(group) = groups.get(&name) else {
            continue;
        };
        if !visited.insert(name.clone()) {
            continue;
        }
        let source = format!("group:{name}");
        emit(&mut out, &group.nodes, &source, depth, ctx, now_ms);
        push_parents(&mut stack, &group.nodes, groups, ctx, now_ms, depth + 1);
    }
    out
}

/// Whether adding `parent` as a parent of `child` would create a cycle.
pub fn would_cycle(groups: &GroupIndex, child: &str, parent: &str) -> bool {
    let child = child.to_ascii_lowercase();
    let parent = parent.to_ascii_lowercase();
    if child == parent {
        return true;
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack = vec![parent];
    while let Some(name) = stack.pop() {
        if name == child {
            return true;
        }
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(group) = groups.get(&name) {
            for node in group.nodes.iter().filter(|n| n.value) {
                if let NodeKind::Parent(next) = node.kind() {
                    stack.push(next.to_ascii_lowercase());
                }
            }
        }
    }
    false
}

/// Whether a node counts here: not expired and its context applies.
fn is_active(node: &Node, ctx: &ContextSet, now_ms: i64) -> bool {
    !node.is_expired(now_ms) && node.context.applies_in(ctx)
}

/// Appends the active nodes of one holder.
fn emit(
    out: &mut Vec<ResolvedNode>,
    nodes: &[Node],
    source: &str,
    depth: usize,
    ctx: &ContextSet,
    now_ms: i64,
) {
    out.extend(
        nodes
            .iter()
            .filter(|n| is_active(n, ctx, now_ms))
            .map(|node| ResolvedNode {
                node: node.clone(),
                source: source.to_owned(),
                depth,
            }),
    );
}

/// Pushes the known, active parents of `nodes` so the best one is popped first:
/// highest weight, then name ascending.
fn push_parents(
    stack: &mut Vec<(String, usize)>,
    nodes: &[Node],
    groups: &GroupIndex,
    ctx: &ContextSet,
    now_ms: i64,
    depth: usize,
) {
    let mut parents: Vec<(i32, String)> = nodes
        .iter()
        .filter(|n| n.value && is_active(n, ctx, now_ms))
        .filter_map(|n| match n.kind() {
            NodeKind::Parent(name) => Some(name.to_ascii_lowercase()),
            _ => None,
        })
        .filter_map(|name| groups.get(&name).map(|g| (g.weight(), name)))
        .collect();
    parents.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    parents.dedup_by(|a, b| a.1 == b.1);
    stack.extend(parents.into_iter().rev().map(|(_, name)| (name, depth)));
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000;

    fn group(name: &str, weight: i32, nodes: Vec<Node>) -> Group {
        let mut g = Group::new(name);
        if weight != 0 {
            g.nodes.push(Node::weight(weight));
        }
        g.nodes.extend(nodes);
        g
    }

    fn index(list: Vec<Group>) -> GroupIndex {
        list.into_iter().map(|g| (g.name.clone(), g)).collect()
    }

    fn keys(resolved: &[ResolvedNode]) -> Vec<&str> {
        resolved.iter().map(|r| r.node.key.as_str()).collect()
    }

    fn run(own: &[Node], groups: &GroupIndex) -> Vec<ResolvedNode> {
        flatten(own, "user", groups, &ContextSet::global(), NOW)
    }

    fn world(name: &str) -> ContextSet {
        ContextSet {
            world: Some(name.into()),
            ..Default::default()
        }
    }

    #[test]
    fn own_nodes_come_first_in_given_order() {
        let groups = index(vec![group("a", 0, vec![Node::permission("g.perm", true)])]);
        let own = [
            Node::permission("z", true),
            Node::parent("a"),
            Node::permission("b", false),
        ];
        let out = run(&own, &groups);
        assert_eq!(keys(&out), ["z", "group.a", "b", "g.perm"]);
        assert!(out[..3].iter().all(|r| r.depth == 0 && r.source == "user"));
    }

    #[test]
    fn parents_ordered_by_weight_desc_then_name() {
        let groups = index(vec![
            group("low", 1, vec![Node::permission("low", true)]),
            group("beta", 5, vec![Node::permission("beta", true)]),
            group("alpha", 5, vec![Node::permission("alpha", true)]),
            group("top", 9, vec![Node::permission("top", true)]),
        ]);
        let own = [
            Node::parent("low"),
            Node::parent("beta"),
            Node::parent("alpha"),
            Node::parent("top"),
        ];
        let out = run(&own, &groups);
        let perms: Vec<&str> = keys(&out)
            .into_iter()
            .filter(|k| !k.starts_with("group.") && !k.starts_with("weight."))
            .collect();
        assert_eq!(perms, ["top", "alpha", "beta", "low"]);
    }

    #[test]
    fn depth_first_keeps_ancestors_before_lower_sibling() {
        let groups = index(vec![
            group("high", 10, vec![Node::parent("grand")]),
            group("grand", 0, vec![Node::permission("grand.p", true)]),
            group("low", 1, vec![Node::permission("low.p", true)]),
        ]);
        let own = [Node::parent("low"), Node::parent("high")];
        let out = run(&own, &groups);
        let sources: Vec<(&str, usize)> = out
            .iter()
            .filter(|r| r.node.key.ends_with(".p"))
            .map(|r| (r.source.as_str(), r.depth))
            .collect();
        assert_eq!(sources, [("group:grand", 2), ("group:low", 1)]);
    }

    #[test]
    fn depth_and_source_labels() {
        let groups = index(vec![
            group(
                "a",
                0,
                vec![Node::parent("b"), Node::permission("pa", true)],
            ),
            group("b", 0, vec![Node::permission("pb", true)]),
        ]);
        let out = flatten(
            &[Node::parent("a")],
            "user:steve",
            &groups,
            &ContextSet::global(),
            NOW,
        );
        assert_eq!(out[0].source, "user:steve");
        assert_eq!(out[0].depth, 0);
        let pa = out.iter().find(|r| r.node.key == "pa").unwrap();
        assert_eq!((pa.source.as_str(), pa.depth), ("group:a", 1));
        let pb = out.iter().find(|r| r.node.key == "pb").unwrap();
        assert_eq!((pb.source.as_str(), pb.depth), ("group:b", 2));
    }

    #[test]
    fn diamond_visits_shared_ancestor_once_at_first_place() {
        let groups = index(vec![
            group("b", 10, vec![Node::parent("d")]),
            group("c", 5, vec![Node::parent("d")]),
            group("d", 0, vec![Node::permission("d.p", true)]),
        ]);
        let out = run(&[Node::parent("c"), Node::parent("b")], &groups);
        let order: Vec<&str> = out
            .iter()
            .filter(|r| r.source != "user")
            .map(|r| r.source.as_str())
            .collect();
        let firsts: Vec<&str> = order.iter().copied().fold(Vec::new(), |mut acc, s| {
            if !acc.contains(&s) {
                acc.push(s);
            }
            acc
        });
        assert_eq!(firsts, ["group:b", "group:d", "group:c"]);
        assert_eq!(out.iter().filter(|r| r.node.key == "d.p").count(), 1);
    }

    #[test]
    fn direct_cycle_terminates() {
        let groups = index(vec![
            group(
                "a",
                0,
                vec![Node::parent("b"), Node::permission("pa", true)],
            ),
            group(
                "b",
                0,
                vec![Node::parent("a"), Node::permission("pb", true)],
            ),
        ]);
        let out = run(&[Node::parent("a")], &groups);
        assert_eq!(out.iter().filter(|r| r.node.key == "pa").count(), 1);
        assert_eq!(out.iter().filter(|r| r.node.key == "pb").count(), 1);
    }

    #[test]
    fn indirect_cycle_terminates() {
        let groups = index(vec![
            group("a", 0, vec![Node::parent("b")]),
            group("b", 0, vec![Node::parent("c")]),
            group(
                "c",
                0,
                vec![Node::parent("a"), Node::permission("pc", true)],
            ),
        ]);
        let out = run(&[Node::parent("a")], &groups);
        assert_eq!(out.iter().filter(|r| r.node.key == "pc").count(), 1);
        assert_eq!(out.len(), 1 + 3 + 1);
    }

    #[test]
    fn self_parent_is_harmless() {
        let groups = index(vec![group(
            "a",
            0,
            vec![Node::parent("a"), Node::permission("pa", true)],
        )]);
        let out = run(&[Node::parent("a")], &groups);
        assert_eq!(out.iter().filter(|r| r.node.key == "pa").count(), 1);
    }

    #[test]
    fn negated_parent_is_ignored() {
        let groups = index(vec![group("a", 0, vec![Node::permission("pa", true)])]);
        let own = [Node::new("group.a", false)];
        let out = run(&own, &groups);
        assert_eq!(keys(&out), ["group.a"]);
    }

    #[test]
    fn expired_parent_is_ignored() {
        let groups = index(vec![group("a", 0, vec![Node::permission("pa", true)])]);
        let own = [Node::parent("a").expiring_at(NOW)];
        assert!(run(&own, &groups).is_empty());
        let later = [Node::parent("a").expiring_at(NOW + 1)];
        assert_eq!(run(&later, &groups).len(), 2);
    }

    #[test]
    fn context_limited_parent_applies_only_in_context() {
        let groups = index(vec![group("a", 0, vec![Node::permission("pa", true)])]);
        let own = [Node::parent("a").in_context(world("nether"))];
        assert!(run(&own, &groups).is_empty());
        let out = flatten(&own, "user", &groups, &world("Nether"), NOW);
        assert_eq!(keys(&out), ["group.a", "pa"]);
    }

    #[test]
    fn unknown_parent_is_skipped() {
        let groups = index(vec![group("a", 0, vec![Node::permission("pa", true)])]);
        let own = [Node::parent("ghost"), Node::parent("a")];
        let out = run(&own, &groups);
        assert_eq!(keys(&out), ["group.ghost", "group.a", "pa"]);
    }

    #[test]
    fn expired_own_node_is_skipped() {
        let own = [
            Node::permission("old", true).expiring_at(NOW - 1),
            Node::permission("new", true),
        ];
        assert_eq!(keys(&run(&own, &GroupIndex::new())), ["new"]);
    }

    #[test]
    fn group_nodes_are_filtered_by_expiry_and_context() {
        let groups = index(vec![group(
            "a",
            0,
            vec![
                Node::permission("gone", true).expiring_at(NOW),
                Node::permission("elsewhere", true).in_context(world("x")),
                Node::permission("kept", true),
            ],
        )]);
        let out = run(&[Node::parent("a")], &groups);
        assert_eq!(keys(&out), ["group.a", "kept"]);
    }

    #[test]
    fn parent_names_are_case_insensitive_in_nodes() {
        let groups = index(vec![group("vip", 0, vec![Node::permission("pv", true)])]);
        let own = [Node::new("group.VIP", true)];
        let out = run(&own, &groups);
        assert_eq!(keys(&out), ["group.VIP", "pv"]);
        assert_eq!(out[1].source, "group:vip");
    }

    #[test]
    fn duplicate_parent_nodes_visit_once() {
        let groups = index(vec![group("a", 0, vec![Node::permission("pa", true)])]);
        let own = [Node::parent("a"), Node::parent("a").in_context(world("w"))];
        let out = flatten(&own, "user", &groups, &world("w"), NOW);
        assert_eq!(out.iter().filter(|r| r.node.key == "pa").count(), 1);
    }

    #[test]
    fn would_cycle_self() {
        assert!(would_cycle(&GroupIndex::new(), "a", "A"));
    }

    #[test]
    fn would_cycle_direct_and_indirect() {
        let groups = index(vec![
            group("a", 0, vec![Node::parent("b")]),
            group("b", 0, vec![Node::parent("c")]),
            group("c", 0, vec![]),
        ]);
        // c -> a would close a -> b -> c -> a.
        assert!(would_cycle(&groups, "c", "a"));
        assert!(would_cycle(&groups, "B", "A"));
        assert!(!would_cycle(&groups, "a", "c"));
        assert!(!would_cycle(&groups, "x", "a"));
    }

    #[test]
    fn would_cycle_ignores_negated_links_but_not_expiry_or_context() {
        let groups = index(vec![
            group(
                "a",
                0,
                vec![Node::parent("b").expiring_at(1).in_context(world("w"))],
            ),
            group("b", 0, vec![]),
        ]);
        assert!(would_cycle(&groups, "b", "a"));
        let negated = index(vec![
            group("a", 0, vec![Node::new("group.b", false)]),
            group("b", 0, vec![]),
        ]);
        assert!(!would_cycle(&negated, "b", "a"));
    }

    #[test]
    fn would_cycle_terminates_on_existing_cycle() {
        let groups = index(vec![
            group("a", 0, vec![Node::parent("b")]),
            group("b", 0, vec![Node::parent("a")]),
        ]);
        assert!(!would_cycle(&groups, "z", "a"));
    }

    #[test]
    fn long_chain_does_not_overflow() {
        let n = 500;
        let list: Vec<Group> = (0..n)
            .map(|i| {
                let mut nodes = vec![Node::permission(&format!("p{i}"), true)];
                if i + 1 < n {
                    nodes.push(Node::parent(&format!("g{}", i + 1)));
                }
                group(&format!("g{i}"), 0, nodes)
            })
            .collect();
        let groups = index(list);
        let out = run(&[Node::parent("g0")], &groups);
        let last = out.iter().find(|r| r.node.key == "p499").unwrap();
        assert_eq!(last.depth, 500);
        assert!(would_cycle(&groups, "g499", "g0"));
        assert!(!would_cycle(&groups, "g0", "g499"));
    }
}
