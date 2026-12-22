//! Inheritance: which nodes a user or group ends up with, in priority order.
//!
//! Contract (implemented by task T1.3):
//! * `flatten` walks the holder's own nodes first, then its parents. Parents come from
//!   `group.<name>` nodes with `value == true` that apply in `ctx` and have not expired.
//!   Negated parent nodes are ignored. Unknown parent names are skipped.
//! * Parents of one holder are visited by group weight, highest first, then by name.
//! * A group is visited once, at its first (highest priority) place: later references
//!   are skipped, which also makes cycles harmless.
//! * Expired nodes and nodes whose context does not apply are dropped.
//! * `depth` is 0 for the holder, 1 for its parents, and so on; `source` is `user` for the
//!   holder's own nodes (the caller names it) or `group:<name>`.
//! * `would_cycle(groups, child, parent)` is true when making `parent` a parent of `child`
//!   would put `child` among its own ancestors (including `child == parent`).

use std::collections::HashMap;

use crate::model::{ContextSet, Group, Node};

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
    _own: &[Node],
    _own_source: &str,
    _groups: &GroupIndex,
    _ctx: &ContextSet,
    _now_ms: i64,
) -> Vec<ResolvedNode> {
    todo!("T1.3")
}

/// Whether adding `parent` as a parent of `child` would create a cycle.
pub fn would_cycle(_groups: &GroupIndex, _child: &str, _parent: &str) -> bool {
    todo!("T1.3")
}
