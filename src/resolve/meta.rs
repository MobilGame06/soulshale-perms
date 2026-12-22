//! Prefix, suffix and meta values.
//!
//! Contract (implemented by task T1.4):
//! * only nodes with `value == true` count (a negated prefix hides nothing by itself, it is
//!   ignored);
//! * `prefix` and `suffix`: the node with the highest weight wins; on equal weight the
//!   earlier node in the list (higher priority) wins; no node gives `None`;
//! * `meta_value(key)`: the first node of that meta key wins (list order = priority);
//!   keys compare lower-case; no node gives `None`;
//! * `all_meta` returns every key once with its winning value, sorted by key.

use super::inheritance::ResolvedNode;

pub fn prefix(_nodes: &[ResolvedNode]) -> Option<String> {
    todo!("T1.4")
}

pub fn suffix(_nodes: &[ResolvedNode]) -> Option<String> {
    todo!("T1.4")
}

pub fn meta_value(_nodes: &[ResolvedNode], _key: &str) -> Option<String> {
    todo!("T1.4")
}

pub fn all_meta(_nodes: &[ResolvedNode]) -> Vec<(String, String)> {
    todo!("T1.4")
}
