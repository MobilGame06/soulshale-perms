//! The permission service: the single owner of all mutable permission state.
//!
//! Everything else (commands, the LuckPerms editor, the permission provider, the API for other
//! plugins) talks to [`PermsService`]. It loads data through a [`Storage`], keeps groups and
//! online users in memory, rebuilds a player's [`PlayerView`] whenever something that affects
//! it changes, and saves every change right away.
//!
//! # Rules (tests use `MemoryStorage` and a fake clock)
//!
//! * Names (groups, tracks) are lower-case `[a-z0-9_-]{1,64}`; arguments are lower-cased by the
//!   service, invalid names are `PermsError::Invalid`.
//! * Methods never panic and never leave half-written state: a failed save rolls the change back
//!   in memory and returns the storage error.
//! * Locks are never held while calling a change listener, the clock or the storage's slow
//!   paths more than needed; listeners run after the state lock is released.
//! * [`PermsService::check`] is the hot path: it takes a read lock, one hash lookup for the
//!   player's view and `EffectiveSet::check`; no allocation beyond lower-casing, no I/O.
//! * The `default_group` always exists (created at start when missing, cannot be deleted) and
//!   every user inherits from it implicitly, without a stored `group.default` node.
//! * A user's `primary_group` is shown first in `PlayerView::groups`; it is changed by
//!   `set_primary_group`, promote and demote. Unknown groups are `NotFound`.
//!   `set_primary_group` also makes the user a member (adds the `group.<name>` node when the
//!   user holds none), so the primary group is always one the user inherits from. A primary
//!   group that no longer exists shows as the default group in the view.
//! * Temporary nodes use wall-clock milliseconds from the injected clock.
//!   `TempMode::Accumulate` adds the new duration to an existing temporary entry,
//!   `Replace` replaces an existing temporary entry only when the new expiry is later,
//!   `Deny` refuses to change an existing temporary entry. A permanent entry with the same key
//!   and context is replaced by a temporary one only with `Replace`/`Accumulate` (the
//!   permanent entry is kept when the mode is `Deny`).
//! * `on_change` listeners get a [`Change`] after every mutation that can alter an online
//!   player's view (`Change::Everyone` for group edits and imports).
//!
//! # Implementation notes
//!
//! * All mutations run under one write lock, including the save, so a failed save leaves the
//!   in-memory state untouched (edits are made on a copy that is committed after the save).
//!   Mutations that touch many holders (rename, delete) write them one by one and undo the
//!   writes already made when one fails.
//! * Expired nodes stop applying when a view is rebuilt; the periodic
//!   [`PermsService::sweep_expired`] removes them and rebuilds the views of the affected
//!   players, so an expired node may stay effective until the next sweep.
//! * A permanent node set with `set_node` ignores the [`TempMode`]: it replaces whatever entry
//!   with the same key and context exists.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::error::{PermsError, PermsResult, Violation};
use crate::model::wildcard::{covering_wildcards, is_wildcard};
use crate::model::{ContextSet, Group, HasNodes, Node, NodeKind, Track, User};
use crate::resolve::effective::{EffectiveSet, visible_path};
use crate::resolve::inheritance::{GroupIndex, ResolvedNode, flatten, would_cycle};
use crate::resolve::meta;
use crate::storage::json::valid_name;
use crate::storage::{Bundle, ItemKind, Storage, UserSummary};

use self::index::UserIndex;

mod index;

/// A group or a user, as the target of an edit.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HolderRef {
    Group(String),
    User(u128),
}

/// What to do when a temporary entry already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TempMode {
    Accumulate,
    Replace,
    Deny,
}

/// What `set_node` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetOutcome {
    Added,
    Replaced,
    /// A temporary entry got longer (accumulate); carries the new expiry.
    Extended(i64),
    /// Nothing changed (same entry, same value, same expiry).
    Unchanged,
    /// `TempMode::Deny` refused the change.
    Denied,
}

/// What a mutation touched, for listeners.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    User(u128),
    Group(String),
    Everyone,
}

/// What promote and demote did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    /// The user moved from one group to another on the track.
    To { from: Option<String>, to: String },
    /// The user is already at the end of the track.
    AtEnd,
}

/// Everything the hot paths need about one online player, rebuilt on change.
#[derive(Clone, Debug)]
pub struct PlayerView {
    pub uuid: u128,
    pub name: String,
    pub context: ContextSet,
    pub set: EffectiveSet,
    /// Groups the player is in, primary first, then by priority (weight).
    pub groups: Vec<String>,
    pub primary_group: String,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub meta: Vec<(String, String)>,
}

/// Where a permission answer came from, for `check` and `verbose` output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Explanation {
    pub node: String,
    /// `None` when nothing covers the node.
    pub result: Option<bool>,
    /// The key that decided (an exact key or the covering wildcard).
    pub matched_key: Option<String>,
    /// `user` or `group:<name>`.
    pub source: Option<String>,
}

/// One recorded permission check, for `/perms verbose`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerboseEntry {
    pub at_ms: i64,
    pub uuid: u128,
    pub node: String,
    pub result: Option<bool>,
}

/// Settings the service needs.
#[derive(Clone, Debug)]
pub struct ServiceSettings {
    /// This server's name as a context.
    pub server: String,
    pub default_group: String,
    /// `security.limit_grants`: players may only grant what they hold and only edit groups and
    /// users below their own weight (see [`Actor`]). Off by default.
    pub limit_grants: bool,
}

/// Who makes a change. Only [`Actor::Player`] is ever limited by `limit_grants`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Actor {
    /// The console, command blocks and anything else that is not a player.
    Console,
    /// A player, by UUID.
    Player(u128),
    /// The plugin itself: join, the expiry sweep, the API for other plugins, rollbacks.
    System,
}

/// The mutating methods of [`PermsService`] on behalf of one [`Actor`]. Every method has the
/// signature of the one of the same name on the service; the limits of `limit_grants` are
/// checked under the service's write lock, before anything is changed or saved. Everything
/// else (reading, creating groups and tracks) is reached through `Deref`.
#[derive(Clone, Copy)]
pub struct Acting<'a> {
    svc: &'a PermsService,
    actor: Actor,
}

impl std::ops::Deref for Acting<'_> {
    type Target = PermsService;
    fn deref(&self) -> &PermsService {
        self.svc
    }
}

impl Acting<'_> {
    pub fn set_node(
        &self,
        holder: &HolderRef,
        node: Node,
        mode: TempMode,
    ) -> PermsResult<SetOutcome> {
        self.svc.set_node_as(&self.actor, holder, node, mode)
    }

    pub fn unset_node(
        &self,
        holder: &HolderRef,
        key: &str,
        context: &ContextSet,
        temporary_only: bool,
    ) -> PermsResult<bool> {
        self.svc
            .unset_node_as(&self.actor, holder, key, context, temporary_only)
    }

    pub fn clear_nodes(
        &self,
        holder: &HolderRef,
        context: Option<&ContextSet>,
        keep_parents: bool,
    ) -> PermsResult<usize> {
        self.svc
            .clear_nodes_as(&self.actor, holder, context, keep_parents)
    }

    pub fn add_parent(
        &self,
        holder: &HolderRef,
        group: &str,
        context: ContextSet,
        expiry_ms: Option<i64>,
        mode: TempMode,
    ) -> PermsResult<SetOutcome> {
        self.svc
            .add_parent_as(&self.actor, holder, group, context, expiry_ms, mode)
    }

    pub fn remove_parent(
        &self,
        holder: &HolderRef,
        group: &str,
        context: &ContextSet,
        temporary_only: bool,
    ) -> PermsResult<bool> {
        self.svc
            .remove_parent_as(&self.actor, holder, group, context, temporary_only)
    }

    pub fn set_parent(
        &self,
        holder: &HolderRef,
        group: &str,
        context: &ContextSet,
    ) -> PermsResult<()> {
        self.svc.set_parent_as(&self.actor, holder, group, context)
    }

    pub fn set_primary_group(&self, uuid: u128, group: &str) -> PermsResult<()> {
        self.svc.set_primary_group_as(&self.actor, uuid, group)
    }

    pub fn delete_group(&self, name: &str) -> PermsResult<()> {
        self.svc.delete_group_as(&self.actor, name)
    }

    pub fn rename_group(&self, from: &str, to: &str) -> PermsResult<()> {
        self.svc.rename_group_as(&self.actor, from, to)
    }

    pub fn set_weight(&self, group: &str, weight: i32) -> PermsResult<()> {
        self.svc.set_weight_as(&self.actor, group, weight)
    }

    pub fn set_display_name(&self, group: &str, name: Option<&str>) -> PermsResult<()> {
        self.svc.set_display_name_as(&self.actor, group, name)
    }

    pub fn promote(&self, uuid: u128, track: &str) -> PermsResult<Moved> {
        self.svc.promote_as(&self.actor, uuid, track)
    }

    pub fn demote(&self, uuid: u128, track: &str) -> PermsResult<Moved> {
        self.svc.demote_as(&self.actor, uuid, track)
    }

    pub fn clear_user(&self, uuid: u128) -> PermsResult<()> {
        self.svc.clear_user_as(&self.actor, uuid)
    }

    pub fn delete_user(&self, uuid: u128) -> PermsResult<()> {
        self.svc.delete_user_as(&self.actor, uuid)
    }

    pub fn import(&self, bundle: &Bundle) -> PermsResult<()> {
        self.svc.import_as(&self.actor, bundle)
    }
}

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type Listener = Box<dyn Fn(&Change) + Send + Sync>;

type SharedListener = Arc<dyn Fn(&Change) + Send + Sync>;

/// How many checks the verbose buffer keeps.
const VERBOSE_CAP: usize = 1000;
/// The longest node key `set_node` accepts.
const MAX_KEY_LEN: usize = 256;
/// The longest group display name.
const MAX_DISPLAY_NAME_LEN: usize = 64;

/// A user that is online: the cached stored user and its current view.
struct OnlineUser {
    user: User,
    view: Arc<PlayerView>,
}

/// All mutable data, behind one lock.
struct State {
    groups: GroupIndex,
    tracks: BTreeMap<String, Track>,
    online: HashMap<u128, OnlineUser>,
}

/// The verbose buffer and its filter.
#[derive(Default)]
struct VerboseLog {
    only: Option<u128>,
    entries: VecDeque<VerboseEntry>,
}

/// A copy of a holder that an edit works on; committed after the save succeeded.
enum Edited {
    Group(Group),
    User(User),
}

impl Edited {
    fn nodes_mut(&mut self) -> &mut Vec<Node> {
        match self {
            Self::Group(g) => &mut g.nodes,
            Self::User(u) => &mut u.nodes,
        }
    }
}

/// Ordering and retry state of the file writes of one user; see [`PermsService::user_slots`].
#[derive(Default)]
struct UserSlot {
    /// The newest user value that was staged by a deferred write and is not yet known to be
    /// on disk (still waiting, or the write failed): offline loads and the next join use it
    /// instead of the older file.
    pending: Mutex<Option<(u64, User)>>,
    /// The sequence number of the newest write that reached the storage. The mutex is also
    /// the write mutex of this user: the storage call runs with it held, never with the
    /// state lock held for deferred writes.
    last: Mutex<u64>,
}

/// What to do with a user file.
#[derive(Clone, Copy)]
enum UserOp<'a> {
    Save(&'a User),
    Delete,
}

/// The most warnings the service keeps until they are drained.
const MAX_WARNINGS: usize = 200;

/// Groups and tracks as loaded, with everything worth telling the operator.
struct Loaded {
    groups: GroupIndex,
    tracks: BTreeMap<String, Track>,
    warnings: Vec<String>,
}

/// One storage write of a multi-holder mutation, with the value to restore on failure.
enum Write {
    Group {
        name: String,
        old: Option<Group>,
        new: Option<Group>,
    },
    Track {
        name: String,
        old: Option<Track>,
        new: Option<Track>,
    },
    User {
        uuid: u128,
        old: Option<User>,
        new: Option<User>,
    },
}

pub struct PermsService {
    storage: Arc<dyn Storage>,
    settings: ServiceSettings,
    clock: Clock,
    state: RwLock<State>,
    listeners: Mutex<Vec<SharedListener>>,
    verbose_on: AtomicBool,
    verbose: Mutex<VerboseLog>,
    /// Small per-user records so periodic work does not read every user file; see
    /// [`index`]. Lock order: `state`, then `index` (never the other way round).
    index: Mutex<UserIndex>,
    /// Serializes index builds so that two callers do not both read every file.
    build_lock: Mutex<()>,
    /// Problems met while building the index (unreadable or corrupt user files).
    index_warnings: Mutex<Vec<String>>,
    /// Storage problems (corrupt files set aside, failed deferred writes) until
    /// [`PermsService::take_warnings`] drains them.
    warnings: Mutex<Vec<String>>,
    /// Per-user write ordering. Sequence numbers are handed out while the state lock is held,
    /// so they follow the order of the in-memory changes; the file write happens in sequence
    /// order per user and an older value never overwrites a newer one. Only the short map lock
    /// is global; the IO runs under the user's own mutex.
    user_slots: Mutex<HashMap<u128, Arc<UserSlot>>>,
    write_seq: AtomicU64,
}

impl PermsService {
    /// Loads groups and tracks, creates the default group when missing.
    pub fn new(
        storage: Arc<dyn Storage>,
        settings: ServiceSettings,
        clock: Clock,
    ) -> PermsResult<Self> {
        let settings = ServiceSettings {
            server: settings.server,
            default_group: norm_name("default group", &settings.default_group)?,
            limit_grants: settings.limit_grants,
        };
        let Loaded {
            groups,
            tracks,
            warnings,
        } = load_groups_and_tracks(storage.as_ref(), &settings.default_group, None)?;
        Ok(Self {
            storage,
            settings,
            clock,
            state: RwLock::new(State {
                groups,
                tracks,
                online: HashMap::new(),
            }),
            listeners: Mutex::new(Vec::new()),
            verbose_on: AtomicBool::new(false),
            verbose: Mutex::new(VerboseLog::default()),
            index: Mutex::new(UserIndex::default()),
            build_lock: Mutex::new(()),
            index_warnings: Mutex::new(Vec::new()),
            warnings: Mutex::new(warnings),
            user_slots: Mutex::new(HashMap::new()),
            write_seq: AtomicU64::new(0),
        })
    }

    pub fn settings(&self) -> ServiceSettings {
        self.settings.clone()
    }

    /// Registers a listener that is called after mutations.
    pub fn on_change(&self, listener: Listener) {
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::from(listener));
    }

    // --- online players -------------------------------------------------------------------

    /// A player joined: loads or creates its user (updating the stored name), builds its view.
    ///
    /// The state is updated and the view built under the state lock; the user file is written
    /// after the lock is released (see [`UserSlot`]). A failed write is reported through
    /// [`Self::take_warnings`], the player is online regardless, and the value is kept as
    /// pending so the next change or join of that user writes it again.
    pub fn player_joined(&self, uuid: u128, name: &str, context: ContextSet) -> PermsResult<()> {
        let ctx = self.view_context(&context);
        let staged = self.mutate(|st| {
            let now = self.now();
            let default = &self.settings.default_group;
            let (mut user, mut dirty) = match self.pending_user(uuid) {
                // An earlier write has not (successfully) reached the disk: write it again.
                Some(user) => (user, true),
                None => match self.storage.load_user(uuid)? {
                    Some(user) => (user, false),
                    None => (User::new(uuid, name, default), true),
                },
            };
            if !name.is_empty() && user.name != name {
                user.name = name.to_owned();
                dirty = true;
            }
            if !st.groups.contains_key(&user.primary_group) {
                user.primary_group = default.clone();
                dirty = true;
            }
            if user.remove_expired(now) > 0 {
                dirty = true;
            }
            let staged = dirty.then(|| (self.stage_user_write(&user), user.clone()));
            self.idx().note(&user);
            let view = Arc::new(build_view(&st.groups, default, &user, ctx, now));
            st.online.insert(uuid, OnlineUser { user, view });
            Ok((staged, vec![Change::User(uuid)]))
        })?;
        if let Some((seq, user)) = staged {
            // Failure is already recorded as a warning inside.
            let _ = self.write_user_seq(uuid, seq, UserOp::Save(&user), true);
        }
        Ok(())
    }

    /// A player left: drops its view and cached user.
    pub fn player_left(&self, uuid: u128) {
        self.write().online.remove(&uuid);
    }

    /// The player's world or game mode changed: rebuilds the view for the new context.
    pub fn set_context(&self, uuid: u128, context: ContextSet) {
        let ctx = self.view_context(&context);
        let now = self.now();
        let changed = {
            let mut st = self.write();
            let State { groups, online, .. } = &mut *st;
            match online.get_mut(&uuid) {
                Some(o) => {
                    o.view = Arc::new(build_view(
                        groups,
                        &self.settings.default_group,
                        &o.user,
                        ctx,
                        now,
                    ));
                    true
                }
                None => false,
            }
        };
        if changed {
            self.notify(&[Change::User(uuid)]);
        }
    }

    pub fn view(&self, uuid: u128) -> Option<Arc<PlayerView>> {
        self.read().online.get(&uuid).map(|o| Arc::clone(&o.view))
    }

    pub fn online_uuids(&self) -> Vec<u128> {
        let mut ids: Vec<u128> = self.read().online.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    // --- checks ---------------------------------------------------------------------------

    /// The hot path: the player's decision for a node, `None` for unknown players and nodes
    /// nothing covers. Records the check when verbose logging is on.
    ///
    /// Synthetic visibility nodes (`soulshale-perms.visible.<path>`) are answered from what the
    /// player may do below `<path>` and are not recorded.
    pub fn check(&self, uuid: u128, node: &str) -> Option<bool> {
        if let Some(prefix) = visible_path(node) {
            let st = self.read();
            return st.online.get(&uuid)?.view.set.any_allowed_under(&prefix);
        }
        let result = {
            let st = self.read();
            st.online.get(&uuid)?.view.set.check(node)
        };
        if self.verbose_on.load(Ordering::Acquire) {
            self.record(uuid, node, result);
        }
        result
    }

    /// Explains a check for any holder (also offline users and groups) in a context.
    pub fn explain(
        &self,
        holder: &HolderRef,
        node: &str,
        context: &ContextSet,
    ) -> PermsResult<Explanation> {
        let resolved = self.resolved_nodes(holder, context)?;
        let query = node.to_ascii_lowercase();
        let mut explanation = Explanation {
            node: node.to_owned(),
            result: None,
            matched_key: None,
            source: None,
        };
        if query.is_empty() {
            return Ok(explanation);
        }
        // The same order as `EffectiveSet::check`: the exact key, then the covering wildcards
        // from the most specific to `*`; the first node in priority order decides a key.
        let mut keys = vec![query.clone()];
        if !is_wildcard(&query) {
            keys.extend(covering_wildcards(&query));
        }
        for key in keys {
            let hit = resolved.iter().find(|r| match r.node.kind() {
                NodeKind::Permission(k) => k.eq_ignore_ascii_case(&key),
                _ => false,
            });
            if let Some(hit) = hit {
                explanation.result = Some(hit.node.value);
                explanation.matched_key = Some(key);
                explanation.source = Some(hit.source.clone());
                break;
            }
        }
        Ok(explanation)
    }

    /// All nodes that apply to a holder in a context, in priority order.
    pub fn resolved_nodes(
        &self,
        holder: &HolderRef,
        context: &ContextSet,
    ) -> PermsResult<Vec<ResolvedNode>> {
        let ctx = self.query_context(context);
        let now = self.now();
        match holder {
            HolderRef::Group(name) => {
                let name = norm_name("group", name)?;
                let st = self.read();
                let group = st.groups.get(&name).ok_or_else(|| not_found_group(&name))?;
                Ok(flatten(
                    &group.nodes,
                    &format!("group:{name}"),
                    &st.groups,
                    &ctx,
                    now,
                ))
            }
            HolderRef::User(uuid) => {
                let user = self
                    .load_user_any(*uuid)?
                    .ok_or_else(|| not_found_user(*uuid))?;
                let st = self.read();
                Ok(flatten_for_user(
                    &st.groups,
                    &self.settings.default_group,
                    &user,
                    &ctx,
                    now,
                ))
            }
        }
    }

    // --- reading holders ------------------------------------------------------------------

    pub fn group_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.read().groups.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn group(&self, name: &str) -> Option<Group> {
        self.read().groups.get(&name.to_ascii_lowercase()).cloned()
    }

    pub fn track_names(&self) -> Vec<String> {
        self.read().tracks.keys().cloned().collect()
    }

    pub fn track(&self, name: &str) -> Option<Track> {
        self.read().tracks.get(&name.to_ascii_lowercase()).cloned()
    }

    /// The stored user (loads offline users from storage); `None` when unknown.
    pub fn user(&self, uuid: u128) -> PermsResult<Option<User>> {
        self.load_user_any(uuid)
    }

    /// The nodes a holder holds itself (not inherited), including expired ones not yet swept.
    pub fn own_nodes(&self, holder: &HolderRef) -> PermsResult<Vec<Node>> {
        match holder {
            HolderRef::Group(name) => {
                let name = norm_name("group", name)?;
                self.read()
                    .groups
                    .get(&name)
                    .map(|g| g.nodes.clone())
                    .ok_or_else(|| not_found_group(&name))
            }
            HolderRef::User(uuid) => self
                .load_user_any(*uuid)?
                .map(|u| u.nodes)
                .ok_or_else(|| not_found_user(*uuid)),
        }
    }

    /// Users whose primary group or a (not yet expired) `group.<name>` node is `group`.
    /// Answered from the user index: it reflects what this service saved since the index was
    /// built, not hand edits of the user files (use `reload` after those).
    pub fn members_of(&self, group: &str) -> PermsResult<Vec<UserSummary>> {
        let group = norm_name("group", group)?;
        let now = self.now();
        // Built before the state lock is taken: the first build reads every user file.
        let indexed = self.ensure_index().is_ok();
        let st = self.read();
        if !st.groups.contains_key(&group) {
            return Err(not_found_group(&group));
        }
        if indexed {
            let index = self.idx();
            if index.is_complete() {
                return Ok(index.members(&group, now));
            }
        }
        let users = self.all_users(&st.online)?;
        Ok(summaries(users.iter().filter(|u| {
            u.primary_group == group
                || u.nodes.iter().any(|n| {
                    n.value
                        && !n.is_expired(now)
                        && matches!(n.kind(), NodeKind::Parent(p) if p.eq_ignore_ascii_case(&group))
                })
        })))
    }

    /// Users that hold a node (exact key) directly; for `/perms search`.
    pub fn search_users(&self, key: &str) -> PermsResult<Vec<UserSummary>> {
        let key = key.to_ascii_lowercase();
        let st = self.read();
        let users = self.all_users(&st.online)?;
        Ok(summaries(users.iter().filter(|u| {
            u.nodes.iter().any(|n| n.key.to_ascii_lowercase() == key)
        })))
    }

    pub fn find_user_by_name(&self, name: &str) -> PermsResult<Option<UserSummary>> {
        if self.ensure_index().is_ok() {
            let index = self.idx();
            if index.is_complete() {
                return Ok(index.named(name).into_iter().next());
            }
        }
        let mut found: Vec<UserSummary> = self
            .storage
            .list_users()?
            .into_iter()
            .filter(|u| u.name.eq_ignore_ascii_case(name))
            .collect();
        found.sort_by_key(|u| u.uuid);
        Ok(found.into_iter().next())
    }

    // --- editing nodes --------------------------------------------------------------------

    /// Sets a node on a holder. `expiry_ms` makes it temporary (absolute time).
    pub fn set_node(
        &self,
        holder: &HolderRef,
        node: Node,
        mode: TempMode,
    ) -> PermsResult<SetOutcome> {
        self.set_node_as(&Actor::System, holder, node, mode)
    }

    /// [`Self::set_node`] on behalf of an actor (see `limit_grants`).
    pub fn set_node_as(
        &self,
        actor: &Actor,
        holder: &HolderRef,
        mut node: Node,
        mode: TempMode,
    ) -> PermsResult<SetOutcome> {
        if node.key.is_empty() || node.key.len() > MAX_KEY_LEN {
            return Err(PermsError::Invalid(format!(
                "a node key needs 1 to {MAX_KEY_LEN} characters"
            )));
        }
        if node.key.chars().any(char::is_control) {
            return Err(PermsError::Invalid(
                "a node key cannot contain control characters".to_owned(),
            ));
        }
        let now = self.now();
        if node.is_expired(now) {
            return Err(PermsError::Invalid(
                "the expiry of a node must be in the future".to_owned(),
            ));
        }
        let parent = match node.kind() {
            NodeKind::Parent(p) => Some(p.to_ascii_lowercase()),
            _ => None,
        };
        if let Some(p) = &parent {
            node.key = format!("group.{p}");
        } else if matches!(node.kind(), NodeKind::Permission(_)) {
            node.key = node.key.to_ascii_lowercase();
        }
        self.mutate(|st| {
            if let Some(limit) = self.guard_target(st, actor, holder)? {
                limit.check_node(&st.groups, &node)?;
            }
            self.edit_holder(st, holder, |edited, groups| {
                if let Some(p) = &parent
                    && node.value
                {
                    if !groups.contains_key(p) {
                        return Err(not_found_group(p));
                    }
                    if let Edited::Group(g) = &*edited
                        && would_cycle(groups, &g.name, p)
                    {
                        return Err(PermsError::Cycle(g.name.clone()));
                    }
                }
                Ok(apply_node(edited.nodes_mut(), node, mode, now))
            })
        })
    }

    /// Removes the node with this key and context. With `temporary_only` a permanent entry
    /// stays. Returns whether something was removed.
    pub fn unset_node(
        &self,
        holder: &HolderRef,
        key: &str,
        context: &ContextSet,
        temporary_only: bool,
    ) -> PermsResult<bool> {
        self.unset_node_as(&Actor::System, holder, key, context, temporary_only)
    }

    /// [`Self::unset_node`] on behalf of an actor.
    pub fn unset_node_as(
        &self,
        actor: &Actor,
        holder: &HolderRef,
        key: &str,
        context: &ContextSet,
        temporary_only: bool,
    ) -> PermsResult<bool> {
        let lower = key.to_ascii_lowercase();
        self.mutate(|st| {
            if let Some(limit) = self.guard_target(st, actor, holder)? {
                limit.check_removed(&Node::new(lower.clone(), true))?;
            }
            self.edit_holder(st, holder, |edited, _| {
                let nodes = edited.nodes_mut();
                let before = nodes.len();
                nodes.retain(|n| {
                    !((n.key == key || n.key == lower)
                        && &n.context == context
                        && (!temporary_only || n.is_temporary()))
                });
                let removed = nodes.len() != before;
                Ok((removed, removed))
            })
        })
    }

    /// Removes all nodes of the holder in a context (all contexts when `None`), keeping
    /// parents when `keep_parents`. Returns how many went.
    pub fn clear_nodes(
        &self,
        holder: &HolderRef,
        context: Option<&ContextSet>,
        keep_parents: bool,
    ) -> PermsResult<usize> {
        self.clear_nodes_as(&Actor::System, holder, context, keep_parents)
    }

    /// [`Self::clear_nodes`] on behalf of an actor: every permission node it removes must be
    /// one the actor holds.
    pub fn clear_nodes_as(
        &self,
        actor: &Actor,
        holder: &HolderRef,
        context: Option<&ContextSet>,
        keep_parents: bool,
    ) -> PermsResult<usize> {
        self.mutate(|st| {
            if let Some(limit) = self.guard_target(st, actor, holder)? {
                for n in self.holder_nodes(st, holder)? {
                    let in_scope = context.is_none_or(|c| &n.context == c);
                    let kept_parent = keep_parents && matches!(n.kind(), NodeKind::Parent(_));
                    if in_scope && !kept_parent {
                        limit.check_removed(&n)?;
                    }
                }
            }
            self.edit_holder(st, holder, |edited, _| {
                let nodes = edited.nodes_mut();
                let before = nodes.len();
                nodes.retain(|n| {
                    let in_scope = context.is_none_or(|c| &n.context == c);
                    let kept_parent = keep_parents && matches!(n.kind(), NodeKind::Parent(_));
                    !in_scope || kept_parent
                });
                let removed = before - nodes.len();
                Ok((removed, removed > 0))
            })
        })
    }

    /// Adds a parent group; `Cycle` error when it would loop, `NotFound` for unknown groups.
    pub fn add_parent(
        &self,
        holder: &HolderRef,
        group: &str,
        context: ContextSet,
        expiry_ms: Option<i64>,
        mode: TempMode,
    ) -> PermsResult<SetOutcome> {
        self.add_parent_as(&Actor::System, holder, group, context, expiry_ms, mode)
    }

    /// [`Self::add_parent`] on behalf of an actor.
    pub fn add_parent_as(
        &self,
        actor: &Actor,
        holder: &HolderRef,
        group: &str,
        context: ContextSet,
        expiry_ms: Option<i64>,
        mode: TempMode,
    ) -> PermsResult<SetOutcome> {
        let group = norm_name("group", group)?;
        let mut node = Node::parent(&group).in_context(context);
        node.expiry_ms = expiry_ms;
        self.set_node_as(actor, holder, node, mode)
    }

    /// Removes a parent. Returns whether it existed.
    pub fn remove_parent(
        &self,
        holder: &HolderRef,
        group: &str,
        context: &ContextSet,
        temporary_only: bool,
    ) -> PermsResult<bool> {
        self.remove_parent_as(&Actor::System, holder, group, context, temporary_only)
    }

    /// [`Self::remove_parent`] on behalf of an actor.
    pub fn remove_parent_as(
        &self,
        actor: &Actor,
        holder: &HolderRef,
        group: &str,
        context: &ContextSet,
        temporary_only: bool,
    ) -> PermsResult<bool> {
        let group = norm_name("group", group)?;
        self.unset_node_as(
            actor,
            holder,
            &format!("group.{group}"),
            context,
            temporary_only,
        )
    }

    /// Makes `group` the only parent in the context (removes the others there); for users
    /// it also becomes the primary group.
    pub fn set_parent(
        &self,
        holder: &HolderRef,
        group: &str,
        context: &ContextSet,
    ) -> PermsResult<()> {
        self.set_parent_as(&Actor::System, holder, group, context)
    }

    /// [`Self::set_parent`] on behalf of an actor.
    pub fn set_parent_as(
        &self,
        actor: &Actor,
        holder: &HolderRef,
        group: &str,
        context: &ContextSet,
    ) -> PermsResult<()> {
        let target = norm_name("group", group)?;
        self.mutate(|st| {
            if !st.groups.contains_key(&target) {
                return Err(not_found_group(&target));
            }
            if let Some(limit) = self.guard_target(st, actor, holder)? {
                limit.check_parent(&st.groups, &target)?;
            }
            self.edit_holder(st, holder, |edited, groups| {
                if let Edited::Group(g) = &*edited
                    && would_cycle(groups, &g.name, &target)
                {
                    return Err(PermsError::Cycle(g.name.clone()));
                }
                let desired = Node::parent(&target).in_context(context.clone());
                let in_context =
                    |n: &Node| &n.context == context && matches!(n.kind(), NodeKind::Parent(_));
                let nodes = edited.nodes_mut();
                let mut changed = false;
                let already =
                    nodes.iter().filter(|n| in_context(n)).count() == 1 && nodes.contains(&desired);
                if !already {
                    nodes.retain(|n| !in_context(n));
                    nodes.push(desired);
                    changed = true;
                }
                if let Edited::User(u) = edited
                    && u.primary_group != target
                {
                    u.primary_group = target.clone();
                    changed = true;
                }
                Ok(((), changed))
            })
        })
    }

    pub fn set_primary_group(&self, uuid: u128, group: &str) -> PermsResult<()> {
        self.set_primary_group_as(&Actor::System, uuid, group)
    }

    /// [`Self::set_primary_group`] on behalf of an actor.
    pub fn set_primary_group_as(&self, actor: &Actor, uuid: u128, group: &str) -> PermsResult<()> {
        let target = norm_name("group", group)?;
        self.mutate(|st| {
            if !st.groups.contains_key(&target) {
                return Err(not_found_group(&target));
            }
            if let Some(limit) = self.guard_target(st, actor, &HolderRef::User(uuid))? {
                limit.check_parent(&st.groups, &target)?;
            }
            let default = &self.settings.default_group;
            self.edit_holder(st, &HolderRef::User(uuid), |edited, _| match edited {
                Edited::User(u) => {
                    let mut changed = u.primary_group != target;
                    u.primary_group.clone_from(&target);
                    // The primary group is one the user is in: add the membership when missing.
                    let member = &target == default
                        || u.nodes.iter().any(|n| {
                            n.value
                                && matches!(n.kind(), NodeKind::Parent(p) if p.eq_ignore_ascii_case(&target))
                        });
                    if !member {
                        let node = Node::parent(&target);
                        u.nodes.retain(|n| !n.same_entry(&node));
                        u.nodes.push(node);
                        changed = true;
                    }
                    Ok(((), changed))
                }
                Edited::Group(_) => Ok(((), false)),
            })
        })
    }

    // --- groups and tracks ----------------------------------------------------------------

    pub fn create_group(&self, name: &str) -> PermsResult<()> {
        let name = norm_name("group", name)?;
        self.mutate(|st| {
            if st.groups.contains_key(&name) {
                return Err(PermsError::AlreadyExists(format!("group {name}")));
            }
            let writes = vec![Write::Group {
                name: name.clone(),
                old: None,
                new: Some(Group::new(&name)),
            }];
            self.apply_writes(&writes)?;
            self.commit(st, writes);
            Ok(((), vec![Change::Everyone]))
        })
    }

    /// Deletes a group and removes every `group.<name>` node that pointed to it; users whose
    /// primary group it was fall back to the default group.
    pub fn delete_group(&self, name: &str) -> PermsResult<()> {
        self.delete_group_as(&Actor::System, name)
    }

    /// [`Self::delete_group`] on behalf of an actor.
    pub fn delete_group_as(&self, actor: &Actor, name: &str) -> PermsResult<()> {
        let name = norm_name("group", name)?;
        let default = &self.settings.default_group;
        if &name == default {
            return Err(PermsError::Invalid(format!(
                "the default group {name} cannot be deleted"
            )));
        }
        let _ = self.ensure_index();
        self.mutate(|st| {
            let old = st
                .groups
                .get(&name)
                .cloned()
                .ok_or_else(|| not_found_group(&name))?;
            self.guard_target(st, actor, &HolderRef::Group(name.clone()))?;
            let mut writes = Vec::new();
            for group in st.groups.values().filter(|g| g.name != name) {
                let mut updated = group.clone();
                if remove_parents_to(&mut updated.nodes, &name) {
                    writes.push(Write::Group {
                        name: group.name.clone(),
                        old: Some(group.clone()),
                        new: Some(updated),
                    });
                }
            }
            for user in self.users_referring_to(st, &name)? {
                let mut updated = user.clone();
                let mut changed = remove_parents_to(&mut updated.nodes, &name);
                if updated.primary_group == name {
                    updated.primary_group = default.clone();
                    changed = true;
                }
                if changed {
                    writes.push(Write::User {
                        uuid: user.uuid,
                        old: Some(user),
                        new: Some(updated),
                    });
                }
            }
            for track in st.tracks.values().filter(|t| t.groups.contains(&name)) {
                let mut updated = track.clone();
                updated.groups.retain(|g| g != &name);
                writes.push(Write::Track {
                    name: track.name.clone(),
                    old: Some(track.clone()),
                    new: Some(updated),
                });
            }
            writes.push(Write::Group {
                name: name.clone(),
                old: Some(old),
                new: None,
            });
            self.apply_writes(&writes)?;
            self.commit(st, writes);
            Ok(((), vec![Change::Everyone]))
        })
    }

    pub fn rename_group(&self, from: &str, to: &str) -> PermsResult<()> {
        self.rename_group_as(&Actor::System, from, to)
    }

    /// [`Self::rename_group`] on behalf of an actor.
    pub fn rename_group_as(&self, actor: &Actor, from: &str, to: &str) -> PermsResult<()> {
        let from = norm_name("group", from)?;
        let to = norm_name("group", to)?;
        if from == self.settings.default_group {
            return Err(PermsError::Invalid(format!(
                "the default group {from} cannot be renamed"
            )));
        }
        let _ = self.ensure_index();
        self.mutate(|st| {
            let old = st
                .groups
                .get(&from)
                .cloned()
                .ok_or_else(|| not_found_group(&from))?;
            if st.groups.contains_key(&to) {
                return Err(PermsError::AlreadyExists(format!("group {to}")));
            }
            self.guard_target(st, actor, &HolderRef::Group(from.clone()))?;
            let mut moved = old.clone();
            moved.name = to.clone();
            rewrite_parents(&mut moved.nodes, &from, &to);
            // The new group goes first so every reference is valid at each step.
            let mut writes = vec![Write::Group {
                name: to.clone(),
                old: None,
                new: Some(moved),
            }];
            for group in st.groups.values().filter(|g| g.name != from) {
                let mut updated = group.clone();
                if rewrite_parents(&mut updated.nodes, &from, &to) {
                    writes.push(Write::Group {
                        name: group.name.clone(),
                        old: Some(group.clone()),
                        new: Some(updated),
                    });
                }
            }
            for user in self.users_referring_to(st, &from)? {
                let mut updated = user.clone();
                let mut changed = rewrite_parents(&mut updated.nodes, &from, &to);
                if updated.primary_group == from {
                    updated.primary_group = to.clone();
                    changed = true;
                }
                if changed {
                    writes.push(Write::User {
                        uuid: user.uuid,
                        old: Some(user),
                        new: Some(updated),
                    });
                }
            }
            for track in st.tracks.values().filter(|t| t.groups.contains(&from)) {
                let mut updated = track.clone();
                for g in &mut updated.groups {
                    if *g == from {
                        g.clone_from(&to);
                    }
                }
                writes.push(Write::Track {
                    name: track.name.clone(),
                    old: Some(track.clone()),
                    new: Some(updated),
                });
            }
            writes.push(Write::Group {
                name: from.clone(),
                old: Some(old),
                new: None,
            });
            self.apply_writes(&writes)?;
            self.commit(st, writes);
            Ok(((), vec![Change::Everyone]))
        })
    }

    pub fn clone_group(&self, from: &str, to: &str) -> PermsResult<()> {
        let from = norm_name("group", from)?;
        let to = norm_name("group", to)?;
        self.mutate(|st| {
            let mut copy = st
                .groups
                .get(&from)
                .cloned()
                .ok_or_else(|| not_found_group(&from))?;
            if st.groups.contains_key(&to) {
                return Err(PermsError::AlreadyExists(format!("group {to}")));
            }
            copy.name = to.clone();
            let writes = vec![Write::Group {
                name: to.clone(),
                old: None,
                new: Some(copy),
            }];
            self.apply_writes(&writes)?;
            self.commit(st, writes);
            Ok(((), vec![Change::Everyone]))
        })
    }

    pub fn set_weight(&self, group: &str, weight: i32) -> PermsResult<()> {
        self.set_weight_as(&Actor::System, group, weight)
    }

    /// [`Self::set_weight`] on behalf of an actor: the new weight must not be above the
    /// actor's own.
    pub fn set_weight_as(&self, actor: &Actor, group: &str, weight: i32) -> PermsResult<()> {
        self.mutate(|st| {
            let holder = HolderRef::Group(group.to_owned());
            if let Some(limit) = self.guard_target(st, actor, &holder)? {
                limit.check_weight(weight)?;
            }
            self.edit_holder(st, &HolderRef::Group(group.to_owned()), |edited, _| {
                let nodes = edited.nodes_mut();
                let before = nodes.clone();
                nodes.retain(|n| !matches!(n.kind(), NodeKind::Weight(_)));
                if weight != 0 {
                    nodes.push(Node::weight(weight));
                }
                let changed = *nodes != before;
                Ok(((), changed))
            })
        })
    }

    pub fn set_display_name(&self, group: &str, name: Option<&str>) -> PermsResult<()> {
        self.set_display_name_as(&Actor::System, group, name)
    }

    /// [`Self::set_display_name`] on behalf of an actor.
    pub fn set_display_name_as(
        &self,
        actor: &Actor,
        group: &str,
        name: Option<&str>,
    ) -> PermsResult<()> {
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        if name.is_some_and(|n| n.chars().count() > MAX_DISPLAY_NAME_LEN) {
            return Err(PermsError::Invalid(format!(
                "a display name has at most {MAX_DISPLAY_NAME_LEN} characters"
            )));
        }
        if name.is_some_and(|n| n.chars().any(char::is_control)) {
            return Err(PermsError::Invalid(
                "a display name cannot contain control characters".to_owned(),
            ));
        }
        self.mutate(|st| {
            self.guard_target(st, actor, &HolderRef::Group(group.to_owned()))?;
            self.edit_holder(st, &HolderRef::Group(group.to_owned()), |edited, _| {
                let nodes = edited.nodes_mut();
                let before = nodes.clone();
                nodes.retain(|n| !matches!(n.kind(), NodeKind::DisplayName(_)));
                if let Some(name) = name {
                    nodes.push(Node::display_name(name));
                }
                let changed = *nodes != before;
                Ok(((), changed))
            })
        })
    }

    pub fn create_track(&self, name: &str) -> PermsResult<()> {
        let name = norm_name("track", name)?;
        self.mutate(|st| {
            if st.tracks.contains_key(&name) {
                return Err(PermsError::AlreadyExists(format!("track {name}")));
            }
            let track = Track::new(&name);
            self.storage.save_track(&track)?;
            st.tracks.insert(name, track);
            Ok(((), Vec::new()))
        })
    }

    pub fn delete_track(&self, name: &str) -> PermsResult<()> {
        let name = norm_name("track", name)?;
        self.mutate(|st| {
            if !st.tracks.contains_key(&name) {
                return Err(not_found_track(&name));
            }
            self.storage.delete_track(&name)?;
            st.tracks.remove(&name);
            Ok(((), Vec::new()))
        })
    }

    /// Appends (`index == None`) or inserts at a 0-based index; the group must exist and not
    /// be on the track yet.
    pub fn track_add(&self, track: &str, group: &str, index: Option<usize>) -> PermsResult<()> {
        let track_name = norm_name("track", track)?;
        let group = norm_name("group", group)?;
        self.mutate(|st| {
            let mut updated = st
                .tracks
                .get(&track_name)
                .cloned()
                .ok_or_else(|| not_found_track(&track_name))?;
            if !st.groups.contains_key(&group) {
                return Err(not_found_group(&group));
            }
            if updated.groups.contains(&group) {
                return Err(PermsError::AlreadyExists(format!(
                    "group {group} on track {track_name}"
                )));
            }
            match index {
                None => updated.groups.push(group),
                Some(i) if i <= updated.groups.len() => updated.groups.insert(i, group),
                Some(i) => {
                    return Err(PermsError::Invalid(format!(
                        "position {i} is beyond the end of track {track_name}"
                    )));
                }
            }
            self.storage.save_track(&updated)?;
            st.tracks.insert(track_name, updated);
            Ok(((), Vec::new()))
        })
    }

    pub fn track_remove(&self, track: &str, group: &str) -> PermsResult<()> {
        let track_name = norm_name("track", track)?;
        let group = norm_name("group", group)?;
        self.mutate(|st| {
            let mut updated = st
                .tracks
                .get(&track_name)
                .cloned()
                .ok_or_else(|| not_found_track(&track_name))?;
            let Some(index) = updated.groups.iter().position(|g| *g == group) else {
                return Err(PermsError::NotFound(format!(
                    "group {group} on track {track_name}"
                )));
            };
            updated.groups.remove(index);
            self.storage.save_track(&updated)?;
            st.tracks.insert(track_name, updated);
            Ok(((), Vec::new()))
        })
    }

    /// Moves a user one step up the track: removes the current track group, adds the next,
    /// sets it as primary group. A user on no group of the track starts at the first group.
    pub fn promote(&self, uuid: u128, track: &str) -> PermsResult<Moved> {
        self.shift_on_track(&Actor::System, uuid, track, true)
    }

    /// [`Self::promote`] on behalf of an actor.
    pub fn promote_as(&self, actor: &Actor, uuid: u128, track: &str) -> PermsResult<Moved> {
        self.shift_on_track(actor, uuid, track, true)
    }

    /// The reverse of promote; demoting from the first group removes the user from the track
    /// and back to the default group.
    pub fn demote(&self, uuid: u128, track: &str) -> PermsResult<Moved> {
        self.shift_on_track(&Actor::System, uuid, track, false)
    }

    /// [`Self::demote`] on behalf of an actor.
    pub fn demote_as(&self, actor: &Actor, uuid: u128, track: &str) -> PermsResult<Moved> {
        self.shift_on_track(actor, uuid, track, false)
    }

    fn shift_on_track(
        &self,
        actor: &Actor,
        uuid: u128,
        track: &str,
        up: bool,
    ) -> PermsResult<Moved> {
        let track_name = norm_name("track", track)?;
        let now = self.now();
        self.mutate(|st| {
            let track = st
                .tracks
                .get(&track_name)
                .cloned()
                .ok_or_else(|| not_found_track(&track_name))?;
            let limit = self.guard_target(st, actor, &HolderRef::User(uuid))?;
            self.edit_holder(st, &HolderRef::User(uuid), |edited, groups| {
                let Edited::User(user) = edited else {
                    return Err(PermsError::Invalid("not a user".to_owned()));
                };
                let result = shift_user(user, &track, up, &self.settings.default_group, now)?;
                if let (Some(limit), Moved::To { to, .. }) = (&limit, &result.0) {
                    limit.check_parent(groups, to)?;
                }
                match &result.0 {
                    Moved::To { to, .. } if !groups.contains_key(to) => Err(not_found_group(to)),
                    _ => Ok(result),
                }
            })
        })
    }

    // --- users ----------------------------------------------------------------------------

    /// Resets a user to defaults (no nodes, primary group default) but keeps the name.
    pub fn clear_user(&self, uuid: u128) -> PermsResult<()> {
        self.clear_user_as(&Actor::System, uuid)
    }

    /// [`Self::clear_user`] on behalf of an actor: every permission node it removes must be
    /// one the actor holds.
    pub fn clear_user_as(&self, actor: &Actor, uuid: u128) -> PermsResult<()> {
        let default = &self.settings.default_group;
        self.mutate(|st| {
            let holder = HolderRef::User(uuid);
            if let Some(limit) = self.guard_target(st, actor, &holder)? {
                for n in self.holder_nodes(st, &holder)? {
                    limit.check_removed(&n)?;
                }
            }
            self.edit_holder(st, &HolderRef::User(uuid), |edited, _| {
                let Edited::User(user) = edited else {
                    return Ok(((), false));
                };
                let changed = !user.nodes.is_empty() || user.primary_group != *default;
                user.nodes.clear();
                user.primary_group.clone_from(default);
                Ok(((), changed))
            })
        })
    }

    pub fn delete_user(&self, uuid: u128) -> PermsResult<()> {
        self.delete_user_as(&Actor::System, uuid)
    }

    /// [`Self::delete_user`] on behalf of an actor.
    pub fn delete_user_as(&self, actor: &Actor, uuid: u128) -> PermsResult<()> {
        self.mutate(|st| {
            let online = st.online.contains_key(&uuid);
            if !online && self.stored_user(uuid)?.is_none() {
                return Err(not_found_user(uuid));
            }
            self.guard_target(st, actor, &HolderRef::User(uuid))?;
            self.delete_user_now(uuid)?;
            self.idx().forget(uuid);
            if let Some(o) = st.online.get_mut(&uuid) {
                // The player stays online with fresh defaults.
                o.user = User::new(uuid, &o.user.name, &self.settings.default_group);
            }
            self.rebuild_all(st);
            Ok(((), vec![Change::User(uuid)]))
        })
    }

    // --- housekeeping ---------------------------------------------------------------------

    /// Removes expired nodes from groups, online users and stored offline users. Returns how
    /// many nodes went. Called by the scheduler and on join.
    ///
    /// Expired nodes of offline users are found through the user index: only users whose
    /// earliest expiry has passed are read, so a sweep with nothing due touches no user file.
    /// The first call builds the index (one pass over the user files, outside the state lock).
    pub fn sweep_expired(&self) -> PermsResult<usize> {
        let indexed = self.ensure_index();
        self.run(|st| {
            let now = self.now();
            let mut total = 0;
            let mut first_error: Option<PermsError> = None;
            let mut changes = Vec::new();
            let mut groups_changed = false;
            let mut users_changed = false;

            let mut stale_groups = Vec::new();
            for group in st.groups.values() {
                if group.nodes.iter().any(|n| n.is_expired(now)) {
                    let mut updated = group.clone();
                    let removed = updated.remove_expired(now);
                    stale_groups.push((updated, removed));
                }
            }
            for (group, removed) in stale_groups {
                match self.storage.save_group(&group) {
                    Ok(()) => {
                        total += removed;
                        groups_changed = true;
                        st.groups.insert(group.name.clone(), group);
                    }
                    Err(e) => {
                        first_error.get_or_insert(e);
                    }
                }
            }

            let mut stale_users = Vec::new();
            for (uuid, online) in &st.online {
                if online.user.nodes.iter().any(|n| n.is_expired(now)) {
                    let mut updated = online.user.clone();
                    let removed = updated.remove_expired(now);
                    stale_users.push((*uuid, updated, removed));
                }
            }
            for (uuid, user, removed) in stale_users {
                match self.save_user_now(&user) {
                    Ok(()) => {
                        total += removed;
                        users_changed = true;
                        changes.push(Change::User(uuid));
                        self.idx().note(&user);
                        if let Some(o) = st.online.get_mut(&uuid) {
                            o.user = user;
                        }
                    }
                    Err(e) => {
                        first_error.get_or_insert(e);
                    }
                }
            }

            match indexed {
                Ok(()) => {
                    let due = self.idx().due(now);
                    for uuid in due.into_iter().filter(|u| !st.online.contains_key(u)) {
                        match self.stored_user(uuid) {
                            Ok(Some(mut user)) => {
                                let removed = user.remove_expired(now);
                                if removed > 0 {
                                    match self.save_user_now(&user) {
                                        Ok(()) => total += removed,
                                        Err(e) => {
                                            first_error.get_or_insert(e);
                                            continue;
                                        }
                                    }
                                }
                                self.idx().note(&user);
                            }
                            Ok(None) => self.idx().forget(uuid),
                            Err(e) => {
                                first_error.get_or_insert(e);
                            }
                        }
                    }
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }

            if groups_changed || users_changed {
                self.rebuild_all(st);
            }
            if groups_changed {
                changes = vec![Change::Everyone];
            }
            match first_error {
                Some(e) => (Err(e), changes),
                None => (Ok(total), changes),
            }
        })
    }

    /// Reloads groups and tracks from storage (after an external edit) and rebuilds all views.
    ///
    /// Also drops the user index, which is rebuilt from the user files on next use: this is
    /// how hand edits of user files get picked up.
    pub fn reload(&self) -> PermsResult<()> {
        self.mutate(|st| {
            self.idx().invalidate();
            self.reload_state(st, true)?;
            Ok(((), vec![Change::Everyone]))
        })
    }

    pub fn export(&self) -> PermsResult<Bundle> {
        let _guard = self.read();
        self.storage.export()
    }

    pub fn import(&self, bundle: &Bundle) -> PermsResult<()> {
        self.import_as(&Actor::System, bundle)
    }

    /// [`Self::import`] on behalf of an actor. With `limit_grants` on, a player cannot import:
    /// replacing all data cannot be checked change by change.
    pub fn import_as(&self, actor: &Actor, bundle: &Bundle) -> PermsResult<()> {
        if self.settings.limit_grants && matches!(actor, Actor::Player(_)) {
            return Err(PermsError::Limit(Violation::Import));
        }
        self.mutate(|st| {
            let mut bundle = bundle.clone();
            let default = &self.settings.default_group;
            if !bundle.groups.iter().any(|g| g.name == *default) {
                bundle.groups.push(Group::new(default));
            }
            if let Err(e) = self.storage.import(&bundle) {
                // A failed import may have been applied in part: do not trust the index.
                self.idx().invalidate();
                return Err(e);
            }
            self.idx().replace_with(bundle.users.iter());
            self.reload_state(st, false)?;
            Ok(((), vec![Change::Everyone]))
        })
    }

    // --- limit_grants ---------------------------------------------------------------------

    /// Whether `security.limit_grants` is on.
    pub fn limit_grants(&self) -> bool {
        self.settings.limit_grants
    }

    /// The same service with the actor attached: its mutating methods enforce `limit_grants`.
    pub fn acting(&self, actor: Actor) -> Acting<'_> {
        Acting { svc: self, actor }
    }

    /// What a limited player may do, or `None` when the actor is not limited (option off, or
    /// not a player). The player's rights come from its online view, or, for a player that is
    /// offline (an editor session outliving the player), from the stored user.
    fn limit_for(&self, st: &State, actor: &Actor) -> PermsResult<Option<Limit>> {
        let Actor::Player(uuid) = actor else {
            return Ok(None);
        };
        if !self.settings.limit_grants {
            return Ok(None);
        }
        let default = &self.settings.default_group;
        let view = match st.online.get(uuid) {
            Some(o) => Arc::clone(&o.view),
            None => {
                let user = self
                    .stored_user(*uuid)?
                    .unwrap_or_else(|| User::new(*uuid, "", default));
                let ctx = self.query_context(&ContextSet::default());
                Arc::new(build_view(&st.groups, default, &user, ctx, self.now()))
            }
        };
        let own = view
            .groups
            .iter()
            .filter_map(|g| st.groups.get(g))
            .map(Group::weight)
            .max()
            .unwrap_or(i32::MIN);
        Ok(Some(Limit { view, own }))
    }

    /// [`Self::limit_for`] plus the check that the edited holder is below the actor's weight.
    /// A holder that does not exist passes (the edit reports it as unknown).
    fn guard_target(
        &self,
        st: &State,
        actor: &Actor,
        holder: &HolderRef,
    ) -> PermsResult<Option<Limit>> {
        let Some(limit) = self.limit_for(st, actor)? else {
            return Ok(None);
        };
        let target = match holder {
            HolderRef::Group(name) => {
                let name = norm_name("group", name)?;
                st.groups.get(&name).map(|g| (name, g.weight()))
            }
            HolderRef::User(uuid) => {
                let user = match st.online.get(uuid) {
                    Some(o) => Some(o.user.clone()),
                    None => self.stored_user(*uuid)?,
                };
                user.map(|u| {
                    let label = if u.name.is_empty() {
                        format_uuid(u.uuid)
                    } else {
                        u.name.clone()
                    };
                    let weight = user_top_weight(&st.groups, &self.settings.default_group, &u);
                    (label, weight)
                })
            }
        };
        if let Some((label, weight)) = target
            && weight >= limit.own
        {
            return Err(PermsError::Limit(Violation::Target {
                target: label,
                weight,
                own: limit.own,
            }));
        }
        Ok(Some(limit))
    }

    /// The nodes a holder has now (none for an unknown holder).
    fn holder_nodes(&self, st: &State, holder: &HolderRef) -> PermsResult<Vec<Node>> {
        Ok(match holder {
            HolderRef::Group(name) => st
                .groups
                .get(&norm_name("group", name)?)
                .map(|g| g.nodes.clone())
                .unwrap_or_default(),
            HolderRef::User(uuid) => match st.online.get(uuid) {
                Some(o) => o.user.nodes.clone(),
                None => self
                    .stored_user(*uuid)?
                    .map(|u| u.nodes)
                    .unwrap_or_default(),
            },
        })
    }

    /// A copy of all data in memory, for checking a whole batch of changes (the LuckPerms
    /// editor) without touching the real data. Online users come from the cache, which is
    /// newer than their files.
    pub fn scratch_copy(&self) -> PermsResult<PermsService> {
        let (bundle, now) = {
            let st = self.read();
            let mut bundle = self.storage.export()?;
            for o in st.online.values() {
                match bundle.users.iter_mut().find(|u| u.uuid == o.user.uuid) {
                    Some(stored) => *stored = o.user.clone(),
                    None => bundle.users.push(o.user.clone()),
                }
            }
            (bundle, self.now())
        };
        let storage = crate::storage::memory::MemoryStorage::new();
        storage.import(&bundle)?;
        PermsService::new(
            Arc::new(storage),
            self.settings.clone(),
            Arc::new(move || now),
        )
    }

    // --- verbose --------------------------------------------------------------------------

    /// Turns recording of permission checks on (optionally only for one player) or off.
    pub fn set_verbose(&self, enabled: bool, only: Option<u128>) {
        self.verbose_log().only = if enabled { only } else { None };
        self.verbose_on.store(enabled, Ordering::Release);
    }

    pub fn verbose_enabled(&self) -> bool {
        self.verbose_on.load(Ordering::Acquire)
    }

    /// Takes the recorded checks (oldest first); the buffer keeps at most 1000.
    pub fn take_verbose(&self) -> Vec<VerboseEntry> {
        self.verbose_log().entries.drain(..).collect()
    }

    // --- internals ------------------------------------------------------------------------

    /// The current time of the service clock, in Unix milliseconds.
    pub fn now_ms(&self) -> i64 {
        self.now()
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    fn verbose_log(&self) -> MutexGuard<'_, VerboseLog> {
        self.verbose.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, uuid: u128, node: &str, result: Option<bool>) {
        let at_ms = self.now();
        let mut log = self.verbose_log();
        if log.only.is_some_and(|only| only != uuid) {
            return;
        }
        if log.entries.len() >= VERBOSE_CAP {
            log.entries.pop_front();
        }
        log.entries.push_back(VerboseEntry {
            at_ms,
            uuid,
            node: node.to_owned(),
            result,
        });
    }

    /// The context of a player's view: this server plus the world and game mode.
    fn view_context(&self, context: &ContextSet) -> ContextSet {
        ContextSet {
            server: Some(self.settings.server.clone()),
            world: context.world.clone(),
            gamemode: context.gamemode.clone(),
        }
    }

    /// The context of an `explain` or `resolved_nodes` query: the server defaults to ours.
    fn query_context(&self, context: &ContextSet) -> ContextSet {
        let mut ctx = context.clone();
        if ctx.server.is_none() {
            ctx.server = Some(self.settings.server.clone());
        }
        ctx
    }

    /// Calls the listeners; never called with a lock held.
    fn notify(&self, changes: &[Change]) {
        if changes.is_empty() {
            return;
        }
        let listeners: Vec<SharedListener> = self
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for change in changes {
            for listener in &listeners {
                // A panicking listener must neither reach the caller of a finished mutation
                // nor keep the other listeners from hearing the change.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(change)));
            }
        }
    }

    /// Runs `f` under the write lock, then notifies the listeners after releasing it.
    fn run<R>(
        &self,
        f: impl FnOnce(&mut State) -> (PermsResult<R>, Vec<Change>),
    ) -> PermsResult<R> {
        let (result, changes) = {
            let mut st = self.write();
            f(&mut st)
        };
        self.notify(&changes);
        result
    }

    /// Like [`Self::run`] for closures that report their changes only on success.
    fn mutate<R>(
        &self,
        f: impl FnOnce(&mut State) -> PermsResult<(R, Vec<Change>)>,
    ) -> PermsResult<R> {
        self.run(|st| match f(st) {
            Ok((value, changes)) => (Ok(value), changes),
            Err(e) => (Err(e), Vec::new()),
        })
    }

    /// The stored user, from the online cache or from storage.
    fn load_user_any(&self, uuid: u128) -> PermsResult<Option<User>> {
        let cached = self.read().online.get(&uuid).map(|o| o.user.clone());
        match cached {
            Some(user) => Ok(Some(user)),
            None => self.stored_user(uuid),
        }
    }

    fn idx(&self) -> MutexGuard<'_, UserIndex> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Storage problems met so far, oldest first; drains the list. Includes the corrupt
    /// group, track and user files the storage set aside (also those found inside `new` and
    /// `reload`, which are kept until drained) and deferred user writes that failed. A file
    /// that was set aside is reported once, when it happens, not on every later reload.
    pub fn take_warnings(&self) -> Vec<String> {
        let drained = self.storage.drain_warnings();
        self.add_warnings(drained.into_iter().map(|w| w.message).collect());
        std::mem::take(&mut *self.warnings.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn add_warnings(&self, messages: Vec<String>) {
        let mut list = self.warnings.lock().unwrap_or_else(|e| e.into_inner());
        for message in messages {
            if list.len() < MAX_WARNINGS {
                list.push(message);
            }
        }
    }

    fn user_slot(&self, uuid: u128) -> Arc<UserSlot> {
        let mut map = self.user_slots.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(map.entry(uuid).or_default())
    }

    /// The staged user value that is not yet confirmed on disk, if any.
    fn pending_user(&self, uuid: u128) -> Option<User> {
        let slot = {
            let map = self.user_slots.lock().unwrap_or_else(|e| e.into_inner());
            map.get(&uuid).map(Arc::clone)?
        };
        let pending = slot.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.as_ref().map(|(_, user)| user.clone())
    }

    /// The stored user: a value still waiting for its deferred write wins over the file.
    fn stored_user(&self, uuid: u128) -> PermsResult<Option<User>> {
        match self.pending_user(uuid) {
            Some(user) => Ok(Some(user)),
            None => self.storage.load_user(uuid),
        }
    }

    /// Takes the next write sequence number. Call with the state lock held, so that the
    /// numbers of one user follow the order of its in-memory changes.
    fn next_seq(&self) -> u64 {
        self.write_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Registers `user` as the pending value of its file and returns the write's sequence
    /// number. Call with the state lock held; write it with [`Self::write_user_seq`] after
    /// releasing the lock.
    fn stage_user_write(&self, user: &User) -> u64 {
        let seq = self.next_seq();
        let slot = self.user_slot(user.uuid);
        *slot.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, user.clone()));
        seq
    }

    /// Writes (or deletes) a user file now; for callers that report the failure to their
    /// caller and run under the state lock.
    fn save_user_now(&self, user: &User) -> PermsResult<()> {
        let seq = self.next_seq();
        self.write_user_seq(user.uuid, seq, UserOp::Save(user), false)
    }

    fn delete_user_now(&self, uuid: u128) -> PermsResult<()> {
        let seq = self.next_seq();
        self.write_user_seq(uuid, seq, UserOp::Delete, false)
    }

    /// Performs one user file operation in sequence order: when a newer write of the same
    /// user already reached the storage, this older one is skipped (every write carries the
    /// complete user, so nothing is lost). With `deferred`, a failure is recorded as a
    /// warning and the value stays pending for the next write.
    fn write_user_seq(
        &self,
        uuid: u128,
        seq: u64,
        op: UserOp<'_>,
        deferred: bool,
    ) -> PermsResult<()> {
        let slot = self.user_slot(uuid);
        let mut last = slot.last.lock().unwrap_or_else(|e| e.into_inner());
        if *last > seq {
            return Ok(());
        }
        let result = match op {
            UserOp::Save(user) => self.storage.save_user(user),
            UserOp::Delete => self.storage.delete_user(uuid),
        };
        match result {
            Ok(()) => {
                *last = seq;
                drop(last);
                {
                    let mut pending = slot.pending.lock().unwrap_or_else(|e| e.into_inner());
                    if pending.as_ref().is_some_and(|(s, _)| *s <= seq) {
                        *pending = None;
                    }
                }
                self.prune_slot(uuid, &slot);
                Ok(())
            }
            Err(e) => {
                if deferred {
                    self.add_warnings(vec![format!(
                        "user {}: could not save the user file ({e}); the change is kept in memory and is written again on the next change or join",
                        format_uuid(uuid)
                    )]);
                }
                Err(e)
            }
        }
    }

    /// Drops the slot of a user when nobody uses it and nothing is pending.
    fn prune_slot(&self, uuid: u128, slot: &Arc<UserSlot>) {
        let mut map = self.user_slots.lock().unwrap_or_else(|e| e.into_inner());
        let idle = Arc::strong_count(slot) == 2
            && slot
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none();
        if idle {
            map.remove(&uuid);
        }
    }

    /// Problems met while building the user index (corrupt or unreadable user files);
    /// drains the list. The service keeps working without those users in the index.
    pub fn take_index_warnings(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .index_warnings
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    /// Builds the user index from storage when it does not exist. Must not be called with the
    /// state lock held: the build reads every user file, one at a time, taking only the short
    /// index lock for each, so joins and changes are not blocked while it runs.
    fn ensure_index(&self) -> PermsResult<()> {
        if self.idx().is_built() {
            return Ok(());
        }
        let _build = self.build_lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            {
                let mut index = self.idx();
                if index.is_built() {
                    return Ok(());
                }
                index.begin_build();
            }
            let ids = match self.storage.user_ids() {
                Ok(ids) => ids,
                Err(e) => {
                    self.idx().abort_build();
                    return Err(e);
                }
            };
            for uuid in ids {
                if self.idx().was_restarted() {
                    break;
                }
                match self.stored_user(uuid) {
                    Ok(Some(user)) => self.idx().add_loaded(&user),
                    Ok(None) => self.index_warning(format!(
                        "user {} could not be indexed: the file is missing or was set aside as corrupt",
                        format_uuid(uuid)
                    )),
                    Err(e) => {
                        self.idx().mark_unreadable(uuid);
                        self.index_warning(format!(
                            "user {} could not be indexed: {e}",
                            format_uuid(uuid)
                        ))
                    }
                }
            }
            if self.idx().finish_build() {
                return Ok(());
            }
        }
    }

    fn index_warning(&self, message: String) {
        let mut list = self
            .index_warnings
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if list.len() < 100 {
            list.push(message);
        }
    }

    /// The stored users that reference `group` (primary group or any `group.<name>` node):
    /// from the index when it exists, otherwise by reading every user.
    fn users_referring_to(&self, st: &State, group: &str) -> PermsResult<Vec<User>> {
        let ids = {
            let index = self.idx();
            index.is_complete().then(|| index.referring_to(group))
        };
        let Some(ids) = ids else {
            return self.all_users(&st.online);
        };
        let mut users = Vec::new();
        for uuid in ids {
            match st.online.get(&uuid) {
                Some(o) => users.push(o.user.clone()),
                None => users.extend(self.stored_user(uuid)?),
            }
        }
        Ok(users)
    }

    /// Every stored user; online users come from the cache.
    fn all_users(&self, online: &HashMap<u128, OnlineUser>) -> PermsResult<Vec<User>> {
        let mut users = Vec::new();
        for summary in self.storage.list_users()? {
            match online.get(&summary.uuid) {
                Some(o) => users.push(o.user.clone()),
                None => {
                    if let Some(user) = self.stored_user(summary.uuid)? {
                        users.push(user);
                    }
                }
            }
        }
        Ok(users)
    }

    /// Rebuilds the view of every online player.
    fn rebuild_all(&self, st: &mut State) {
        let now = self.now();
        let State { groups, online, .. } = st;
        for o in online.values_mut() {
            let ctx = o.view.context.clone();
            o.view = Arc::new(build_view(
                groups,
                &self.settings.default_group,
                &o.user,
                ctx,
                now,
            ));
        }
    }

    /// Rebuilds the view of one online player.
    fn rebuild_one(&self, st: &mut State, uuid: u128) {
        let now = self.now();
        let State { groups, online, .. } = st;
        if let Some(o) = online.get_mut(&uuid) {
            let ctx = o.view.context.clone();
            o.view = Arc::new(build_view(
                groups,
                &self.settings.default_group,
                &o.user,
                ctx,
                now,
            ));
        }
    }

    /// Edits one holder on a copy, saves it and only then commits it to memory.
    /// `edit` returns its result and whether it changed anything.
    fn edit_holder<R>(
        &self,
        st: &mut State,
        holder: &HolderRef,
        edit: impl FnOnce(&mut Edited, &GroupIndex) -> PermsResult<(R, bool)>,
    ) -> PermsResult<(R, Vec<Change>)> {
        match holder {
            HolderRef::Group(name) => {
                let name = norm_name("group", name)?;
                let old = st
                    .groups
                    .get(&name)
                    .cloned()
                    .ok_or_else(|| not_found_group(&name))?;
                let mut edited = Edited::Group(old);
                let (result, changed) = edit(&mut edited, &st.groups)?;
                if let (true, Edited::Group(new)) = (changed, edited) {
                    self.storage.save_group(&new)?;
                    st.groups.insert(name, new);
                    self.rebuild_all(st);
                    return Ok((result, vec![Change::Everyone]));
                }
                Ok((result, Vec::new()))
            }
            HolderRef::User(uuid) => {
                let cached = st.online.get(uuid).map(|o| o.user.clone());
                let old = match cached {
                    Some(user) => user,
                    None => self
                        .storage
                        .load_user(*uuid)?
                        .ok_or_else(|| not_found_user(*uuid))?,
                };
                let mut edited = Edited::User(old);
                let (result, changed) = edit(&mut edited, &st.groups)?;
                if let (true, Edited::User(new)) = (changed, edited) {
                    self.save_user_now(&new)?;
                    self.idx().note(&new);
                    if let Some(o) = st.online.get_mut(uuid) {
                        o.user = new;
                    }
                    self.rebuild_one(st, *uuid);
                    return Ok((result, vec![Change::User(*uuid)]));
                }
                Ok((result, Vec::new()))
            }
        }
    }

    /// Writes all of them to storage in order; undoes the finished ones when one fails.
    fn apply_writes(&self, writes: &[Write]) -> PermsResult<()> {
        for (done, write) in writes.iter().enumerate() {
            if let Err(e) = self.write_one(write, true) {
                for earlier in writes[..done].iter().rev() {
                    // Best effort: the original error is the one to report.
                    let _ = self.write_one(earlier, false);
                }
                // The undo is best effort: do not trust the index about these users.
                if writes.iter().any(|w| matches!(w, Write::User { .. })) {
                    self.idx().invalidate();
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// One storage write, forward (`new`) or undone (`old`).
    fn write_one(&self, write: &Write, forward: bool) -> PermsResult<()> {
        match write {
            Write::Group { name, old, new } => match if forward { new } else { old } {
                Some(group) => self.storage.save_group(group),
                None => self.storage.delete_group(name),
            },
            Write::Track { name, old, new } => match if forward { new } else { old } {
                Some(track) => self.storage.save_track(track),
                None => self.storage.delete_track(name),
            },
            Write::User { uuid, old, new } => match if forward { new } else { old } {
                Some(user) => self.save_user_now(user),
                None => self.delete_user_now(*uuid),
            },
        }
    }

    /// Applies saved writes to the in-memory state and rebuilds the views.
    fn commit(&self, st: &mut State, writes: Vec<Write>) {
        for write in writes {
            match write {
                Write::Group { name, new, .. } => match new {
                    Some(group) => {
                        st.groups.insert(name, group);
                    }
                    None => {
                        st.groups.remove(&name);
                    }
                },
                Write::Track { name, new, .. } => match new {
                    Some(track) => {
                        st.tracks.insert(name, track);
                    }
                    None => {
                        st.tracks.remove(&name);
                    }
                },
                Write::User { uuid, new, .. } => match new {
                    Some(user) => {
                        self.idx().note(&user);
                        if let Some(o) = st.online.get_mut(&uuid) {
                            o.user = user;
                        }
                    }
                    None => self.idx().forget(uuid),
                },
            }
        }
        self.rebuild_all(st);
    }

    /// Replaces groups, tracks and the cached online users with what storage holds. With
    /// `keep_previous`, a group or track whose file was found corrupt keeps its in-memory
    /// version (and is written back); an import passes `false`.
    fn reload_state(&self, st: &mut State, keep_previous: bool) -> PermsResult<()> {
        let prev = keep_previous.then_some((&st.groups, &st.tracks));
        let Loaded {
            groups,
            tracks,
            warnings,
        } = load_groups_and_tracks(self.storage.as_ref(), &self.settings.default_group, prev)?;
        self.add_warnings(warnings);
        let mut users = Vec::new();
        for (uuid, online) in &st.online {
            // A user the store no longer knows (replaced data) is back to the defaults.
            let user = self.stored_user(*uuid)?.unwrap_or_else(|| {
                User::new(*uuid, &online.user.name, &self.settings.default_group)
            });
            users.push(user);
        }
        st.groups = groups;
        st.tracks = tracks;
        for user in users {
            if let Some(o) = st.online.get_mut(&user.uuid) {
                o.user = user;
            }
        }
        self.rebuild_all(st);
        Ok(())
    }
}

/// Loads groups and tracks and makes sure the default group exists.
///
/// Corrupt files are set aside by the storage and reported by `drain_warnings`. With `prev`
/// (a reload), a group or track whose file was set aside keeps its previous in-memory version
/// and is written back, so a bad edit never empties a group. Without it (first load), a
/// corrupt `default` group becomes a new empty one, loudly reported: the nodes stay in the
/// set-aside file, never deleted. A quarantine is reported once, when it happens.
fn load_groups_and_tracks(
    storage: &dyn Storage,
    default: &str,
    prev: Option<(&GroupIndex, &BTreeMap<String, Track>)>,
) -> PermsResult<Loaded> {
    // Problems of earlier reads are not part of the decision below, but must not be lost.
    let mut warnings: Vec<String> = storage
        .drain_warnings()
        .into_iter()
        .map(|w| w.message)
        .collect();
    let mut groups: GroupIndex = storage
        .load_groups()?
        .into_iter()
        .map(|g| (g.name.clone(), g))
        .collect();
    let mut tracks: BTreeMap<String, Track> = storage
        .load_tracks()?
        .into_iter()
        .map(|t| (t.name.clone(), t))
        .collect();
    let mut restore_groups = Vec::new();
    let mut restore_tracks = Vec::new();
    for event in storage.drain_warnings() {
        warnings.push(event.message);
        match event.quarantined {
            Some((ItemKind::Group, name)) if !groups.contains_key(&name) => {
                if let Some(old) = prev.and_then(|(g, _)| g.get(&name)) {
                    groups.insert(name.clone(), old.clone());
                    restore_groups.push(name.clone());
                    warnings.push(format!(
                        "group {name}: its file was corrupt and was set aside; keeping the previous version in memory and writing it back (the set-aside file is kept)"
                    ));
                } else if name == default {
                    warnings.push(format!(
                        "group {name}: its file was corrupt and was set aside, so an EMPTY {default} group was created: its nodes (including deny nodes) are NOT active. They are still in the set-aside file next to it (<name>.json.corrupt-<seconds>): repair it, copy it back to {name}.json and run /perms reload"
                    ));
                } else {
                    warnings.push(format!(
                        "group {name}: its file was corrupt and was set aside, the group is not loaded; its nodes are still in the set-aside file"
                    ));
                }
            }
            Some((ItemKind::Track, name)) if !tracks.contains_key(&name) => {
                if let Some(old) = prev.and_then(|(_, t)| t.get(&name)) {
                    tracks.insert(name.clone(), old.clone());
                    restore_tracks.push(name.clone());
                    warnings.push(format!(
                        "track {name}: its file was corrupt and was set aside; keeping the previous version in memory and writing it back (the set-aside file is kept)"
                    ));
                } else {
                    warnings.push(format!(
                        "track {name}: its file was corrupt and was set aside, the track is not loaded"
                    ));
                }
            }
            _ => {}
        }
    }
    for name in restore_groups {
        if let Some(group) = groups.get(&name)
            && let Err(e) = storage.save_group(group)
        {
            warnings.push(format!("group {name}: could not write it back: {e}"));
        }
    }
    for name in restore_tracks {
        if let Some(track) = tracks.get(&name)
            && let Err(e) = storage.save_track(track)
        {
            warnings.push(format!("track {name}: could not write it back: {e}"));
        }
    }
    if !groups.contains_key(default) {
        let group = Group::new(default);
        storage.save_group(&group)?;
        groups.insert(group.name.clone(), group);
    }
    Ok(Loaded {
        groups,
        tracks,
        warnings,
    })
}

/// What a limited player (`limit_grants`) may do: it holds what its view allows and its own
/// weight is the highest weight of the groups it is in.
struct Limit {
    view: Arc<PlayerView>,
    own: i32,
}

impl Limit {
    /// Whether the player holds a node: its effective permission for exactly this key is
    /// true. A wildcard key is held through an entry for itself or for a wider wildcard
    /// (`a.b.*` through `a.*` or `*`); the most specific entry decides.
    fn holds(&self, key: &str) -> bool {
        let key = key.to_ascii_lowercase();
        let entries = &self.view.set.entries;
        if let Some(&value) = entries.get(&key) {
            return value;
        }
        if !is_wildcard(&key) {
            return self.view.set.check(&key) == Some(true);
        }
        covering_wildcards(&key)
            .iter()
            .find_map(|wider| entries.get(wider).copied())
            .unwrap_or(false)
    }

    fn check_grant(&self, key: &str) -> PermsResult<()> {
        if self.holds(key) {
            Ok(())
        } else {
            Err(PermsError::Limit(Violation::Grant {
                node: key.to_ascii_lowercase(),
            }))
        }
    }

    /// A parent group must be below the player's own weight. An unknown group passes (the
    /// edit reports it).
    fn check_parent(&self, groups: &GroupIndex, name: &str) -> PermsResult<()> {
        match groups.get(&name.to_ascii_lowercase()) {
            Some(g) if g.weight() >= self.own => Err(PermsError::Limit(Violation::Parent {
                group: name.to_ascii_lowercase(),
                weight: g.weight(),
                own: self.own,
            })),
            _ => Ok(()),
        }
    }

    fn check_weight(&self, weight: i32) -> PermsResult<()> {
        if weight > self.own {
            Err(PermsError::Limit(Violation::Weight {
                weight,
                own: self.own,
            }))
        } else {
            Ok(())
        }
    }

    /// A node about to be set by the player.
    fn check_node(&self, groups: &GroupIndex, node: &Node) -> PermsResult<()> {
        match node.kind() {
            NodeKind::Permission(key) => self.check_grant(key),
            NodeKind::Parent(group) => self.check_parent(groups, group),
            NodeKind::Weight(weight) => self.check_weight(weight),
            _ => Ok(()),
        }
    }

    /// A node about to be removed by the player: permissions must be held.
    fn check_removed(&self, node: &Node) -> PermsResult<()> {
        match node.kind() {
            NodeKind::Permission(key) => self.check_grant(key),
            _ => Ok(()),
        }
    }
}

/// The highest weight of the groups a user is in or inherits from in any context (the primary
/// group, `group.<x>` nodes and the default group, with their parents).
fn user_top_weight(groups: &GroupIndex, default: &str, user: &User) -> i32 {
    fn parents(nodes: &[Node]) -> impl Iterator<Item = String> + '_ {
        nodes
            .iter()
            .filter(|n| n.value)
            .filter_map(|n| match n.kind() {
                NodeKind::Parent(p) => Some(p.to_ascii_lowercase()),
                _ => None,
            })
    }
    let mut stack: Vec<String> = parents(&user.nodes).collect();
    stack.push(user.primary_group.to_ascii_lowercase());
    stack.push(default.to_owned());
    let mut seen: HashSet<String> = HashSet::new();
    let mut top: Option<i32> = None;
    while let Some(name) = stack.pop() {
        let Some(group) = groups.get(&name) else {
            continue;
        };
        if !seen.insert(name) {
            continue;
        }
        top = Some(top.map_or(group.weight(), |t| t.max(group.weight())));
        stack.extend(parents(&group.nodes));
    }
    top.unwrap_or(0)
}

/// Lower-cases a group or track name and validates it.
fn norm_name(kind: &str, name: &str) -> PermsResult<String> {
    let lower = name.to_ascii_lowercase();
    if !valid_name(&lower) {
        return Err(PermsError::Invalid(format!(
            "invalid {kind} name {name:?}: use 1 to 64 characters of a-z, 0-9, '_' and '-'"
        )));
    }
    Ok(lower)
}

fn not_found_group(name: &str) -> PermsError {
    PermsError::NotFound(format!("group {name}"))
}

fn not_found_track(name: &str) -> PermsError {
    PermsError::NotFound(format!("track {name}"))
}

fn not_found_user(uuid: u128) -> PermsError {
    PermsError::NotFound(format!("user {}", format_uuid(uuid)))
}

/// Summaries of users, sorted by name then UUID.
fn summaries<'a>(users: impl Iterator<Item = &'a User>) -> Vec<UserSummary> {
    let mut list: Vec<UserSummary> = users
        .map(|u| UserSummary {
            uuid: u.uuid,
            name: u.name.clone(),
            primary_group: u.primary_group.clone(),
        })
        .collect();
    sort_summaries(&mut list);
    list
}

/// Sorts by name (ignoring case), then UUID.
fn sort_summaries(list: &mut [UserSummary]) {
    list.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then(a.uuid.cmp(&b.uuid))
    });
}

/// Removes every `group.<name>` node (any value). Returns whether something went.
fn remove_parents_to(nodes: &mut Vec<Node>, name: &str) -> bool {
    let before = nodes.len();
    nodes.retain(|n| !is_parent_of(n, name));
    nodes.len() != before
}

/// Points every `group.<from>` node at `to`. Returns whether something changed.
fn rewrite_parents(nodes: &mut [Node], from: &str, to: &str) -> bool {
    let mut changed = false;
    for node in nodes.iter_mut().filter(|n| is_parent_of(n, from)) {
        node.key = format!("group.{to}");
        changed = true;
    }
    changed
}

fn is_parent_of(node: &Node, name: &str) -> bool {
    matches!(node.kind(), NodeKind::Parent(p) if p.eq_ignore_ascii_case(name))
}

/// Sets a node following the temporary-node rules of the module doc.
fn apply_node(nodes: &mut Vec<Node>, node: Node, mode: TempMode, now: i64) -> (SetOutcome, bool) {
    let Some(index) = nodes.iter().position(|n| n.same_entry(&node)) else {
        nodes.push(node);
        return (SetOutcome::Added, true);
    };
    let Some(new_expiry) = node.expiry_ms else {
        // A permanent node replaces the entry whatever the mode.
        if nodes[index] == node {
            return (SetOutcome::Unchanged, false);
        }
        nodes[index] = node;
        return (SetOutcome::Replaced, true);
    };
    let live_temporary = nodes[index].expiry_ms.filter(|at| *at > now);
    match live_temporary {
        None => {
            // A permanent entry (or one that has expired already).
            if mode == TempMode::Deny && nodes[index].expiry_ms.is_none() {
                return (SetOutcome::Denied, false);
            }
            nodes[index] = node;
            (SetOutcome::Replaced, true)
        }
        Some(old_expiry) => match mode {
            TempMode::Deny => (SetOutcome::Denied, false),
            TempMode::Replace => {
                if new_expiry > old_expiry {
                    nodes[index] = node;
                    (SetOutcome::Replaced, true)
                } else {
                    (SetOutcome::Unchanged, false)
                }
            }
            TempMode::Accumulate => {
                let added = new_expiry.saturating_sub(now).max(0);
                let total = old_expiry.saturating_add(added);
                let mut node = node;
                node.expiry_ms = Some(total);
                if nodes[index] == node {
                    return (SetOutcome::Unchanged, false);
                }
                nodes[index] = node;
                (SetOutcome::Extended(total), true)
            }
        },
    }
}

/// One promote or demote step on a user (a copy; the caller saves it).
fn shift_user(
    user: &mut User,
    track: &Track,
    up: bool,
    default: &str,
    now: i64,
) -> PermsResult<(Moved, bool)> {
    let on_track = |group: &String| {
        user.nodes.iter().any(|n| {
            n.value
                && n.context.is_global()
                && !n.is_expired(now)
                && matches!(n.kind(), NodeKind::Parent(p) if p == group)
        })
    };
    let current = track
        .groups
        .iter()
        .enumerate()
        .filter(|(_, g)| on_track(g))
        .map(|(i, _)| i)
        .max();
    // The group to move to; `None` for a demotion out of the track.
    let target: Option<String> = if up {
        let next = current.map_or(0, |i| i + 1);
        match track.groups.get(next) {
            Some(group) => Some(group.clone()),
            None if track.groups.is_empty() => {
                return Err(PermsError::Invalid(format!(
                    "track {} has no groups",
                    track.name
                )));
            }
            None => return Ok((Moved::AtEnd, false)),
        }
    } else {
        let Some(i) = current else {
            return Err(PermsError::Invalid(format!(
                "the user is not on track {}",
                track.name
            )));
        };
        i.checked_sub(1).and_then(|p| track.groups.get(p)).cloned()
    };
    let from = current.and_then(|i| track.groups.get(i)).cloned();
    user.nodes.retain(|n| {
        !(n.context.is_global()
            && matches!(n.kind(), NodeKind::Parent(p) if track.groups.iter().any(|g| g == p)))
    });
    let to = match target {
        Some(group) => {
            user.nodes.push(Node::parent(&group));
            group
        }
        None => default.to_owned(),
    };
    user.primary_group.clone_from(&to);
    Ok((Moved::To { from, to }, true))
}

/// The nodes of a user in priority order. Every user inherits the default group implicitly:
/// when the user does not reach it already, a synthetic `group.<default>` parent is added after
/// the user's own nodes for the walk (it is not stored and not part of the result).
fn flatten_for_user(
    groups: &GroupIndex,
    default: &str,
    user: &User,
    ctx: &ContextSet,
    now: i64,
) -> Vec<ResolvedNode> {
    let plain = flatten(&user.nodes, "user", groups, ctx, now);
    let default_source = format!("group:{default}");
    if !groups.contains_key(default) || plain.iter().any(|r| r.source == default_source) {
        return plain;
    }
    let synthetic = Node::parent(default);
    let mut own = user.nodes.clone();
    own.push(synthetic.clone());
    let mut resolved = flatten(&own, "user", groups, ctx, now);
    if let Some(pos) = resolved
        .iter()
        .rposition(|r| r.depth == 0 && r.node == synthetic)
    {
        resolved.remove(pos);
    }
    resolved
}

/// Every group the user inherits from (directly or not), including the implicit default group.
fn reachable_groups(
    groups: &GroupIndex,
    default: &str,
    user: &User,
    ctx: &ContextSet,
    now: i64,
) -> Vec<String> {
    fn parents_of<'a>(
        nodes: &'a [Node],
        ctx: &'a ContextSet,
        now: i64,
    ) -> impl Iterator<Item = String> + 'a {
        nodes
            .iter()
            .filter(move |n| n.value && !n.is_expired(now) && n.context.applies_in(ctx))
            .filter_map(|n| match n.kind() {
                NodeKind::Parent(p) => Some(p.to_ascii_lowercase()),
                _ => None,
            })
    }
    let mut seen: Vec<String> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = parents_of(&user.nodes, ctx, now).collect();
    stack.push(default.to_owned());
    while let Some(name) = stack.pop() {
        let Some(group) = groups.get(&name) else {
            continue;
        };
        if !known.insert(name.clone()) {
            continue;
        }
        stack.extend(parents_of(&group.nodes, ctx, now));
        seen.push(name);
    }
    seen
}

/// Builds the view of one user.
fn build_view(
    groups: &GroupIndex,
    default: &str,
    user: &User,
    ctx: ContextSet,
    now: i64,
) -> PlayerView {
    let resolved = flatten_for_user(groups, default, user, &ctx, now);
    let set = EffectiveSet::build(&resolved);
    // A primary group that no longer exists (data replaced behind our back) shows as default.
    let primary = if groups.contains_key(&user.primary_group) {
        user.primary_group.clone()
    } else {
        default.to_owned()
    };
    let mut others: Vec<(i32, String)> = reachable_groups(groups, default, user, &ctx, now)
        .into_iter()
        .filter(|name| *name != primary)
        .map(|name| (groups.get(&name).map_or(0, Group::weight), name))
        .collect();
    others.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut names = vec![primary.clone()];
    names.extend(others.into_iter().map(|(_, name)| name));
    PlayerView {
        uuid: user.uuid,
        name: user.name.clone(),
        context: ctx,
        set,
        groups: names,
        primary_group: primary,
        prefix: meta::prefix(&resolved),
        suffix: meta::suffix(&resolved),
        meta: meta::all_meta(&resolved),
    }
}

/// Parses a UUID given as 32 hex digits, with or without dashes.
pub fn parse_uuid(text: &str) -> PermsResult<u128> {
    let invalid = || PermsError::Invalid(format!("{text} is not a UUID"));
    let hex: String = if text.len() == 36 {
        // Dashes only at their usual places (8-4-4-4-12).
        let dashes = [8, 13, 18, 23];
        let well_formed = text
            .bytes()
            .enumerate()
            .all(|(i, b)| (b == b'-') == dashes.contains(&i));
        if !well_formed {
            return Err(invalid());
        }
        text.chars().filter(|c| *c != '-').collect()
    } else {
        text.to_owned()
    };
    // `from_str_radix` would also take a leading `+`, so check the digits ourselves.
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    u128::from_str_radix(&hex, 16).map_err(|_| invalid())
}

/// A UUID as 32 lower-case hex digits.
pub fn format_uuid(uuid: u128) -> String {
    format!("{uuid:032x}")
}

#[cfg(test)]
mod edge_tests;

#[cfg(test)]
mod index_tests;

#[cfg(test)]
mod limit_tests;

#[cfg(test)]
mod write_tests;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize};

    use super::*;
    use crate::storage::memory::MemoryStorage;

    const A: u128 = 0xa;
    const B: u128 = 0xb;
    const T0: i64 = 1_000;

    struct Fx {
        svc: PermsService,
        store: Arc<MemoryStorage>,
        now: Arc<AtomicI64>,
    }

    impl Fx {
        fn advance(&self, ms: i64) {
            self.now.fetch_add(ms, Ordering::SeqCst);
        }
        fn now(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }
    }

    fn settings() -> ServiceSettings {
        ServiceSettings {
            server: "main".to_owned(),
            default_group: "default".to_owned(),
            limit_grants: false,
        }
    }

    fn clock_of(now: &Arc<AtomicI64>) -> Clock {
        let now = Arc::clone(now);
        Arc::new(move || now.load(Ordering::SeqCst))
    }

    fn fx() -> Fx {
        let store = Arc::new(MemoryStorage::new());
        let now = Arc::new(AtomicI64::new(T0));
        let svc = PermsService::new(store.clone(), settings(), clock_of(&now)).expect("new");
        Fx { svc, store, now }
    }

    fn grp(name: &str) -> HolderRef {
        HolderRef::Group(name.to_owned())
    }

    fn usr(uuid: u128) -> HolderRef {
        HolderRef::User(uuid)
    }

    fn global() -> ContextSet {
        ContextSet::global()
    }

    fn join(fx: &Fx, uuid: u128, name: &str) {
        fx.svc.player_joined(uuid, name, global()).expect("join");
    }

    fn allow(fx: &Fx, holder: &HolderRef, key: &str, value: bool) {
        fx.svc
            .set_node(holder, Node::permission(key, value), TempMode::Replace)
            .expect("set node");
    }

    fn parent(fx: &Fx, holder: &HolderRef, group: &str) {
        fx.svc
            .add_parent(holder, group, global(), None, TempMode::Replace)
            .expect("add parent");
    }

    fn groups(fx: &Fx, names: &[&str]) {
        for name in names {
            fx.svc.create_group(name).expect("create group");
        }
    }

    // --- failing storage ------------------------------------------------------------------

    struct Flaky {
        inner: MemoryStorage,
        fail: AtomicBool,
    }

    impl Flaky {
        fn gate(&self) -> PermsResult<()> {
            if self.fail.load(Ordering::SeqCst) {
                Err(PermsError::Storage("disk full".to_owned()))
            } else {
                Ok(())
            }
        }
    }

    impl Storage for Flaky {
        fn load_groups(&self) -> PermsResult<Vec<Group>> {
            self.inner.load_groups()
        }
        fn save_group(&self, group: &Group) -> PermsResult<()> {
            self.gate()?;
            self.inner.save_group(group)
        }
        fn delete_group(&self, name: &str) -> PermsResult<()> {
            self.gate()?;
            self.inner.delete_group(name)
        }
        fn load_tracks(&self) -> PermsResult<Vec<Track>> {
            self.inner.load_tracks()
        }
        fn save_track(&self, track: &Track) -> PermsResult<()> {
            self.gate()?;
            self.inner.save_track(track)
        }
        fn delete_track(&self, name: &str) -> PermsResult<()> {
            self.gate()?;
            self.inner.delete_track(name)
        }
        fn load_user(&self, uuid: u128) -> PermsResult<Option<User>> {
            self.inner.load_user(uuid)
        }
        fn save_user(&self, user: &User) -> PermsResult<()> {
            self.gate()?;
            self.inner.save_user(user)
        }
        fn delete_user(&self, uuid: u128) -> PermsResult<()> {
            self.gate()?;
            self.inner.delete_user(uuid)
        }
        fn list_users(&self) -> PermsResult<Vec<UserSummary>> {
            self.inner.list_users()
        }
        fn export(&self) -> PermsResult<Bundle> {
            self.inner.export()
        }
        fn import(&self, bundle: &Bundle) -> PermsResult<()> {
            self.gate()?;
            self.inner.import(bundle)
        }
    }

    fn flaky() -> (PermsService, Arc<Flaky>) {
        let store = Arc::new(Flaky {
            inner: MemoryStorage::new(),
            fail: AtomicBool::new(false),
        });
        let now = Arc::new(AtomicI64::new(T0));
        let svc = PermsService::new(store.clone(), settings(), clock_of(&now)).expect("new");
        (svc, store)
    }

    // --- start and settings ---------------------------------------------------------------

    #[test]
    fn new_creates_the_default_group() {
        let fx = fx();
        assert_eq!(fx.svc.group_names(), vec!["default"]);
        assert!(
            fx.store
                .load_groups()
                .expect("load")
                .iter()
                .any(|g| g.name == "default")
        );
    }

    #[test]
    fn new_keeps_existing_data() {
        let store = Arc::new(MemoryStorage::new());
        let mut vip = Group::new("vip");
        vip.nodes.push(Node::permission("a.b", true));
        store.save_group(&vip).expect("save");
        store.save_track(&Track::new("ranks")).expect("save");
        let now = Arc::new(AtomicI64::new(T0));
        let svc = PermsService::new(store, settings(), clock_of(&now)).expect("new");
        assert_eq!(svc.group("VIP"), Some(vip));
        assert_eq!(svc.track_names(), vec!["ranks"]);
        assert!(svc.group("default").is_some());
    }

    #[test]
    fn invalid_default_group_is_rejected() {
        let store = Arc::new(MemoryStorage::new());
        let now = Arc::new(AtomicI64::new(T0));
        let bad = ServiceSettings {
            server: "main".to_owned(),
            default_group: "not valid".to_owned(),
            limit_grants: false,
        };
        assert!(matches!(
            PermsService::new(store, bad, clock_of(&now)),
            Err(PermsError::Invalid(_))
        ));
    }

    #[test]
    fn settings_are_returned() {
        let fx = fx();
        assert_eq!(fx.svc.settings().server, "main");
        assert_eq!(fx.svc.settings().default_group, "default");
    }

    // --- groups ---------------------------------------------------------------------------

    #[test]
    fn create_group_lowercases_and_saves() {
        let fx = fx();
        fx.svc.create_group("Admin").expect("create");
        assert!(fx.svc.group("admin").is_some());
        assert!(
            fx.store
                .load_groups()
                .expect("load")
                .iter()
                .any(|g| g.name == "admin")
        );
    }

    #[test]
    fn create_group_twice_fails() {
        let fx = fx();
        groups(&fx, &["a"]);
        assert!(matches!(
            fx.svc.create_group("A"),
            Err(PermsError::AlreadyExists(_))
        ));
    }

    #[test]
    fn create_group_with_bad_name_fails() {
        let fx = fx();
        for name in ["", "a b", "a/b", "../x", &"x".repeat(65)] {
            assert!(
                matches!(fx.svc.create_group(name), Err(PermsError::Invalid(_))),
                "{name}"
            );
        }
    }

    #[test]
    fn delete_group_removes_it() {
        let fx = fx();
        groups(&fx, &["a"]);
        fx.svc.delete_group("a").expect("delete");
        assert!(fx.svc.group("a").is_none());
        assert!(
            !fx.store
                .load_groups()
                .expect("load")
                .iter()
                .any(|g| g.name == "a")
        );
    }

    #[test]
    fn delete_unknown_group_is_not_found() {
        let fx = fx();
        assert!(matches!(
            fx.svc.delete_group("nope"),
            Err(PermsError::NotFound(_))
        ));
    }

    #[test]
    fn default_group_cannot_be_deleted_or_renamed() {
        let fx = fx();
        assert!(matches!(
            fx.svc.delete_group("Default"),
            Err(PermsError::Invalid(_))
        ));
        assert!(matches!(
            fx.svc.rename_group("default", "x"),
            Err(PermsError::Invalid(_))
        ));
        assert!(fx.svc.group("default").is_some());
    }

    #[test]
    fn delete_group_cleans_references() {
        let fx = fx();
        groups(&fx, &["staff", "mod"]);
        parent(&fx, &grp("mod"), "staff");
        fx.svc.create_track("ranks").expect("track");
        fx.svc.track_add("ranks", "staff", None).expect("add");
        fx.svc.track_add("ranks", "mod", None).expect("add");
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "staff");
        fx.svc.set_primary_group(A, "staff").expect("primary");
        // An offline user as well.
        let mut offline = User::new(B, "Bob", "staff");
        offline.nodes.push(Node::parent("staff"));
        fx.store.save_user(&offline).expect("save");

        fx.svc.delete_group("staff").expect("delete");

        assert!(fx.svc.own_nodes(&grp("mod")).expect("nodes").is_empty());
        assert_eq!(fx.svc.track("ranks").expect("track").groups, vec!["mod"]);
        let alice = fx.svc.user(A).expect("user").expect("exists");
        assert!(alice.nodes.is_empty());
        assert_eq!(alice.primary_group, "default");
        assert_eq!(fx.svc.view(A).expect("view").primary_group, "default");
        let bob = fx.store.load_user(B).expect("load").expect("exists");
        assert!(bob.nodes.is_empty());
        assert_eq!(bob.primary_group, "default");
    }

    #[test]
    fn rename_group_updates_everything() {
        let fx = fx();
        groups(&fx, &["staff", "mod"]);
        allow(&fx, &grp("staff"), "a.b", true);
        parent(&fx, &grp("mod"), "staff");
        fx.svc.create_track("ranks").expect("track");
        fx.svc.track_add("ranks", "staff", None).expect("add");
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "staff");
        fx.svc.set_primary_group(A, "staff").expect("primary");
        let mut offline = User::new(B, "Bob", "staff");
        offline.nodes.push(Node::parent("staff"));
        fx.store.save_user(&offline).expect("save");

        fx.svc.rename_group("Staff", "team").expect("rename");

        assert!(fx.svc.group("staff").is_none());
        assert_eq!(
            fx.svc.group("team").expect("team").nodes,
            vec![Node::permission("a.b", true)]
        );
        assert_eq!(
            fx.svc.own_nodes(&grp("mod")).expect("nodes"),
            vec![Node::parent("team")]
        );
        assert_eq!(fx.svc.track("ranks").expect("track").groups, vec!["team"]);
        let alice = fx.store.load_user(A).expect("load").expect("exists");
        assert_eq!(alice.primary_group, "team");
        assert_eq!(alice.nodes, vec![Node::parent("team")]);
        let bob = fx.store.load_user(B).expect("load").expect("exists");
        assert_eq!(bob.primary_group, "team");
        assert_eq!(bob.nodes, vec![Node::parent("team")]);
        assert_eq!(fx.svc.check(A, "a.b"), Some(true));
        assert_eq!(fx.svc.view(A).expect("view").groups[0], "team");
        assert!(
            !fx.store
                .load_groups()
                .expect("load")
                .iter()
                .any(|g| g.name == "staff")
        );
    }

    #[test]
    fn rename_group_errors() {
        let fx = fx();
        groups(&fx, &["a", "b"]);
        assert!(matches!(
            fx.svc.rename_group("a", "b"),
            Err(PermsError::AlreadyExists(_))
        ));
        assert!(matches!(
            fx.svc.rename_group("zz", "c"),
            Err(PermsError::NotFound(_))
        ));
        assert!(matches!(
            fx.svc.rename_group("a", "bad name"),
            Err(PermsError::Invalid(_))
        ));
    }

    #[test]
    fn clone_group_copies_nodes() {
        let fx = fx();
        groups(&fx, &["a"]);
        allow(&fx, &grp("a"), "x.y", true);
        fx.svc.set_weight("a", 5).expect("weight");
        fx.svc.clone_group("a", "b").expect("clone");
        let b = fx.svc.group("b").expect("b");
        assert_eq!(b.name, "b");
        assert_eq!(b.nodes, fx.svc.group("a").expect("a").nodes);
        assert_eq!(b.weight(), 5);
        assert!(matches!(
            fx.svc.clone_group("a", "b"),
            Err(PermsError::AlreadyExists(_))
        ));
        assert!(matches!(
            fx.svc.clone_group("nope", "c"),
            Err(PermsError::NotFound(_))
        ));
    }

    #[test]
    fn weight_and_display_name_are_set_and_replaced() {
        let fx = fx();
        groups(&fx, &["a"]);
        fx.svc.set_weight("a", 10).expect("weight");
        fx.svc.set_weight("a", 20).expect("weight");
        fx.svc
            .set_display_name("a", Some("  The A  "))
            .expect("name");
        let group = fx.svc.group("a").expect("a");
        assert_eq!(group.weight(), 20);
        assert_eq!(group.nodes.len(), 2);
        assert_eq!(group.display_name(), "The A");
        fx.svc.set_display_name("a", None).expect("name");
        assert_eq!(fx.svc.group("a").expect("a").display_name(), "a");
        fx.svc.set_weight("a", 0).expect("weight");
        assert!(fx.svc.group("a").expect("a").nodes.is_empty());
        assert!(matches!(
            fx.svc.set_weight("zz", 1),
            Err(PermsError::NotFound(_))
        ));
        assert!(fx.svc.set_display_name("a", Some(&"x".repeat(65))).is_err());
    }

    // --- joining and views ----------------------------------------------------------------

    #[test]
    fn join_creates_a_default_user() {
        let fx = fx();
        join(&fx, A, "Alice");
        let user = fx.store.load_user(A).expect("load").expect("saved");
        assert_eq!(user.name, "Alice");
        assert_eq!(user.primary_group, "default");
        assert_eq!(fx.svc.online_uuids(), vec![A]);
        let view = fx.svc.view(A).expect("view");
        assert_eq!(view.name, "Alice");
        assert_eq!(view.groups, vec!["default"]);
        assert_eq!(view.context.server.as_deref(), Some("main"));
    }

    #[test]
    fn join_updates_a_changed_name() {
        let fx = fx();
        join(&fx, A, "Alice");
        fx.svc.player_left(A);
        join(&fx, A, "Alicia");
        assert_eq!(
            fx.store.load_user(A).expect("load").expect("user").name,
            "Alicia"
        );
        assert_eq!(
            fx.svc
                .find_user_by_name("alicia")
                .expect("find")
                .expect("some")
                .uuid,
            A
        );
    }

    #[test]
    fn join_sweeps_expired_nodes_of_that_user() {
        let fx = fx();
        let mut user = User::new(A, "Alice", "default");
        user.nodes
            .push(Node::permission("old", true).expiring_at(500));
        user.nodes.push(Node::permission("new", true));
        fx.store.save_user(&user).expect("save");
        join(&fx, A, "Alice");
        assert_eq!(
            fx.store
                .load_user(A)
                .expect("load")
                .expect("user")
                .nodes
                .len(),
            1
        );
        assert_eq!(fx.svc.check(A, "old"), None);
        assert_eq!(fx.svc.check(A, "new"), Some(true));
    }

    #[test]
    fn join_repairs_an_unknown_primary_group() {
        let fx = fx();
        fx.store
            .save_user(&User::new(A, "Alice", "gone"))
            .expect("save");
        join(&fx, A, "Alice");
        assert_eq!(fx.svc.view(A).expect("view").primary_group, "default");
    }

    #[test]
    fn player_left_drops_the_view() {
        let fx = fx();
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "a", true);
        fx.svc.player_left(A);
        assert!(fx.svc.view(A).is_none());
        assert_eq!(fx.svc.check(A, "a"), None);
        assert!(fx.svc.online_uuids().is_empty());
    }

    // --- checks and inheritance -----------------------------------------------------------

    #[test]
    fn unknown_player_and_unknown_node_have_no_opinion() {
        let fx = fx();
        assert_eq!(fx.svc.check(A, "a.b"), None);
        join(&fx, A, "Alice");
        assert_eq!(fx.svc.check(A, "a.b"), None);
    }

    #[test]
    fn user_nodes_allow_and_deny() {
        let fx = fx();
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "a.b", true);
        allow(&fx, &usr(A), "a.c", false);
        assert_eq!(fx.svc.check(A, "a.b"), Some(true));
        assert_eq!(fx.svc.check(A, "A.B"), Some(true));
        assert_eq!(fx.svc.check(A, "a.c"), Some(false));
    }

    #[test]
    fn permissions_are_inherited_from_parents_and_grandparents() {
        let fx = fx();
        groups(&fx, &["mod", "admin"]);
        allow(&fx, &grp("mod"), "kick", true);
        allow(&fx, &grp("admin"), "ban", true);
        parent(&fx, &grp("admin"), "mod");
        join(&fx, A, "Alice");
        assert_eq!(fx.svc.check(A, "ban"), None);
        parent(&fx, &usr(A), "admin");
        assert_eq!(fx.svc.check(A, "ban"), Some(true));
        assert_eq!(fx.svc.check(A, "kick"), Some(true));
    }

    #[test]
    fn group_edits_reach_online_players() {
        let fx = fx();
        groups(&fx, &["vip"]);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "vip");
        assert_eq!(fx.svc.check(A, "fly"), None);
        allow(&fx, &grp("vip"), "fly", true);
        assert_eq!(fx.svc.check(A, "fly"), Some(true));
        fx.svc
            .unset_node(&grp("vip"), "fly", &global(), false)
            .expect("unset");
        assert_eq!(fx.svc.check(A, "fly"), None);
    }

    #[test]
    fn default_group_is_inherited_implicitly() {
        let fx = fx();
        allow(&fx, &grp("default"), "chat", true);
        join(&fx, A, "Alice");
        assert_eq!(fx.svc.check(A, "chat"), Some(true));
        assert!(fx.svc.own_nodes(&usr(A)).expect("nodes").is_empty());
        let resolved = fx.svc.resolved_nodes(&usr(A), &global()).expect("resolved");
        assert!(resolved.iter().all(|r| r.source != "user"));
        assert!(resolved.iter().any(|r| r.source == "group:default"));
    }

    #[test]
    fn default_group_has_lowest_priority_among_equal_weights() {
        let fx = fx();
        groups(&fx, &["vip"]);
        allow(&fx, &grp("default"), "chat", false);
        allow(&fx, &grp("vip"), "chat", true);
        fx.svc.set_weight("vip", 1).expect("weight");
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "vip");
        assert_eq!(fx.svc.check(A, "chat"), Some(true));
    }

    #[test]
    fn explicit_default_parent_does_not_duplicate() {
        let fx = fx();
        allow(&fx, &grp("default"), "chat", true);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "default");
        let resolved = fx.svc.resolved_nodes(&usr(A), &global()).expect("resolved");
        let count = resolved
            .iter()
            .filter(|r| r.source == "group:default")
            .count();
        assert_eq!(count, 1);
        assert_eq!(fx.svc.view(A).expect("view").groups, vec!["default"]);
    }

    #[test]
    fn wildcards_work_through_groups() {
        let fx = fx();
        groups(&fx, &["admin"]);
        allow(&fx, &grp("admin"), "worldedit.*", true);
        allow(&fx, &grp("admin"), "worldedit.nuke", false);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "admin");
        assert_eq!(fx.svc.check(A, "worldedit.copy"), Some(true));
        assert_eq!(fx.svc.check(A, "worldedit.nuke"), Some(false));
        assert_eq!(fx.svc.check(A, "other"), None);
    }

    #[test]
    fn user_negation_beats_group_allow() {
        let fx = fx();
        groups(&fx, &["vip"]);
        allow(&fx, &grp("vip"), "fly", true);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "vip");
        allow(&fx, &usr(A), "fly", false);
        assert_eq!(fx.svc.check(A, "fly"), Some(false));
    }

    #[test]
    fn user_exact_beats_group_wildcard() {
        let fx = fx();
        groups(&fx, &["admin"]);
        allow(&fx, &grp("admin"), "*", true);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "admin");
        allow(&fx, &usr(A), "secret", false);
        assert_eq!(fx.svc.check(A, "secret"), Some(false));
        assert_eq!(fx.svc.check(A, "anything"), Some(true));
    }

    #[test]
    fn heavier_parent_wins_a_conflict() {
        let fx = fx();
        groups(&fx, &["light", "heavy"]);
        allow(&fx, &grp("light"), "x", true);
        allow(&fx, &grp("heavy"), "x", false);
        fx.svc.set_weight("heavy", 50).expect("weight");
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "light");
        parent(&fx, &usr(A), "heavy");
        assert_eq!(fx.svc.check(A, "x"), Some(false));
        fx.svc.set_weight("light", 100).expect("weight");
        assert_eq!(fx.svc.check(A, "x"), Some(true));
    }

    #[test]
    fn negated_parent_node_does_not_inherit() {
        let fx = fx();
        groups(&fx, &["vip"]);
        allow(&fx, &grp("vip"), "fly", true);
        join(&fx, A, "Alice");
        fx.svc
            .set_node(&usr(A), Node::new("group.vip", false), TempMode::Replace)
            .expect("set");
        assert_eq!(fx.svc.check(A, "fly"), None);
    }

    // --- parents --------------------------------------------------------------------------

    #[test]
    fn parent_cycles_are_refused() {
        let fx = fx();
        groups(&fx, &["a", "b", "c"]);
        parent(&fx, &grp("a"), "b");
        parent(&fx, &grp("b"), "c");
        let result = fx
            .svc
            .add_parent(&grp("c"), "a", global(), None, TempMode::Replace);
        assert!(matches!(result, Err(PermsError::Cycle(_))));
        assert!(fx.svc.own_nodes(&grp("c")).expect("nodes").is_empty());
        // Also through set_node with a parent key.
        let result = fx
            .svc
            .set_node(&grp("c"), Node::parent("a"), TempMode::Replace);
        assert!(matches!(result, Err(PermsError::Cycle(_))));
    }

    #[test]
    fn a_group_cannot_be_its_own_parent() {
        let fx = fx();
        groups(&fx, &["a"]);
        let result = fx
            .svc
            .add_parent(&grp("a"), "A", global(), None, TempMode::Replace);
        assert!(matches!(result, Err(PermsError::Cycle(_))));
        assert!(matches!(
            fx.svc.set_parent(&grp("a"), "a", &global()),
            Err(PermsError::Cycle(_))
        ));
    }

    #[test]
    fn add_parent_to_unknown_group_is_not_found() {
        let fx = fx();
        join(&fx, A, "Alice");
        let result = fx
            .svc
            .add_parent(&usr(A), "ghost", global(), None, TempMode::Replace);
        assert!(matches!(result, Err(PermsError::NotFound(_))));
        let result = fx
            .svc
            .add_parent(&grp("ghost"), "default", global(), None, TempMode::Replace);
        assert!(matches!(result, Err(PermsError::NotFound(_))));
    }

    #[test]
    fn remove_parent_reports_whether_it_existed() {
        let fx = fx();
        groups(&fx, &["vip"]);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "vip");
        assert!(
            fx.svc
                .remove_parent(&usr(A), "VIP", &global(), false)
                .expect("remove")
        );
        assert!(
            !fx.svc
                .remove_parent(&usr(A), "vip", &global(), false)
                .expect("remove")
        );
        assert_eq!(fx.svc.view(A).expect("view").groups, vec!["default"]);
    }

    #[test]
    fn set_parent_replaces_other_parents_in_the_context() {
        let fx = fx();
        groups(&fx, &["a", "b", "c"]);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "a");
        parent(&fx, &usr(A), "b");
        let world = ContextSet {
            world: Some("nether".into()),
            ..Default::default()
        };
        fx.svc
            .add_parent(&usr(A), "a", world.clone(), None, TempMode::Replace)
            .expect("add");
        fx.svc
            .set_parent(&usr(A), "c", &global())
            .expect("set parent");
        let nodes = fx.svc.own_nodes(&usr(A)).expect("nodes");
        assert_eq!(nodes.len(), 2);
        assert!(nodes.contains(&Node::parent("c")));
        assert!(nodes.contains(&Node::parent("a").in_context(world)));
        assert_eq!(fx.svc.view(A).expect("view").primary_group, "c");
        // Setting the same parent again changes nothing.
        fx.svc.set_parent(&usr(A), "c", &global()).expect("again");
        assert_eq!(fx.svc.own_nodes(&usr(A)).expect("nodes").len(), 2);
    }

    #[test]
    fn set_parent_on_a_group_keeps_other_nodes() {
        let fx = fx();
        groups(&fx, &["a", "b", "c"]);
        allow(&fx, &grp("a"), "x", true);
        parent(&fx, &grp("a"), "b");
        fx.svc
            .set_parent(&grp("a"), "c", &global())
            .expect("set parent");
        let nodes = fx.svc.own_nodes(&grp("a")).expect("nodes");
        assert!(nodes.contains(&Node::permission("x", true)));
        assert!(nodes.contains(&Node::parent("c")));
        assert!(!nodes.contains(&Node::parent("b")));
    }

    #[test]
    fn primary_group_rules() {
        let fx = fx();
        groups(&fx, &["vip"]);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "vip");
        assert!(matches!(
            fx.svc.set_primary_group(A, "ghost"),
            Err(PermsError::NotFound(_))
        ));
        assert!(matches!(
            fx.svc.set_primary_group(B, "vip"),
            Err(PermsError::NotFound(_))
        ));
        fx.svc.set_primary_group(A, "VIP").expect("primary");
        let view = fx.svc.view(A).expect("view");
        assert_eq!(view.primary_group, "vip");
        assert_eq!(view.groups, vec!["vip", "default"]);
        assert_eq!(
            fx.store
                .load_user(A)
                .expect("load")
                .expect("user")
                .primary_group,
            "vip"
        );
    }

    #[test]
    fn view_groups_list_primary_first_then_by_weight() {
        let fx = fx();
        groups(&fx, &["low", "mid", "high"]);
        fx.svc.set_weight("mid", 10).expect("weight");
        fx.svc.set_weight("high", 20).expect("weight");
        join(&fx, A, "Alice");
        for g in ["low", "mid", "high"] {
            parent(&fx, &usr(A), g);
        }
        fx.svc.set_primary_group(A, "low").expect("primary");
        assert_eq!(
            fx.svc.view(A).expect("view").groups,
            vec!["low", "high", "mid", "default"]
        );
    }

    // --- meta -----------------------------------------------------------------------------

    #[test]
    fn prefix_suffix_and_meta_come_from_the_view() {
        let fx = fx();
        groups(&fx, &["admin"]);
        fx.svc
            .set_node(
                &grp("admin"),
                Node::prefix(10, "[Admin] "),
                TempMode::Replace,
            )
            .expect("prefix");
        fx.svc
            .set_node(&grp("admin"), Node::suffix(5, "*"), TempMode::Replace)
            .expect("suffix");
        fx.svc
            .set_node(&grp("admin"), Node::meta("rank", "boss"), TempMode::Replace)
            .expect("meta");
        join(&fx, A, "Alice");
        assert_eq!(fx.svc.view(A).expect("view").prefix, None);
        parent(&fx, &usr(A), "admin");
        fx.svc
            .set_node(&usr(A), Node::prefix(20, "[Boss] "), TempMode::Replace)
            .expect("prefix");
        let view = fx.svc.view(A).expect("view");
        assert_eq!(view.prefix.as_deref(), Some("[Boss] "));
        assert_eq!(view.suffix.as_deref(), Some("*"));
        assert_eq!(view.meta, vec![("rank".to_owned(), "boss".to_owned())]);
        // Meta nodes are not permissions.
        assert_eq!(fx.svc.check(A, "meta.rank.boss"), None);
    }

    // --- contexts -------------------------------------------------------------------------

    #[test]
    fn server_context_nodes_apply_only_on_that_server() {
        let fx = fx();
        join(&fx, A, "Alice");
        let here = ContextSet {
            server: Some("main".into()),
            ..Default::default()
        };
        let there = ContextSet {
            server: Some("lobby".into()),
            ..Default::default()
        };
        fx.svc
            .set_node(
                &usr(A),
                Node::permission("a", true).in_context(here),
                TempMode::Replace,
            )
            .expect("set");
        fx.svc
            .set_node(
                &usr(A),
                Node::permission("b", true).in_context(there),
                TempMode::Replace,
            )
            .expect("set");
        assert_eq!(fx.svc.check(A, "a"), Some(true));
        assert_eq!(fx.svc.check(A, "b"), None);
    }

    #[test]
    fn world_and_gamemode_contexts_follow_set_context() {
        let fx = fx();
        join(&fx, A, "Alice");
        let nether = ContextSet {
            world: Some("nether".into()),
            ..Default::default()
        };
        let creative = ContextSet {
            gamemode: Some("creative".into()),
            ..Default::default()
        };
        fx.svc
            .set_node(
                &usr(A),
                Node::permission("hot", true).in_context(nether.clone()),
                TempMode::Replace,
            )
            .expect("set");
        fx.svc
            .set_node(
                &usr(A),
                Node::permission("build", true).in_context(creative.clone()),
                TempMode::Replace,
            )
            .expect("set");
        assert_eq!(fx.svc.check(A, "hot"), None);
        fx.svc.set_context(A, nether);
        assert_eq!(fx.svc.check(A, "hot"), Some(true));
        assert_eq!(fx.svc.check(A, "build"), None);
        fx.svc.set_context(A, creative);
        assert_eq!(fx.svc.check(A, "hot"), None);
        assert_eq!(fx.svc.check(A, "build"), Some(true));
        // The server is always ours, whatever the caller passes.
        let view = fx.svc.view(A).expect("view");
        assert_eq!(view.context.server.as_deref(), Some("main"));
        // Group edits keep the context.
        allow(&fx, &grp("default"), "x", true);
        assert_eq!(
            fx.svc.view(A).expect("view").context.gamemode.as_deref(),
            Some("creative")
        );
    }

    // --- temporary nodes ------------------------------------------------------------------

    fn temp(key: &str, expiry: i64) -> Node {
        Node::permission(key, true).expiring_at(expiry)
    }

    #[test]
    fn temporary_node_expires_after_a_sweep() {
        let fx = fx();
        join(&fx, A, "Alice");
        let outcome = fx
            .svc
            .set_node(&usr(A), temp("a", T0 + 100), TempMode::Deny)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Added);
        assert_eq!(fx.svc.check(A, "a"), Some(true));
        fx.advance(200);
        assert_eq!(fx.svc.sweep_expired().expect("sweep"), 1);
        assert_eq!(fx.svc.check(A, "a"), None);
        assert!(fx.svc.own_nodes(&usr(A)).expect("nodes").is_empty());
        assert_eq!(fx.svc.sweep_expired().expect("sweep"), 0);
    }

    #[test]
    fn expiry_in_the_past_is_invalid() {
        let fx = fx();
        join(&fx, A, "Alice");
        for at in [T0, T0 - 1, 0] {
            let result = fx.svc.set_node(&usr(A), temp("a", at), TempMode::Replace);
            assert!(matches!(result, Err(PermsError::Invalid(_))), "{at}");
        }
        let result = fx.svc.add_parent(
            &usr(A),
            "default",
            global(),
            Some(T0 - 5),
            TempMode::Replace,
        );
        assert!(matches!(result, Err(PermsError::Invalid(_))));
    }

    #[test]
    fn accumulate_adds_the_new_duration() {
        let fx = fx();
        join(&fx, A, "Alice");
        fx.svc
            .set_node(&usr(A), temp("a", T0 + 1000), TempMode::Accumulate)
            .expect("set");
        let outcome = fx
            .svc
            .set_node(&usr(A), temp("a", T0 + 500), TempMode::Accumulate)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Extended(T0 + 1500));
        let nodes = fx.svc.own_nodes(&usr(A)).expect("nodes");
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].expiry_ms, Some(T0 + 1500));
        // The same duration again, as a command would send it.
        let outcome = fx
            .svc
            .set_node(&usr(A), temp("a", T0 + 1500), TempMode::Accumulate)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Extended(T0 + 3000));
    }

    #[test]
    fn accumulate_takes_the_new_value() {
        let fx = fx();
        join(&fx, A, "Alice");
        fx.svc
            .set_node(&usr(A), temp("a", T0 + 1000), TempMode::Accumulate)
            .expect("set");
        let denied = Node::permission("a", false).expiring_at(T0 + 1000);
        fx.svc
            .set_node(&usr(A), denied, TempMode::Accumulate)
            .expect("set");
        assert_eq!(fx.svc.check(A, "a"), Some(false));
    }

    #[test]
    fn replace_only_when_the_expiry_is_later() {
        let fx = fx();
        join(&fx, A, "Alice");
        fx.svc
            .set_node(&usr(A), temp("a", T0 + 1000), TempMode::Replace)
            .expect("set");
        let outcome = fx
            .svc
            .set_node(&usr(A), temp("a", T0 + 500), TempMode::Replace)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Unchanged);
        assert_eq!(
            fx.svc.own_nodes(&usr(A)).expect("nodes")[0].expiry_ms,
            Some(T0 + 1000)
        );
        let outcome = fx
            .svc
            .set_node(&usr(A), temp("a", T0 + 2000), TempMode::Replace)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Replaced);
        assert_eq!(
            fx.svc.own_nodes(&usr(A)).expect("nodes")[0].expiry_ms,
            Some(T0 + 2000)
        );
    }

    #[test]
    fn deny_keeps_an_existing_temporary_entry() {
        let fx = fx();
        join(&fx, A, "Alice");
        fx.svc
            .set_node(&usr(A), temp("a", T0 + 1000), TempMode::Deny)
            .expect("set");
        let outcome = fx
            .svc
            .set_node(&usr(A), temp("a", T0 + 9000), TempMode::Deny)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Denied);
        assert_eq!(
            fx.svc.own_nodes(&usr(A)).expect("nodes")[0].expiry_ms,
            Some(T0 + 1000)
        );
    }

    #[test]
    fn permanent_entry_vs_temporary_by_mode() {
        let fx = fx();
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "a", true);
        let outcome = fx
            .svc
            .set_node(&usr(A), temp("a", T0 + 100), TempMode::Deny)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Denied);
        assert!(!fx.svc.own_nodes(&usr(A)).expect("nodes")[0].is_temporary());
        let outcome = fx
            .svc
            .set_node(&usr(A), temp("a", T0 + 100), TempMode::Replace)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Replaced);
        assert!(fx.svc.own_nodes(&usr(A)).expect("nodes")[0].is_temporary());
        allow(&fx, &usr(A), "b", true);
        let outcome = fx
            .svc
            .set_node(&usr(A), temp("b", T0 + 100), TempMode::Accumulate)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Replaced);
    }

    #[test]
    fn permanent_replaces_temporary_and_reports_unchanged() {
        let fx = fx();
        join(&fx, A, "Alice");
        fx.svc
            .set_node(&usr(A), temp("a", T0 + 100), TempMode::Deny)
            .expect("set");
        let outcome = fx
            .svc
            .set_node(&usr(A), Node::permission("a", true), TempMode::Deny)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Replaced);
        let outcome = fx
            .svc
            .set_node(&usr(A), Node::permission("a", true), TempMode::Deny)
            .expect("set");
        assert_eq!(outcome, SetOutcome::Unchanged);
    }

    #[test]
    fn same_key_in_another_context_is_another_entry() {
        let fx = fx();
        join(&fx, A, "Alice");
        let world = ContextSet {
            world: Some("w".into()),
            ..Default::default()
        };
        allow(&fx, &usr(A), "a", true);
        let outcome = fx
            .svc
            .set_node(
                &usr(A),
                Node::permission("a", true).in_context(world),
                TempMode::Replace,
            )
            .expect("set");
        assert_eq!(outcome, SetOutcome::Added);
        assert_eq!(fx.svc.own_nodes(&usr(A)).expect("nodes").len(), 2);
    }

    #[test]
    fn temporary_parent_ends_with_the_sweep() {
        let fx = fx();
        groups(&fx, &["vip"]);
        allow(&fx, &grp("vip"), "fly", true);
        join(&fx, A, "Alice");
        let outcome = fx
            .svc
            .add_parent(&usr(A), "vip", global(), Some(T0 + 50), TempMode::Deny)
            .expect("add");
        assert_eq!(outcome, SetOutcome::Added);
        assert_eq!(fx.svc.check(A, "fly"), Some(true));
        fx.advance(60);
        assert_eq!(fx.svc.sweep_expired().expect("sweep"), 1);
        assert_eq!(fx.svc.check(A, "fly"), None);
        assert_eq!(fx.svc.view(A).expect("view").groups, vec!["default"]);
    }

    #[test]
    fn sweep_covers_groups_online_and_offline_users() {
        let fx = fx();
        groups(&fx, &["g"]);
        fx.svc
            .set_node(&grp("g"), temp("x", T0 + 10), TempMode::Deny)
            .expect("set");
        join(&fx, A, "Alice");
        fx.svc
            .set_node(&usr(A), temp("y", T0 + 10), TempMode::Deny)
            .expect("set");
        let mut offline = User::new(B, "Bob", "default");
        offline.nodes.push(temp("z", T0 + 10));
        offline.nodes.push(Node::permission("keep", true));
        fx.store.save_user(&offline).expect("save");
        fx.advance(10);
        assert_eq!(fx.svc.sweep_expired().expect("sweep"), 3);
        assert!(fx.svc.own_nodes(&grp("g")).expect("nodes").is_empty());
        assert!(fx.svc.own_nodes(&usr(A)).expect("nodes").is_empty());
        assert_eq!(
            fx.store.load_user(B).expect("load").expect("user").nodes,
            vec![Node::permission("keep", true)]
        );
    }

    #[test]
    fn sweep_notifies_listeners_only_when_something_changed() {
        let fx = fx();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        fx.svc.on_change(Box::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        join(&fx, A, "Alice");
        let after_join = calls.load(Ordering::SeqCst);
        assert_eq!(fx.svc.sweep_expired().expect("sweep"), 0);
        assert_eq!(calls.load(Ordering::SeqCst), after_join);
        fx.svc
            .set_node(&usr(A), temp("y", T0 + 10), TempMode::Deny)
            .expect("set");
        fx.advance(10);
        let before = calls.load(Ordering::SeqCst);
        fx.svc.sweep_expired().expect("sweep");
        assert!(calls.load(Ordering::SeqCst) > before);
    }

    // --- offline users --------------------------------------------------------------------

    #[test]
    fn offline_user_edits_load_edit_and_save() {
        let fx = fx();
        fx.store
            .save_user(&User::new(B, "Bob", "default"))
            .expect("save");
        allow(&fx, &usr(B), "a.b", true);
        let stored = fx.store.load_user(B).expect("load").expect("user");
        assert_eq!(stored.nodes, vec![Node::permission("a.b", true)]);
        assert_eq!(
            fx.svc.user(B).expect("user").expect("some").nodes,
            stored.nodes
        );
        assert_eq!(
            fx.svc
                .explain(&usr(B), "a.b", &global())
                .expect("explain")
                .result,
            Some(true)
        );
        // Joining afterwards sees the edit.
        join(&fx, B, "Bob");
        assert_eq!(fx.svc.check(B, "a.b"), Some(true));
    }

    #[test]
    fn editing_an_unknown_user_is_not_found() {
        let fx = fx();
        let result = fx
            .svc
            .set_node(&usr(B), Node::permission("a", true), TempMode::Replace);
        assert!(matches!(result, Err(PermsError::NotFound(_))));
        assert!(fx.svc.user(B).expect("user").is_none());
        assert!(matches!(
            fx.svc.own_nodes(&usr(B)),
            Err(PermsError::NotFound(_))
        ));
        assert!(matches!(fx.svc.clear_user(B), Err(PermsError::NotFound(_))));
        assert!(matches!(
            fx.svc.delete_user(B),
            Err(PermsError::NotFound(_))
        ));
    }

    #[test]
    fn online_edits_keep_cache_storage_and_view_in_sync() {
        let fx = fx();
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "a", true);
        assert_eq!(fx.svc.check(A, "a"), Some(true));
        assert_eq!(fx.svc.user(A).expect("user").expect("some").nodes.len(), 1);
        assert_eq!(
            fx.store
                .load_user(A)
                .expect("load")
                .expect("user")
                .nodes
                .len(),
            1
        );
    }

    // --- unset and clear ------------------------------------------------------------------

    #[test]
    fn unset_node_removes_and_reports() {
        let fx = fx();
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "a", true);
        assert!(
            !fx.svc
                .unset_node(&usr(A), "b", &global(), false)
                .expect("unset")
        );
        assert!(
            fx.svc
                .unset_node(&usr(A), "A", &global(), false)
                .expect("unset")
        );
        assert_eq!(fx.svc.check(A, "a"), None);
    }

    #[test]
    fn unset_node_temporary_only_keeps_permanent_entries() {
        let fx = fx();
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "a", true);
        assert!(
            !fx.svc
                .unset_node(&usr(A), "a", &global(), true)
                .expect("unset")
        );
        fx.svc
            .set_node(&usr(A), temp("b", T0 + 100), TempMode::Deny)
            .expect("set");
        assert!(
            fx.svc
                .unset_node(&usr(A), "b", &global(), true)
                .expect("unset")
        );
        assert_eq!(fx.svc.own_nodes(&usr(A)).expect("nodes").len(), 1);
    }

    #[test]
    fn clear_nodes_by_context_and_keep_parents() {
        let fx = fx();
        groups(&fx, &["vip"]);
        join(&fx, A, "Alice");
        let world = ContextSet {
            world: Some("w".into()),
            ..Default::default()
        };
        allow(&fx, &usr(A), "a", true);
        allow(&fx, &usr(A), "b", true);
        parent(&fx, &usr(A), "vip");
        fx.svc
            .set_node(
                &usr(A),
                Node::permission("c", true).in_context(world.clone()),
                TempMode::Replace,
            )
            .expect("set");
        assert_eq!(
            fx.svc
                .clear_nodes(&usr(A), Some(&world), false)
                .expect("clear"),
            1
        );
        assert_eq!(fx.svc.clear_nodes(&usr(A), None, true).expect("clear"), 2);
        assert_eq!(
            fx.svc.own_nodes(&usr(A)).expect("nodes"),
            vec![Node::parent("vip")]
        );
        assert_eq!(fx.svc.clear_nodes(&usr(A), None, false).expect("clear"), 1);
        assert_eq!(fx.svc.clear_nodes(&usr(A), None, false).expect("clear"), 0);
    }

    #[test]
    fn set_node_validates_the_key() {
        let fx = fx();
        join(&fx, A, "Alice");
        let empty = fx
            .svc
            .set_node(&usr(A), Node::new("", true), TempMode::Replace);
        assert!(matches!(empty, Err(PermsError::Invalid(_))));
        let long = fx
            .svc
            .set_node(&usr(A), Node::new("a".repeat(257), true), TempMode::Replace);
        assert!(matches!(long, Err(PermsError::Invalid(_))));
        let ok = fx
            .svc
            .set_node(&usr(A), Node::new("a".repeat(256), true), TempMode::Replace);
        assert_eq!(ok, Ok(SetOutcome::Added));
    }

    #[test]
    fn set_node_lowercases_permission_keys() {
        let fx = fx();
        join(&fx, A, "Alice");
        fx.svc
            .set_node(&usr(A), Node::new("Mixed.Case", true), TempMode::Replace)
            .expect("set");
        assert_eq!(
            fx.svc.own_nodes(&usr(A)).expect("nodes")[0].key,
            "mixed.case"
        );
    }

    // --- tracks ---------------------------------------------------------------------------

    fn ladder(fx: &Fx) {
        groups(fx, &["member", "mod", "admin"]);
        fx.svc.create_track("staff").expect("track");
        for g in ["member", "mod", "admin"] {
            fx.svc.track_add("staff", g, None).expect("add");
        }
    }

    #[test]
    fn promote_walks_up_the_track() {
        let fx = fx();
        ladder(&fx);
        allow(&fx, &grp("mod"), "kick", true);
        join(&fx, A, "Alice");
        assert_eq!(
            fx.svc.promote(A, "staff").expect("promote"),
            Moved::To {
                from: None,
                to: "member".into()
            }
        );
        assert_eq!(fx.svc.view(A).expect("view").primary_group, "member");
        assert_eq!(
            fx.svc.promote(A, "staff").expect("promote"),
            Moved::To {
                from: Some("member".into()),
                to: "mod".into()
            }
        );
        assert_eq!(fx.svc.check(A, "kick"), Some(true));
        assert_eq!(
            fx.svc.promote(A, "staff").expect("promote"),
            Moved::To {
                from: Some("mod".into()),
                to: "admin".into()
            }
        );
        assert_eq!(fx.svc.promote(A, "staff").expect("promote"), Moved::AtEnd);
        let nodes = fx.svc.own_nodes(&usr(A)).expect("nodes");
        assert_eq!(nodes, vec![Node::parent("admin")]);
        assert_eq!(fx.svc.check(A, "kick"), None);
        assert_eq!(
            fx.store
                .load_user(A)
                .expect("load")
                .expect("user")
                .primary_group,
            "admin"
        );
    }

    #[test]
    fn demote_walks_down_and_out_of_the_track() {
        let fx = fx();
        ladder(&fx);
        join(&fx, A, "Alice");
        for _ in 0..3 {
            fx.svc.promote(A, "staff").expect("promote");
        }
        assert_eq!(
            fx.svc.demote(A, "staff").expect("demote"),
            Moved::To {
                from: Some("admin".into()),
                to: "mod".into()
            }
        );
        assert_eq!(
            fx.svc.demote(A, "staff").expect("demote"),
            Moved::To {
                from: Some("mod".into()),
                to: "member".into()
            }
        );
        assert_eq!(
            fx.svc.demote(A, "staff").expect("demote"),
            Moved::To {
                from: Some("member".into()),
                to: "default".into()
            }
        );
        assert!(fx.svc.own_nodes(&usr(A)).expect("nodes").is_empty());
        assert_eq!(fx.svc.view(A).expect("view").primary_group, "default");
        assert!(matches!(
            fx.svc.demote(A, "staff"),
            Err(PermsError::Invalid(_))
        ));
    }

    #[test]
    fn promote_works_for_offline_users_and_keeps_other_parents() {
        let fx = fx();
        ladder(&fx);
        groups(&fx, &["donor"]);
        let mut user = User::new(B, "Bob", "default");
        user.nodes.push(Node::parent("donor"));
        user.nodes.push(Node::parent("member"));
        fx.store.save_user(&user).expect("save");
        fx.svc.promote(B, "staff").expect("promote");
        let stored = fx.store.load_user(B).expect("load").expect("user");
        assert!(stored.nodes.contains(&Node::parent("donor")));
        assert!(stored.nodes.contains(&Node::parent("mod")));
        assert!(!stored.nodes.contains(&Node::parent("member")));
        assert_eq!(stored.primary_group, "mod");
    }

    #[test]
    fn promote_and_demote_errors() {
        let fx = fx();
        fx.svc.create_track("empty").expect("track");
        join(&fx, A, "Alice");
        assert!(matches!(
            fx.svc.promote(A, "nope"),
            Err(PermsError::NotFound(_))
        ));
        assert!(matches!(
            fx.svc.promote(A, "empty"),
            Err(PermsError::Invalid(_))
        ));
        assert!(matches!(
            fx.svc.promote(B, "empty"),
            Err(PermsError::NotFound(_))
        ));
        assert!(matches!(
            fx.svc.demote(A, "nope"),
            Err(PermsError::NotFound(_))
        ));
    }

    #[test]
    fn track_editing_rules() {
        let fx = fx();
        groups(&fx, &["a", "b", "c"]);
        fx.svc.create_track("T").expect("track");
        assert!(matches!(
            fx.svc.create_track("t"),
            Err(PermsError::AlreadyExists(_))
        ));
        fx.svc.track_add("t", "a", None).expect("add");
        fx.svc.track_add("t", "c", None).expect("add");
        fx.svc.track_add("t", "b", Some(1)).expect("insert");
        assert_eq!(
            fx.svc.track("t").expect("track").groups,
            vec!["a", "b", "c"]
        );
        assert!(matches!(
            fx.svc.track_add("t", "a", None),
            Err(PermsError::AlreadyExists(_))
        ));
        assert!(matches!(
            fx.svc.track_add("t", "ghost", None),
            Err(PermsError::NotFound(_))
        ));
        assert!(matches!(
            fx.svc.track_add("nope", "a", None),
            Err(PermsError::NotFound(_))
        ));
        let mut other = groups_fx_extra(&fx);
        assert!(matches!(
            fx.svc.track_add("t", &other, Some(9)),
            Err(PermsError::Invalid(_))
        ));
        other.clear();
        fx.svc.track_remove("t", "b").expect("remove");
        assert!(matches!(
            fx.svc.track_remove("t", "b"),
            Err(PermsError::NotFound(_))
        ));
        assert_eq!(
            fx.store.load_tracks().expect("load")[0].groups,
            vec!["a", "c"]
        );
        fx.svc.delete_track("t").expect("delete");
        assert!(matches!(
            fx.svc.delete_track("t"),
            Err(PermsError::NotFound(_))
        ));
        assert!(fx.svc.track_names().is_empty());
    }

    fn groups_fx_extra(fx: &Fx) -> String {
        fx.svc.create_group("extra").expect("create");
        "extra".to_owned()
    }

    // --- users ----------------------------------------------------------------------------

    #[test]
    fn clear_user_resets_to_defaults_but_keeps_the_name() {
        let fx = fx();
        groups(&fx, &["vip"]);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "vip");
        allow(&fx, &usr(A), "a", true);
        fx.svc.set_primary_group(A, "vip").expect("primary");
        fx.svc.clear_user(A).expect("clear");
        let user = fx.svc.user(A).expect("user").expect("some");
        assert_eq!(user.name, "Alice");
        assert!(user.nodes.is_empty());
        assert_eq!(user.primary_group, "default");
        assert_eq!(fx.svc.check(A, "a"), None);
    }

    #[test]
    fn delete_user_removes_it_from_storage() {
        let fx = fx();
        fx.store
            .save_user(&User::new(B, "Bob", "default"))
            .expect("save");
        fx.svc.delete_user(B).expect("delete");
        assert!(fx.store.load_user(B).expect("load").is_none());
        // An online user stays online with defaults.
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "a", true);
        fx.svc.delete_user(A).expect("delete");
        assert!(fx.store.load_user(A).expect("load").is_none());
        assert_eq!(fx.svc.check(A, "a"), None);
        assert!(fx.svc.view(A).is_some());
    }

    #[test]
    fn members_search_and_find() {
        let fx = fx();
        groups(&fx, &["vip"]);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "vip");
        allow(&fx, &usr(A), "fly", true);
        let mut bob = User::new(B, "bob", "vip");
        bob.nodes.push(Node::permission("other", true));
        fx.store.save_user(&bob).expect("save");
        let members = fx.svc.members_of("VIP").expect("members");
        assert_eq!(
            members.iter().map(|m| m.uuid).collect::<Vec<_>>(),
            vec![A, B]
        );
        assert!(matches!(
            fx.svc.members_of("ghost"),
            Err(PermsError::NotFound(_))
        ));
        let found = fx.svc.search_users("FLY").expect("search");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].uuid, A);
        assert_eq!(
            fx.svc
                .find_user_by_name("BOB")
                .expect("find")
                .expect("some")
                .uuid,
            B
        );
        assert!(fx.svc.find_user_by_name("zed").expect("find").is_none());
    }

    // --- explain --------------------------------------------------------------------------

    #[test]
    fn explain_names_the_deciding_key_and_source() {
        let fx = fx();
        groups(&fx, &["admin"]);
        allow(&fx, &grp("admin"), "worldedit.*", true);
        allow(&fx, &grp("admin"), "worldedit.nuke", false);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "admin");
        allow(&fx, &usr(A), "own.perm", true);

        let ex = fx
            .svc
            .explain(&usr(A), "worldedit.copy", &global())
            .expect("explain");
        assert_eq!(ex.result, Some(true));
        assert_eq!(ex.matched_key.as_deref(), Some("worldedit.*"));
        assert_eq!(ex.source.as_deref(), Some("group:admin"));

        let ex = fx
            .svc
            .explain(&usr(A), "WorldEdit.Nuke", &global())
            .expect("explain");
        assert_eq!(ex.result, Some(false));
        assert_eq!(ex.matched_key.as_deref(), Some("worldedit.nuke"));

        let ex = fx
            .svc
            .explain(&usr(A), "own.perm", &global())
            .expect("explain");
        assert_eq!(ex.source.as_deref(), Some("user"));

        let ex = fx
            .svc
            .explain(&usr(A), "nothing.here", &global())
            .expect("explain");
        assert_eq!(
            ex,
            Explanation {
                node: "nothing.here".into(),
                result: None,
                matched_key: None,
                source: None,
            }
        );
    }

    #[test]
    fn explain_agrees_with_check() {
        let fx = fx();
        groups(&fx, &["a", "b"]);
        allow(&fx, &grp("a"), "x.*", false);
        allow(&fx, &grp("b"), "x.y.*", true);
        allow(&fx, &grp("b"), "*", false);
        allow(&fx, &grp("default"), "x.y.z", true);
        join(&fx, A, "Alice");
        parent(&fx, &usr(A), "a");
        parent(&fx, &usr(A), "b");
        for node in ["x", "x.y", "x.y.z", "x.q", "w", "x.*", "*", "x.y.z.w"] {
            let ex = fx.svc.explain(&usr(A), node, &global()).expect("explain");
            assert_eq!(ex.result, fx.svc.check(A, node), "{node}");
        }
    }

    #[test]
    fn explain_works_for_groups_and_unknown_holders() {
        let fx = fx();
        groups(&fx, &["a", "b"]);
        allow(&fx, &grp("b"), "p", true);
        parent(&fx, &grp("a"), "b");
        let ex = fx.svc.explain(&grp("a"), "p", &global()).expect("explain");
        assert_eq!(ex.source.as_deref(), Some("group:b"));
        assert!(matches!(
            fx.svc.explain(&grp("ghost"), "p", &global()),
            Err(PermsError::NotFound(_))
        ));
        assert!(matches!(
            fx.svc.explain(&usr(B), "p", &global()),
            Err(PermsError::NotFound(_))
        ));
    }

    #[test]
    fn explain_uses_the_given_context() {
        let fx = fx();
        join(&fx, A, "Alice");
        let nether = ContextSet {
            world: Some("nether".into()),
            ..Default::default()
        };
        fx.svc
            .set_node(
                &usr(A),
                Node::permission("hot", true).in_context(nether.clone()),
                TempMode::Replace,
            )
            .expect("set");
        assert_eq!(
            fx.svc.explain(&usr(A), "hot", &global()).expect("e").result,
            None
        );
        assert_eq!(
            fx.svc.explain(&usr(A), "hot", &nether).expect("e").result,
            Some(true)
        );
    }

    #[test]
    fn resolved_nodes_lists_a_groups_chain() {
        let fx = fx();
        groups(&fx, &["a", "b"]);
        allow(&fx, &grp("a"), "x", true);
        allow(&fx, &grp("b"), "y", true);
        parent(&fx, &grp("a"), "b");
        let resolved = fx
            .svc
            .resolved_nodes(&grp("a"), &global())
            .expect("resolved");
        let keys: Vec<&str> = resolved.iter().map(|r| r.node.key.as_str()).collect();
        assert_eq!(keys, vec!["x", "group.b", "y"]);
        assert_eq!(resolved[0].source, "group:a");
        assert_eq!(resolved[2].source, "group:b");
    }

    // --- listeners ------------------------------------------------------------------------

    #[test]
    fn listeners_hear_user_and_group_changes() {
        let fx = fx();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        fx.svc.on_change(Box::new(move |c| {
            sink.lock().expect("lock").push(c.clone())
        }));
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "a", true);
        allow(&fx, &grp("default"), "b", true);
        fx.svc.create_group("g").expect("create");
        let seen = seen.lock().expect("lock").clone();
        assert_eq!(
            seen,
            vec![
                Change::User(A),
                Change::User(A),
                Change::Everyone,
                Change::Everyone
            ]
        );
    }

    #[test]
    fn no_change_means_no_notification() {
        let fx = fx();
        join(&fx, A, "Alice");
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        fx.svc.on_change(Box::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        allow(&fx, &usr(A), "a", true);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        allow(&fx, &usr(A), "a", true);
        let _ = fx.svc.unset_node(&usr(A), "zzz", &global(), false);
        let _ = fx.svc.create_group("Bad Name");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_listener_may_call_back_into_the_service() {
        let store = Arc::new(MemoryStorage::new());
        let now = Arc::new(AtomicI64::new(T0));
        let svc = Arc::new(PermsService::new(store, settings(), clock_of(&now)).expect("new"));
        svc.player_joined(A, "Alice", global()).expect("join");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let inner = Arc::clone(&svc);
        let sink = Arc::clone(&seen);
        svc.on_change(Box::new(move |_| {
            // Reads and even writes must not deadlock.
            sink.lock().expect("lock").push(inner.check(A, "a"));
            let _ = inner.group_names();
            let _ = inner.set_weight("default", 1);
        }));
        svc.set_node(&usr(A), Node::permission("a", true), TempMode::Replace)
            .expect("set");
        assert_eq!(seen.lock().expect("lock").first(), Some(&Some(true)));
    }

    // --- failing saves --------------------------------------------------------------------

    #[test]
    fn failed_save_rolls_back_a_group_edit() {
        let (svc, store) = flaky();
        svc.create_group("vip").expect("create");
        svc.player_joined(A, "Alice", global()).expect("join");
        svc.add_parent(&usr(A), "vip", global(), None, TempMode::Replace)
            .expect("parent");
        store.fail.store(true, Ordering::SeqCst);
        let result = svc.set_node(
            &grp("vip"),
            Node::permission("fly", true),
            TempMode::Replace,
        );
        assert!(matches!(result, Err(PermsError::Storage(_))));
        assert!(svc.own_nodes(&grp("vip")).expect("nodes").is_empty());
        assert_eq!(svc.check(A, "fly"), None);
        assert!(
            store
                .inner
                .load_groups()
                .expect("load")
                .iter()
                .all(|g| g.nodes.is_empty())
        );
        store.fail.store(false, Ordering::SeqCst);
        svc.set_node(
            &grp("vip"),
            Node::permission("fly", true),
            TempMode::Replace,
        )
        .expect("works again");
        assert_eq!(svc.check(A, "fly"), Some(true));
    }

    #[test]
    fn failed_save_rolls_back_a_user_edit_and_stays_silent() {
        let (svc, store) = flaky();
        svc.player_joined(A, "Alice", global()).expect("join");
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        svc.on_change(Box::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        store.fail.store(true, Ordering::SeqCst);
        assert!(
            svc.set_node(&usr(A), Node::permission("a", true), TempMode::Replace)
                .is_err()
        );
        assert!(svc.set_primary_group(A, "default").is_ok());
        assert_eq!(svc.check(A, "a"), None);
        assert!(svc.user(A).expect("user").expect("some").nodes.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn failed_save_keeps_groups_users_and_tracks_on_rename_and_delete() {
        let (svc, store) = flaky();
        svc.create_group("a").expect("create");
        svc.create_group("b").expect("create");
        svc.add_parent(&grp("b"), "a", global(), None, TempMode::Replace)
            .expect("parent");
        svc.create_track("t").expect("track");
        svc.track_add("t", "a", None).expect("add");
        svc.player_joined(A, "Alice", global()).expect("join");
        svc.set_parent(&usr(A), "a", &global()).expect("set parent");
        let before = store.inner.export().expect("export");
        store.fail.store(true, Ordering::SeqCst);
        assert!(matches!(
            svc.rename_group("a", "c"),
            Err(PermsError::Storage(_))
        ));
        assert!(matches!(svc.delete_group("a"), Err(PermsError::Storage(_))));
        assert!(matches!(svc.create_group("z"), Err(PermsError::Storage(_))));
        assert!(matches!(
            svc.track_add("t", "b", None),
            Err(PermsError::Storage(_))
        ));
        assert!(matches!(
            svc.create_track("t2"),
            Err(PermsError::Storage(_))
        ));
        assert!(matches!(svc.delete_user(A), Err(PermsError::Storage(_))));
        assert!(svc.group("a").is_some());
        assert!(svc.group("c").is_none());
        assert!(svc.group("z").is_none());
        assert_eq!(svc.track("t").expect("track").groups, vec!["a"]);
        assert_eq!(svc.view(A).expect("view").primary_group, "a");
        store.fail.store(false, Ordering::SeqCst);
        assert_eq!(store.inner.export().expect("export"), before);
    }

    #[test]
    fn failed_import_changes_nothing() {
        let (svc, store) = flaky();
        svc.create_group("keep").expect("create");
        let mut bundle = svc.export().expect("export");
        bundle.groups.push(Group::new("extra"));
        store.fail.store(true, Ordering::SeqCst);
        assert!(svc.import(&bundle).is_err());
        assert!(svc.group("extra").is_none());
        store.fail.store(false, Ordering::SeqCst);
        let mut invalid = bundle.clone();
        invalid.format = 7;
        assert!(matches!(svc.import(&invalid), Err(PermsError::Invalid(_))));
        assert!(svc.group("extra").is_none());
    }

    // --- import, export, reload -----------------------------------------------------------

    #[test]
    fn export_and_import_round_trip() {
        let fx = fx();
        ladder(&fx);
        allow(&fx, &grp("mod"), "kick", true);
        join(&fx, A, "Alice");
        fx.svc.promote(A, "staff").expect("promote");
        let bundle = fx.svc.export().expect("export");
        assert_eq!(bundle.users.len(), 1);

        let other = self::fx();
        other.svc.create_group("old").expect("create");
        other.svc.player_joined(B, "Bob", global()).expect("join");
        other.svc.import(&bundle).expect("import");
        assert_eq!(other.svc.export().expect("export"), bundle);
        assert!(other.svc.group("old").is_none());
        assert_eq!(other.svc.track("staff").expect("track").groups.len(), 3);
        assert!(other.svc.user(A).expect("user").is_some());
    }

    #[test]
    fn import_rebuilds_online_views_and_keeps_the_default_group() {
        let fx = fx();
        join(&fx, A, "Alice");
        let mut vip = Group::new("vip");
        vip.nodes.push(Node::permission("fly", true));
        let mut user = User::new(A, "Alice", "vip");
        user.nodes.push(Node::parent("vip"));
        let bundle = Bundle {
            format: 1,
            groups: vec![vip],
            tracks: Vec::new(),
            users: vec![user],
        };
        fx.svc.import(&bundle).expect("import");
        assert!(fx.svc.group("default").is_some());
        assert_eq!(fx.svc.check(A, "fly"), Some(true));
        assert_eq!(fx.svc.view(A).expect("view").primary_group, "vip");
    }

    #[test]
    fn reload_picks_up_external_edits() {
        let fx = fx();
        join(&fx, A, "Alice");
        let mut group = Group::new("default");
        group.nodes.push(Node::permission("chat", true));
        fx.store.save_group(&group).expect("save");
        assert_eq!(fx.svc.check(A, "chat"), None);
        fx.svc.reload().expect("reload");
        assert_eq!(fx.svc.check(A, "chat"), Some(true));
        fx.store.save_track(&Track::new("t")).expect("save");
        fx.svc.reload().expect("reload");
        assert_eq!(fx.svc.track_names(), vec!["t"]);
    }

    #[test]
    fn reload_recreates_a_missing_default_group() {
        let fx = fx();
        fx.store.delete_group("default").expect("delete");
        fx.svc.reload().expect("reload");
        assert!(fx.svc.group("default").is_some());
        assert!(
            fx.store
                .load_groups()
                .expect("load")
                .iter()
                .any(|g| g.name == "default")
        );
    }

    // --- verbose --------------------------------------------------------------------------

    #[test]
    fn verbose_is_off_by_default_and_records_when_on() {
        let fx = fx();
        join(&fx, A, "Alice");
        allow(&fx, &usr(A), "a", true);
        assert!(!fx.svc.verbose_enabled());
        fx.svc.check(A, "a");
        assert!(fx.svc.take_verbose().is_empty());
        fx.svc.set_verbose(true, None);
        assert!(fx.svc.verbose_enabled());
        fx.advance(5);
        fx.svc.check(A, "a");
        fx.svc.check(A, "b");
        fx.svc.check(B, "unknown player");
        let log = fx.svc.take_verbose();
        assert_eq!(
            log,
            vec![
                VerboseEntry {
                    at_ms: T0 + 5,
                    uuid: A,
                    node: "a".into(),
                    result: Some(true)
                },
                VerboseEntry {
                    at_ms: T0 + 5,
                    uuid: A,
                    node: "b".into(),
                    result: None
                },
            ]
        );
        assert!(fx.svc.take_verbose().is_empty());
        fx.svc.set_verbose(false, None);
        fx.svc.check(A, "a");
        assert!(fx.svc.take_verbose().is_empty());
    }

    #[test]
    fn verbose_can_follow_one_player() {
        let fx = fx();
        join(&fx, A, "Alice");
        join(&fx, B, "Bob");
        fx.svc.set_verbose(true, Some(B));
        fx.svc.check(A, "x");
        fx.svc.check(B, "y");
        let log = fx.svc.take_verbose();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].uuid, B);
        fx.svc.set_verbose(true, None);
        fx.svc.check(A, "x");
        assert_eq!(fx.svc.take_verbose().len(), 1);
    }

    #[test]
    fn verbose_keeps_the_newest_thousand() {
        let fx = fx();
        join(&fx, A, "Alice");
        fx.svc.set_verbose(true, None);
        for i in 0..1200 {
            fx.svc.check(A, &format!("n{i}"));
        }
        let log = fx.svc.take_verbose();
        assert_eq!(log.len(), 1000);
        assert_eq!(log[0].node, "n200");
        assert_eq!(log[999].node, "n1199");
    }

    // --- misc -----------------------------------------------------------------------------

    #[test]
    fn group_names_are_case_insensitive_everywhere() {
        let fx = fx();
        groups(&fx, &["vip"]);
        allow(&fx, &grp("VIP"), "a", true);
        assert_eq!(fx.svc.group("ViP").expect("group").nodes.len(), 1);
        assert_eq!(fx.svc.own_nodes(&grp("Vip")).expect("nodes").len(), 1);
    }

    #[test]
    fn invalid_holder_names_are_invalid_not_missing() {
        let fx = fx();
        let result = fx
            .svc
            .set_node(&grp("a b"), Node::permission("x", true), TempMode::Replace);
        assert!(matches!(result, Err(PermsError::Invalid(_))));
    }

    #[test]
    fn expired_nodes_do_not_apply_when_a_view_is_rebuilt() {
        let fx = fx();
        join(&fx, A, "Alice");
        fx.svc
            .set_node(&usr(A), temp("a", T0 + 100), TempMode::Deny)
            .expect("set");
        fx.advance(500);
        // Any rebuild notices the expiry even without a sweep.
        allow(&fx, &usr(A), "other", true);
        assert_eq!(fx.svc.check(A, "a"), None);
        assert_eq!(fx.now(), T0 + 500);
    }

    #[test]
    fn many_threads_check_and_edit_without_trouble() {
        let store = Arc::new(MemoryStorage::new());
        let now = Arc::new(AtomicI64::new(T0));
        let svc = Arc::new(PermsService::new(store, settings(), clock_of(&now)).expect("new"));
        svc.create_group("vip").expect("create");
        for uuid in 1..=4u128 {
            svc.player_joined(uuid, &format!("p{uuid}"), global())
                .expect("join");
            svc.add_parent(&usr(uuid), "vip", global(), None, TempMode::Replace)
                .expect("parent");
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        svc.on_change(Box::new(move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        let mut handles = Vec::new();
        for t in 0..8u128 {
            let svc = Arc::clone(&svc);
            handles.push(std::thread::spawn(move || {
                for i in 0..200u128 {
                    let uuid = 1 + (t + i) % 4;
                    let _ = svc.check(uuid, "base.perm");
                    if t % 2 == 0 {
                        let key = format!("t{t}.perm{}", i % 5);
                        let _ = svc.set_node(
                            &usr(uuid),
                            Node::permission(&key, i % 2 == 0),
                            TempMode::Replace,
                        );
                        let _ = svc.set_node(
                            &HolderRef::Group("vip".into()),
                            Node::permission("base.perm", true),
                            TempMode::Replace,
                        );
                    } else {
                        let _ = svc.view(uuid);
                        let _ = svc.explain(&usr(uuid), "base.perm", &global());
                    }
                }
            }));
        }
        for handle in handles {
            handle.join().expect("thread");
        }
        assert_eq!(svc.check(1, "base.perm"), Some(true));
        assert!(calls.load(Ordering::Relaxed) > 0);
        for uuid in 1..=4u128 {
            let stored = svc.user(uuid).expect("user").expect("some");
            let view = svc.view(uuid).expect("view");
            for node in &stored.nodes {
                if matches!(node.kind(), NodeKind::Permission(_)) {
                    assert_eq!(view.set.check(&node.key), Some(node.value));
                }
            }
        }
    }

    #[test]
    fn uuids_round_trip() {
        let uuid = 0x0123_4567_89ab_cdef_0123_4567_89ab_cdefu128;
        assert_eq!(format_uuid(uuid).len(), 32);
        assert_eq!(parse_uuid(&format_uuid(uuid)), Ok(uuid));
        assert_eq!(parse_uuid("01234567-89ab-cdef-0123-456789abcdef"), Ok(uuid));
        assert!(parse_uuid("nope").is_err());
        assert!(parse_uuid(&"z".repeat(32)).is_err());
    }
}
