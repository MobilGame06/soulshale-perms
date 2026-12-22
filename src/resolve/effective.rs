//! The effective permission set of one player: built once, queried many times.
//!
//! Contract (implemented by task T1.2):
//! * `build` takes the flattened nodes (priority order, earlier wins) and keeps only
//!   permission nodes (`NodeKind::Permission`), lower-cased.
//! * For the same key the earliest node wins (the list is already in priority order).
//! * `check(node)` answers `Some(true)`, `Some(false)` or `None` (no opinion):
//!   1. an exact entry wins;
//!   2. else the most specific covering wildcard (`a.b.*` before `a.*` before `*`);
//!   3. else `None`.
//! * A wildcard `a.b.*` also covers `a.b` itself.
//! * A query is lower-cased first. A query that is itself a wildcard (`a.b.*`) only matches
//!   an exact entry with the same key.
//! * A check does one exact lookup and at most one lookup per segment: no scanning.

use std::collections::HashMap;

use super::inheritance::ResolvedNode;

#[derive(Clone, Debug, Default)]
pub struct EffectiveSet {
    pub(crate) entries: HashMap<String, bool>,
}

impl EffectiveSet {
    /// Builds the set from nodes in priority order.
    pub fn build(_nodes: &[ResolvedNode]) -> Self {
        todo!("T1.2")
    }

    /// The decision for a node, or `None` when nothing covers it.
    pub fn check(&self, _node: &str) -> Option<bool> {
        todo!("T1.2")
    }

    /// How many distinct permission keys the set holds.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
