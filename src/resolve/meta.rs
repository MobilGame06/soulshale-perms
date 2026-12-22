//! Prefix, suffix and meta values.
//!
//! Rules:
//! * only nodes with `value == true` count (a negated prefix hides nothing by itself, it is
//!   ignored);
//! * `prefix` and `suffix`: the node with the highest weight wins; on equal weight the
//!   earlier node in the list (higher priority) wins; no node gives `None`;
//! * `meta_value(key)`: the first node of that meta key wins (list order = priority);
//!   keys compare lower-case; no node gives `None`;
//! * `all_meta` returns every key once with its winning value, sorted by key.

use std::collections::BTreeMap;

use super::inheritance::ResolvedNode;
use crate::model::NodeKind;

/// The text of the prefix with the highest weight, or `None` when there is none.
pub fn prefix(nodes: &[ResolvedNode]) -> Option<String> {
    highest_weight(nodes, |kind| match kind {
        NodeKind::Prefix { weight, text } => Some((weight, text)),
        _ => None,
    })
}

/// The text of the suffix with the highest weight, or `None` when there is none.
pub fn suffix(nodes: &[ResolvedNode]) -> Option<String> {
    highest_weight(nodes, |kind| match kind {
        NodeKind::Suffix { weight, text } => Some((weight, text)),
        _ => None,
    })
}

/// The value of the first granted meta node whose key equals `key` (ignoring case).
pub fn meta_value(nodes: &[ResolvedNode], key: &str) -> Option<String> {
    granted(nodes).find_map(|resolved| match resolved.node.kind() {
        NodeKind::Meta { key: name, value } if name.eq_ignore_ascii_case(key) => {
            Some(value.to_string())
        }
        _ => None,
    })
}

/// Every meta key once, lower-cased, with its winning (first) value, sorted by key.
pub fn all_meta(nodes: &[ResolvedNode]) -> Vec<(String, String)> {
    let mut winners: BTreeMap<String, String> = BTreeMap::new();
    for resolved in granted(nodes) {
        if let NodeKind::Meta { key, value } = resolved.node.kind() {
            winners
                .entry(key.to_ascii_lowercase())
                .or_insert_with(|| value.to_string());
        }
    }
    winners.into_iter().collect()
}

/// Only the nodes that count: those with `value == true`, in priority order.
fn granted(nodes: &[ResolvedNode]) -> impl Iterator<Item = &ResolvedNode> {
    nodes.iter().filter(|resolved| resolved.node.value)
}

/// The text of the granted node that `pick` extracts with the highest weight.
///
/// On equal weight the earlier node keeps its place, so only a strictly higher weight
/// replaces the current winner.
fn highest_weight<'a>(
    nodes: &'a [ResolvedNode],
    pick: impl Fn(NodeKind<'a>) -> Option<(i32, &'a str)>,
) -> Option<String> {
    let mut best: Option<(i32, &str)> = None;
    for resolved in granted(nodes) {
        if let Some((weight, text)) = pick(resolved.node.kind())
            && best.is_none_or(|(best_weight, _)| weight > best_weight)
        {
            best = Some((weight, text));
        }
    }
    best.map(|(_, text)| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Node;

    fn resolved(node: Node) -> ResolvedNode {
        ResolvedNode {
            node,
            source: "user".to_string(),
            depth: 0,
        }
    }

    fn negated(mut node: Node) -> ResolvedNode {
        node.value = false;
        resolved(node)
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn no_nodes_means_no_prefix_or_suffix() {
        assert_eq!(prefix(&[]), None);
        assert_eq!(suffix(&[]), None);
    }

    #[test]
    fn highest_prefix_weight_wins() {
        let nodes = [
            resolved(Node::prefix(1, "low")),
            resolved(Node::prefix(10, "high")),
            resolved(Node::prefix(5, "mid")),
        ];
        assert_eq!(prefix(&nodes), Some("high".to_string()));
    }

    #[test]
    fn highest_suffix_weight_wins() {
        let nodes = [
            resolved(Node::suffix(2, "two")),
            resolved(Node::suffix(7, "seven")),
            resolved(Node::suffix(-3, "minus")),
        ];
        assert_eq!(suffix(&nodes), Some("seven".to_string()));
    }

    #[test]
    fn equal_prefix_weight_earlier_node_wins() {
        let nodes = [
            resolved(Node::prefix(4, "first")),
            resolved(Node::prefix(4, "second")),
        ];
        assert_eq!(prefix(&nodes), Some("first".to_string()));
    }

    #[test]
    fn equal_suffix_weight_earlier_node_wins() {
        let nodes = [
            resolved(Node::suffix(0, "a")),
            resolved(Node::suffix(0, "b")),
        ];
        assert_eq!(suffix(&nodes), Some("a".to_string()));
    }

    #[test]
    fn negative_weights_are_compared_numerically() {
        let nodes = [
            resolved(Node::prefix(-5, "x")),
            resolved(Node::prefix(-10, "y")),
        ];
        assert_eq!(prefix(&nodes), Some("x".to_string()));
        let nodes = [
            resolved(Node::prefix(-10, "y")),
            resolved(Node::prefix(0, "zero")),
        ];
        assert_eq!(prefix(&nodes), Some("zero".to_string()));
    }

    #[test]
    fn negated_prefix_is_ignored_even_with_higher_weight() {
        let nodes = [
            negated(Node::prefix(100, "hidden")),
            resolved(Node::prefix(1, "shown")),
        ];
        assert_eq!(prefix(&nodes), Some("shown".to_string()));
    }

    #[test]
    fn only_negated_prefixes_give_none() {
        let nodes = [negated(Node::prefix(3, "gone"))];
        assert_eq!(prefix(&nodes), None);
    }

    #[test]
    fn negated_suffix_is_ignored() {
        let nodes = [
            negated(Node::suffix(9, "hidden")),
            resolved(Node::suffix(1, "shown")),
        ];
        assert_eq!(suffix(&nodes), Some("shown".to_string()));
        assert_eq!(suffix(&[negated(Node::suffix(9, "hidden"))]), None);
    }

    #[test]
    fn prefix_and_suffix_do_not_see_each_other() {
        let nodes = [
            resolved(Node::suffix(50, "end")),
            resolved(Node::prefix(1, "start")),
        ];
        assert_eq!(prefix(&nodes), Some("start".to_string()));
        assert_eq!(suffix(&nodes), Some("end".to_string()));
        assert_eq!(prefix(&[resolved(Node::suffix(1, "end"))]), None);
    }

    #[test]
    fn other_kinds_are_not_prefixes() {
        let nodes = [
            resolved(Node::permission("prefix.x.y", true)),
            resolved(Node::meta("rank", "vip")),
            resolved(Node::weight(100)),
        ];
        assert_eq!(prefix(&nodes), None);
        assert_eq!(suffix(&nodes), None);
    }

    #[test]
    fn prefix_text_may_contain_dots() {
        let nodes = [resolved(Node::prefix(1, "[a.b] "))];
        assert_eq!(prefix(&nodes), Some("[a.b] ".to_string()));
    }

    #[test]
    fn meta_value_first_node_wins() {
        let nodes = [
            resolved(Node::meta("rank", "vip")),
            resolved(Node::meta("rank", "admin")),
        ];
        assert_eq!(meta_value(&nodes, "rank"), Some("vip".to_string()));
    }

    #[test]
    fn meta_key_compares_ignoring_case() {
        let nodes = [resolved(Node::meta("Rank", "x"))];
        assert_eq!(meta_value(&nodes, "rank"), Some("x".to_string()));
        assert_eq!(meta_value(&nodes, "RANK"), Some("x".to_string()));
    }

    #[test]
    fn meta_value_keeps_dots_after_the_first_separator() {
        let nodes = [resolved(Node::new("meta.url.a.b", true))];
        assert_eq!(meta_value(&nodes, "url"), Some("a.b".to_string()));
        assert_eq!(meta_value(&nodes, "url.a"), None);
    }

    #[test]
    fn meta_value_missing_key_gives_none() {
        let nodes = [resolved(Node::meta("rank", "vip"))];
        assert_eq!(meta_value(&nodes, "prefix"), None);
        assert_eq!(meta_value(&[], "rank"), None);
    }

    #[test]
    fn negated_meta_is_ignored_for_lookup() {
        let nodes = [
            negated(Node::meta("rank", "old")),
            resolved(Node::meta("rank", "new")),
        ];
        assert_eq!(meta_value(&nodes, "rank"), Some("new".to_string()));
        assert_eq!(
            meta_value(&[negated(Node::meta("rank", "old"))], "rank"),
            None
        );
    }

    #[test]
    fn meta_lookup_skips_other_kinds() {
        let nodes = [
            resolved(Node::prefix(1, "rank")),
            resolved(Node::permission("rank.fake", true)),
            resolved(Node::meta("rank", "real")),
        ];
        assert_eq!(meta_value(&nodes, "rank"), Some("real".to_string()));
    }

    #[test]
    fn all_meta_of_nothing_is_empty() {
        assert!(all_meta(&[]).is_empty());
        let nodes = [resolved(Node::prefix(1, "p")), resolved(Node::weight(5))];
        assert!(all_meta(&nodes).is_empty());
    }

    #[test]
    fn all_meta_is_sorted_by_lower_case_key() {
        let nodes = [
            resolved(Node::meta("Zone", "z")),
            resolved(Node::meta("alpha", "a")),
            resolved(Node::meta("Beta", "b")),
        ];
        assert_eq!(
            all_meta(&nodes),
            pairs(&[("alpha", "a"), ("beta", "b"), ("zone", "z")])
        );
    }

    #[test]
    fn all_meta_keeps_the_first_value_per_key() {
        let nodes = [
            resolved(Node::meta("rank", "vip")),
            resolved(Node::meta("RANK", "admin")),
            resolved(Node::meta("rank", "owner")),
        ];
        assert_eq!(all_meta(&nodes), pairs(&[("rank", "vip")]));
    }

    #[test]
    fn all_meta_skips_negated_nodes() {
        let nodes = [
            negated(Node::meta("rank", "x")),
            resolved(Node::meta("zone", "eu")),
        ];
        assert_eq!(all_meta(&nodes), pairs(&[("zone", "eu")]));
        assert!(all_meta(&[negated(Node::meta("rank", "x"))]).is_empty());
    }

    #[test]
    fn all_meta_ignores_mixed_kinds() {
        let nodes = [
            resolved(Node::permission("some.perm", true)),
            resolved(Node::prefix(3, "&c[Admin] ")),
            resolved(Node::meta("url", "a.b")),
            resolved(Node::suffix(1, "!")),
            resolved(Node::meta("color", "red")),
            resolved(Node::parent("default")),
        ];
        assert_eq!(all_meta(&nodes), pairs(&[("color", "red"), ("url", "a.b")]));
    }

    #[test]
    fn mixed_list_resolves_each_kind_independently() {
        let nodes = [
            resolved(Node::permission("a.b", true)),
            resolved(Node::prefix(2, "[P] ")),
            resolved(Node::meta("rank", "staff")),
            resolved(Node::suffix(4, " <3")),
            resolved(Node::prefix(9, "[Top] ")),
            resolved(Node::display_name("Staff")),
        ];
        assert_eq!(prefix(&nodes), Some("[Top] ".to_string()));
        assert_eq!(suffix(&nodes), Some(" <3".to_string()));
        assert_eq!(meta_value(&nodes, "RANK"), Some("staff".to_string()));
        assert_eq!(all_meta(&nodes), pairs(&[("rank", "staff")]));
    }
}
