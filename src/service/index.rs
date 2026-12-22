//! An in-memory index over all stored users, so that periodic work never reads every user file.
//!
//! For each user the index keeps a small record: name, primary group, the parent groups it
//! holds (with value and expiry) and the earliest expiry among its nodes. The service builds it
//! once, lazily, from storage and then updates it on every save, delete, import and rename it
//! performs itself. Reading user data again happens only for the users that are due.
//!
//! Trust model: the index assumes this service is the only writer of the user files between
//! two reloads. A file edited by hand or by another server instance is picked up by
//! `PermsService::reload` (which drops the index and rebuilds it on next use).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::model::{NodeKind, User};
use crate::storage::UserSummary;

/// One `group.<name>` node of a user.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ParentRef {
    group: String,
    value: bool,
    expiry_ms: Option<i64>,
}

/// What the index knows about one user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    name: String,
    primary_group: String,
    parents: Vec<ParentRef>,
    /// The earliest expiry among all nodes; `None` when no node is temporary.
    earliest_expiry_ms: Option<i64>,
}

impl Entry {
    pub(super) fn of(user: &User) -> Self {
        let parents = user
            .nodes
            .iter()
            .filter_map(|n| match n.kind() {
                NodeKind::Parent(p) => Some(ParentRef {
                    group: p.to_ascii_lowercase(),
                    value: n.value,
                    expiry_ms: n.expiry_ms,
                }),
                _ => None,
            })
            .collect();
        Self {
            name: user.name.clone(),
            primary_group: user.primary_group.clone(),
            parents,
            earliest_expiry_ms: user.nodes.iter().filter_map(|n| n.expiry_ms).min(),
        }
    }

    /// Primary group, or a granted parent that has not expired.
    fn is_member(&self, group: &str, now: i64) -> bool {
        self.primary_group == group
            || self
                .parents
                .iter()
                .any(|p| p.value && p.group == group && p.expiry_ms.is_none_or(|at| at > now))
    }

    /// Primary group or any `group.<name>` node, whatever its value or expiry.
    fn refers_to(&self, group: &str) -> bool {
        self.primary_group == group || self.parents.iter().any(|p| p.group == group)
    }
}

#[derive(Default)]
pub(super) struct UserIndex {
    entries: HashMap<u128, Entry>,
    /// `(earliest expiry, user)` of every user that has a temporary node.
    by_expiry: BTreeSet<(i64, u128)>,
    built: bool,
    building: bool,
    /// Users changed while the index was being built; their loaded copy is stale.
    touched: HashSet<u128>,
    /// Set when the index was dropped during a build: the build starts over.
    restart: bool,
    /// Users whose file could not be read during the build. While any exist the index is not
    /// a complete picture, so queries that must see every user fall back to reading storage.
    unreadable: HashSet<u128>,
}

impl UserIndex {
    pub(super) fn is_built(&self) -> bool {
        self.built
    }

    /// Built and covering every stored user (no file was unreadable during the build).
    pub(super) fn is_complete(&self) -> bool {
        self.built && self.unreadable.is_empty()
    }

    /// Records a user whose file could not be read during a build.
    pub(super) fn mark_unreadable(&mut self, uuid: u128) {
        if self.building && !self.touched.contains(&uuid) {
            self.unreadable.insert(uuid);
        }
    }

    /// Records the saved state of a user. Ignored while the index does not exist yet.
    pub(super) fn note(&mut self, user: &User) {
        if !self.built && !self.building {
            return;
        }
        if self.building {
            self.touched.insert(user.uuid);
        }
        self.unreadable.remove(&user.uuid);
        self.put(user.uuid, Entry::of(user));
    }

    /// Records that a user is gone from storage.
    pub(super) fn forget(&mut self, uuid: u128) {
        if !self.built && !self.building {
            return;
        }
        if self.building {
            self.touched.insert(uuid);
        }
        self.unreadable.remove(&uuid);
        self.remove(uuid);
    }

    /// Drops everything; the next use builds the index again from storage.
    pub(super) fn invalidate(&mut self) {
        self.entries.clear();
        self.by_expiry.clear();
        self.touched.clear();
        self.unreadable.clear();
        self.built = false;
        if self.building {
            self.restart = true;
        }
    }

    /// Replaces the index with exactly these users (after an import, no disk access).
    pub(super) fn replace_with<'a>(&mut self, users: impl Iterator<Item = &'a User>) {
        self.invalidate();
        self.restart = false;
        for user in users {
            self.put(user.uuid, Entry::of(user));
        }
        // A build that is still running is made moot: its later steps are ignored.
        self.building = false;
        self.built = true;
    }

    pub(super) fn begin_build(&mut self) {
        self.building = true;
        self.restart = false;
        self.touched.clear();
        self.unreadable.clear();
    }

    /// Adds a user read from storage during a build, unless it changed since.
    pub(super) fn add_loaded(&mut self, user: &User) {
        if self.building && !self.touched.contains(&user.uuid) {
            self.put(user.uuid, Entry::of(user));
        }
    }

    /// Ends a build; returns whether the index is now complete (`false`: start over).
    pub(super) fn finish_build(&mut self) -> bool {
        self.building = false;
        self.touched.clear();
        if self.restart {
            self.restart = false;
            return false;
        }
        self.built = true;
        true
    }

    /// Ends a failed build and leaves the index unbuilt.
    pub(super) fn abort_build(&mut self) {
        self.invalidate();
        self.building = false;
        self.restart = false;
    }

    pub(super) fn was_restarted(&self) -> bool {
        self.restart
    }

    /// Users that have a node whose expiry is at or before `now`, earliest first.
    pub(super) fn due(&self, now: i64) -> Vec<u128> {
        self.by_expiry
            .range(..=(now, u128::MAX))
            .map(|(_, uuid)| *uuid)
            .collect()
    }

    pub(super) fn members(&self, group: &str, now: i64) -> Vec<UserSummary> {
        self.summaries(|e| e.is_member(group, now))
    }

    pub(super) fn named(&self, name: &str) -> Vec<UserSummary> {
        self.summaries(|e| e.name.eq_ignore_ascii_case(name))
    }

    /// Users that reference the group as primary group or in any `group.<name>` node.
    pub(super) fn referring_to(&self, group: &str) -> Vec<u128> {
        let mut ids: Vec<u128> = self
            .entries
            .iter()
            .filter(|(_, e)| e.refers_to(group))
            .map(|(uuid, _)| *uuid)
            .collect();
        ids.sort_unstable();
        ids
    }

    fn summaries(&self, keep: impl Fn(&Entry) -> bool) -> Vec<UserSummary> {
        let mut list: Vec<UserSummary> = self
            .entries
            .iter()
            .filter(|(_, e)| keep(e))
            .map(|(uuid, e)| UserSummary {
                uuid: *uuid,
                name: e.name.clone(),
                primary_group: e.primary_group.clone(),
            })
            .collect();
        super::sort_summaries(&mut list);
        list
    }

    #[cfg(test)]
    pub(super) fn entry(&self, uuid: u128) -> Option<&Entry> {
        self.entries.get(&uuid)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn earliest(&self, uuid: u128) -> Option<i64> {
        self.entries.get(&uuid).and_then(|e| e.earliest_expiry_ms)
    }

    fn put(&mut self, uuid: u128, entry: Entry) {
        self.remove(uuid);
        if let Some(at) = entry.earliest_expiry_ms {
            self.by_expiry.insert((at, uuid));
        }
        self.entries.insert(uuid, entry);
    }

    fn remove(&mut self, uuid: u128) {
        if let Some(old) = self.entries.remove(&uuid)
            && let Some(at) = old.earliest_expiry_ms
        {
            self.by_expiry.remove(&(at, uuid));
        }
    }
}
