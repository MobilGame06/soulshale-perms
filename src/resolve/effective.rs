//! The effective permission set of one player: built once, queried many times.
//!
//! Rules:
//! * `build` takes the flattened nodes (priority order, earlier wins) and keeps only
//!   permission nodes (`NodeKind::Permission`), lower-cased.
//! * For the same key the earliest node wins (the list is already in priority order).
//! * `check(node)` answers `Some(true)`, `Some(false)` or `None` (no opinion):
//!   1. an exact entry always wins, whatever its position relative to wildcards;
//!   2. else the most specific covering wildcard (`a.b.*` before `a.*` before `*`);
//!   3. else `None`.
//! * A wildcard `a.b.*` also covers `a.b` itself.
//! * A query is lower-cased first. A query that is itself a wildcard (`a.b.*`) only matches
//!   an exact entry with the same key.
//! * A check does one exact lookup and at most one lookup per segment: no scanning.

use std::collections::HashMap;

use super::inheritance::ResolvedNode;
use crate::model::node::NodeKind;
use crate::model::wildcard::is_wildcard;

/// The namespace of the synthetic visibility nodes (`soulshale-perms.visible.<path>`).
pub const VISIBLE_PREFIX: &str = "soulshale-perms.visible.";

/// The prefix of the real nodes a visibility node stands for: `soulshale-perms.visible.user`
/// gives `soulshale-perms.user`. `None` when `node` is not a visibility node. Only this
/// branch allocates, so the hot path of ordinary nodes stays free of it.
pub fn visible_path(node: &str) -> Option<String> {
    let head = node.get(..VISIBLE_PREFIX.len())?;
    if !head.eq_ignore_ascii_case(VISIBLE_PREFIX) {
        return None;
    }
    let path = &node[VISIBLE_PREFIX.len()..];
    (!path.is_empty()).then(|| format!("soulshale-perms.{path}"))
}

#[derive(Clone, Debug, Default)]
pub struct EffectiveSet {
    pub(crate) entries: HashMap<String, bool>,
}

impl EffectiveSet {
    /// Builds the set from nodes in priority order.
    pub fn build(nodes: &[ResolvedNode]) -> Self {
        let mut entries = HashMap::new();
        for resolved in nodes {
            if let NodeKind::Permission(key) = resolved.node.kind() {
                entries
                    .entry(key.to_ascii_lowercase())
                    .or_insert(resolved.node.value);
            }
        }
        Self { entries }
    }

    /// The decision for a node, or `None` when nothing covers it.
    pub fn check(&self, node: &str) -> Option<bool> {
        if self.entries.is_empty() || node.is_empty() {
            return None;
        }
        let node = node.to_ascii_lowercase();
        if let Some(&value) = self.entries.get(&node) {
            return Some(value);
        }
        if is_wildcard(&node) {
            return None;
        }
        // Malformed nodes (empty segments) are only covered by the global wildcard.
        if node.split('.').any(str::is_empty) {
            return self.entries.get("*").copied();
        }
        // Walk from the node itself up to the root, probing `<prefix>.*` each time.
        let mut probe = String::with_capacity(node.len() + 2);
        let mut prefix = node.as_str();
        loop {
            probe.clear();
            probe.push_str(prefix);
            probe.push_str(".*");
            if let Some(&value) = self.entries.get(&probe) {
                return Some(value);
            }
            match prefix.rfind('.') {
                Some(index) => prefix = &prefix[..index],
                None => break,
            }
        }
        self.entries.get("*").copied()
    }

    /// Whether anything at or below `prefix` is allowed: the logic behind the synthetic
    /// visibility nodes (see [`visible_path`]).
    ///
    /// * `Some(true)`: an allowed entry exists whose key starts with `prefix.` (an exact node
    ///   or a wildcard below it), or the entry for `prefix` itself or a wildcard covering it
    ///   (`a.b.*`, `a.*`, `*`) allows it;
    /// * `Some(false)`: nothing allowed lies below it and the most specific entry that covers
    ///   `prefix` itself denies it;
    /// * `None`: no opinion, the registered default of the visibility node decides.
    pub fn any_allowed_under(&self, prefix: &str) -> Option<bool> {
        if self.entries.is_empty() || prefix.is_empty() {
            return None;
        }
        let prefix = prefix.to_ascii_lowercase();
        let below = {
            let mut s = String::with_capacity(prefix.len() + 1);
            s.push_str(&prefix);
            s.push('.');
            s
        };
        if self
            .entries
            .iter()
            .any(|(key, allowed)| *allowed && key.starts_with(&below))
        {
            return Some(true);
        }
        self.check(&prefix)
    }

    /// How many distinct permission keys the set holds.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::model::node::Node;

    fn resolved(key: &str, value: bool) -> ResolvedNode {
        ResolvedNode {
            node: Node::new(key, value),
            source: "user".to_owned(),
            depth: 0,
        }
    }

    fn set(entries: &[(&str, bool)]) -> EffectiveSet {
        let nodes: Vec<ResolvedNode> = entries.iter().map(|(k, v)| resolved(k, *v)).collect();
        EffectiveSet::build(&nodes)
    }

    #[test]
    fn exact_allow() {
        assert_eq!(set(&[("a.b", true)]).check("a.b"), Some(true));
    }

    #[test]
    fn exact_deny() {
        assert_eq!(set(&[("a.b", false)]).check("a.b"), Some(false));
    }

    #[test]
    fn unknown_node_has_no_opinion() {
        assert_eq!(set(&[("a.b", true)]).check("a.c"), None);
    }

    #[test]
    fn empty_set_has_no_opinion() {
        let empty = EffectiveSet::build(&[]);
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.check("a"), None);
        assert_eq!(empty.check("*"), None);
    }

    #[test]
    fn negation_wins_only_through_order() {
        assert_eq!(
            set(&[("a.b", false), ("a.b", true)]).check("a.b"),
            Some(false)
        );
        assert_eq!(
            set(&[("a.b", true), ("a.b", false)]).check("a.b"),
            Some(true)
        );
    }

    #[test]
    fn same_key_first_wins_and_counts_once() {
        let s = set(&[("a.b", true), ("a.b", false), ("A.B", false)]);
        assert_eq!(s.len(), 1);
        assert_eq!(s.check("a.b"), Some(true));
    }

    #[test]
    fn wildcard_covers_below() {
        let s = set(&[("a.*", true)]);
        assert_eq!(s.check("a.b"), Some(true));
        assert_eq!(s.check("a.b.c.d"), Some(true));
        assert_eq!(s.check("b.a"), None);
    }

    #[test]
    fn wildcard_covers_its_own_base() {
        assert_eq!(set(&[("a.b.*", true)]).check("a.b"), Some(true));
        assert_eq!(set(&[("a.b.*", true)]).check("a"), None);
    }

    #[test]
    fn does_not_match_a_shared_string_prefix() {
        assert_eq!(set(&[("a.b.*", true)]).check("a.bc"), None);
    }

    #[test]
    fn deeper_deny_beats_broader_allow() {
        let s = set(&[("a.*", true), ("a.b.*", false)]);
        assert_eq!(s.check("a.b.c"), Some(false));
        assert_eq!(s.check("a.b"), Some(false));
        assert_eq!(s.check("a.x"), Some(true));
    }

    #[test]
    fn deeper_allow_beats_broader_deny() {
        let s = set(&[("a.*", false), ("a.b.*", true)]);
        assert_eq!(s.check("a.b.c"), Some(true));
        assert_eq!(s.check("a.x"), Some(false));
    }

    #[test]
    fn specificity_ignores_source_order() {
        let s = set(&[("a.b.*", false), ("a.*", true)]);
        assert_eq!(s.check("a.b.c"), Some(false));
    }

    #[test]
    fn global_allow_with_specific_deny() {
        let s = set(&[("*", true), ("a.b", false)]);
        assert_eq!(s.check("a.b"), Some(false));
        assert_eq!(s.check("x.y"), Some(true));
    }

    #[test]
    fn global_wildcard_covers_everything() {
        let s = set(&[("*", true)]);
        assert_eq!(s.check("anything.at.all"), Some(true));
        assert_eq!(s.check("single"), Some(true));
    }

    #[test]
    fn global_deny() {
        assert_eq!(set(&[("*", false)]).check("a.b"), Some(false));
    }

    #[test]
    fn exact_beats_wildcard_regardless_of_order() {
        assert_eq!(
            set(&[("a.*", false), ("a.b", true)]).check("a.b"),
            Some(true)
        );
        assert_eq!(
            set(&[("a.b", true), ("a.*", false)]).check("a.b"),
            Some(true)
        );
    }

    #[test]
    fn query_is_case_insensitive() {
        let s = set(&[("a.b", true)]);
        assert_eq!(s.check("A.B"), Some(true));
        assert_eq!(set(&[("a.*", true)]).check("A.Bc"), Some(true));
    }

    #[test]
    fn stored_keys_are_lower_cased() {
        let s = set(&[("A.B", true), ("C.*", false)]);
        assert_eq!(s.check("a.b"), Some(true));
        assert_eq!(s.check("c.d"), Some(false));
    }

    #[test]
    fn non_permission_nodes_are_ignored() {
        let s = set(&[
            ("group.admin", true),
            ("prefix.10.&c", true),
            ("suffix.5.x", true),
            ("meta.rank.vip", true),
            ("weight.50", true),
            ("displayname.Admins", true),
        ]);
        assert!(s.is_empty());
        assert_eq!(s.check("group.admin"), None);
        assert_eq!(s.check("weight.50"), None);
    }

    #[test]
    fn permissions_survive_next_to_meta_nodes() {
        let s = set(&[("group.admin", true), ("a.b", true), ("weight.1", true)]);
        assert_eq!(s.len(), 1);
        assert_eq!(s.check("a.b"), Some(true));
    }

    #[test]
    fn wildcard_query_needs_an_exact_entry() {
        let s = set(&[("a.b.*", true), ("*", true)]);
        assert_eq!(s.check("a.b.*"), Some(true));
        assert_eq!(s.check("a.*"), None);
        assert_eq!(set(&[("a.b", true)]).check("a.*"), None);
    }

    #[test]
    fn global_wildcard_query_matches_only_exact() {
        assert_eq!(set(&[("a.*", true)]).check("*"), None);
        assert_eq!(set(&[("*", false)]).check("*"), Some(false));
    }

    #[test]
    fn empty_query_has_no_opinion() {
        assert_eq!(set(&[("*", true)]).check(""), None);
    }

    #[test]
    fn malformed_query_is_only_covered_globally() {
        let s = set(&[("a.*", true)]);
        assert_eq!(s.check("a..b"), None);
        assert_eq!(s.check("a."), None);
        assert_eq!(set(&[("*", true)]).check("a..b"), Some(true));
        assert_eq!(set(&[("*", true)]).check(".a"), Some(true));
    }

    #[test]
    fn nodes_from_different_sources_follow_list_order() {
        let mut nodes = vec![resolved("a.b", false), resolved("a.b", true)];
        nodes[0].source = "group:mod".to_owned();
        nodes[0].depth = 1;
        assert_eq!(EffectiveSet::build(&nodes).check("a.b"), Some(false));
    }

    #[test]
    fn len_counts_distinct_keys() {
        let s = set(&[("a", true), ("b", false), ("a", false), ("c.*", true)]);
        assert_eq!(s.len(), 3);
        assert!(!s.is_empty());
    }

    #[test]
    fn visible_allowed_entry_below() {
        let s = set(&[("p.user.permission.set", true)]);
        assert_eq!(s.any_allowed_under("p.user"), Some(true));
        assert_eq!(s.any_allowed_under("p.user.permission"), Some(true));
        assert_eq!(s.any_allowed_under("p.user.parent"), None);
        assert_eq!(s.any_allowed_under("p.track"), None);
    }

    #[test]
    fn visible_wildcard_below_counts() {
        let s = set(&[("p.user.permission.*", true)]);
        assert_eq!(s.any_allowed_under("p.user"), Some(true));
        assert_eq!(s.any_allowed_under("p.user.permission"), Some(true));
        assert_eq!(s.any_allowed_under("p.user.meta"), None);
    }

    #[test]
    fn visible_covering_wildcards_allow() {
        assert_eq!(
            set(&[("p.*", true)]).any_allowed_under("p.user.permission"),
            Some(true)
        );
        assert_eq!(
            set(&[("p.user.*", true)]).any_allowed_under("p.user"),
            Some(true)
        );
        assert_eq!(
            set(&[("p.user.*", true)]).any_allowed_under("p.track"),
            None
        );
        assert_eq!(set(&[("*", true)]).any_allowed_under("p.track"), Some(true));
    }

    #[test]
    fn visible_deny_wildcard_denies() {
        assert_eq!(
            set(&[("p.user.*", false)]).any_allowed_under("p.user"),
            Some(false)
        );
        assert_eq!(
            set(&[("p.user.*", false)]).any_allowed_under("p.user.meta"),
            Some(false)
        );
        assert_eq!(
            set(&[("*", false)]).any_allowed_under("p.track"),
            Some(false)
        );
    }

    #[test]
    fn visible_exact_allow_beats_denied_wildcard() {
        let s = set(&[("p.*", false), ("p.user.info", true)]);
        assert_eq!(s.any_allowed_under("p.user"), Some(true));
        assert_eq!(s.any_allowed_under("p.track"), Some(false));
    }

    #[test]
    fn visible_denied_entries_below_do_not_count() {
        let s = set(&[("p.user.info", false)]);
        assert_eq!(s.any_allowed_under("p.user"), None);
        let s = set(&[("*", true), ("p.user.info", false)]);
        assert_eq!(s.any_allowed_under("p.user"), Some(true));
    }

    #[test]
    fn visible_most_specific_wildcard_decides() {
        let s = set(&[("*", true), ("p.*", false)]);
        assert_eq!(s.any_allowed_under("p.user"), Some(false));
        assert_eq!(s.any_allowed_under("other"), Some(true));
    }

    #[test]
    fn visible_ignores_string_prefix_siblings() {
        let s = set(&[("p.username.x", true)]);
        assert_eq!(s.any_allowed_under("p.user"), None);
    }

    #[test]
    fn visible_no_opinion_for_empty_inputs() {
        assert_eq!(EffectiveSet::default().any_allowed_under("p.user"), None);
        assert_eq!(set(&[("*", true)]).any_allowed_under(""), None);
    }

    #[test]
    fn visible_query_is_case_insensitive() {
        let s = set(&[("P.User.Info", true)]);
        assert_eq!(s.any_allowed_under("p.USER"), Some(true));
    }

    #[test]
    fn visible_path_maps_synthetic_nodes() {
        assert_eq!(
            visible_path("soulshale-perms.visible.user.permission").as_deref(),
            Some("soulshale-perms.user.permission")
        );
        assert_eq!(
            visible_path("Soulshale-Perms.Visible.track").as_deref(),
            Some("soulshale-perms.track")
        );
        assert_eq!(visible_path("soulshale-perms.visible."), None);
        assert_eq!(visible_path("soulshale-perms.user.info"), None);
        assert_eq!(visible_path("minecraft.command.op"), None);
        assert_eq!(visible_path("short"), None);
    }

    #[test]
    fn many_checks_on_a_large_set_are_fast() {
        let mut nodes: Vec<ResolvedNode> = (0..20_000)
            .map(|i| {
                resolved(
                    &format!("plugin{}.module{}.action{}", i % 50, i % 400, i),
                    i % 3 != 0,
                )
            })
            .collect();
        nodes.push(resolved("plugin7.*", false));
        nodes.push(resolved("*", true));
        let set = EffectiveSet::build(&nodes);
        assert!(set.len() > 20_000);

        let start = Instant::now();
        let mut decided = 0usize;
        for i in 0..100_000usize {
            let query = if i % 2 == 0 {
                format!("plugin{}.module{}.action{}", i % 50, i % 400, i % 20_000)
            } else {
                format!("other{}.deep.node.path", i % 97)
            };
            if set.check(&query).is_some() {
                decided += 1;
            }
        }
        let elapsed = start.elapsed();
        // The global wildcard decides every query.
        assert_eq!(decided, 100_000);
        assert!(elapsed.as_secs_f64() < 2.0, "took {elapsed:?}");
    }
}
