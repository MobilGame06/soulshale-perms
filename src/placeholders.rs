//! The `perms` placeholder namespace: the answers for `%perms_...%`, computed from this
//! plugin's data. The registration lives in [`crate::integration`].
//!
//! The list of names follows the LuckPerms PlaceholderAPI expansion, plus a few extensions and
//! the aliases `group`, `primary_group` (= `primary_group_name`) and `has_<node>`
//! (= `has_permission_<node>`). The exact value rules of
//! the original resolver could not be verified, so these choices were made and are documented
//! in the README:
//!
//! * booleans are `true` and `false`;
//! * a missing value (no prefix, unset meta, a group that does not exist, an unknown track)
//!   is the empty string, not an unresolved placeholder;
//! * lists are joined with `", "`;
//! * expiry times use the plugin's duration format (`1d2h`, two units at most);
//! * an unknown placeholder name, an empty argument, a parameter longer than 256 bytes, a
//!   server-wide call and an offline player are unresolved (`None`).
//!
//! Names are case-insensitive; group and track names are lower case. Prefixes and suffixes go
//! through [`clean_decoration`]. Every function is pure over [`PermsService`].
//!
//! The only context keys are `server`, `world` and `gamemode`, the ones this plugin has.
//! `group_meta_<group>_<key>` is not offered because a group name may contain `_`, which makes
//! the split ambiguous. The placeholders of the research list that exist in two flavours for
//! a context are not offered either: LuckPerms has none.

use crate::model::duration::format_duration;
use crate::model::{ContextSet, NodeKind};
use crate::resolve::inheritance::ResolvedNode;
use crate::resolve::meta;
use crate::service::{HolderRef, PermsService, PlayerView};
use crate::text::clean_decoration;

/// Longest parameter string that is looked at; longer ones are unknown.
const MAX_PARAMS_BYTES: usize = 256;

fn flag(value: bool) -> Option<String> {
    Some(value.to_string())
}

/// The value of `%perms_<params>%` for a player, `None` for an unknown placeholder.
pub(crate) fn placeholder(
    service: &PermsService,
    player: Option<u128>,
    params: &str,
) -> Option<String> {
    if params.len() > MAX_PARAMS_BYTES {
        return None;
    }
    let uuid = player?;
    let view = service.view(uuid)?;
    let params = params.trim().to_lowercase();
    let ctx = Ctx {
        service,
        uuid,
        view: &view,
    };
    match params.as_str() {
        "prefix" => Some(
            view.prefix
                .as_deref()
                .map(clean_decoration)
                .unwrap_or_default(),
        ),
        "suffix" => Some(
            view.suffix
                .as_deref()
                .map(clean_decoration)
                .unwrap_or_default(),
        ),
        "primary_group_name" | "group" | "primary_group" => Some(view.primary_group.clone()),
        "groups" => Some(view.groups.join(", ")),
        "inherited_groups" => {
            let direct = ctx.direct_groups();
            Some(
                view.groups
                    .iter()
                    .filter(|g| !direct.contains(g))
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        }
        "highest_group_by_weight" => Some(ctx.group_by_weight(true)),
        "lowest_group_by_weight" => Some(ctx.group_by_weight(false)),
        _ => ctx.with_argument(&params),
    }
}

/// Splits `name_<argument>` placeholders. The argument must not be empty.
fn argument<'a>(params: &'a str, name: &str) -> Option<&'a str> {
    params.strip_prefix(name).filter(|rest| !rest.is_empty())
}

struct Ctx<'a> {
    service: &'a PermsService,
    uuid: u128,
    view: &'a PlayerView,
}

type Entry = Option<(bool, Option<i64>)>;

impl Ctx<'_> {
    /// The placeholders that take an argument, matched by their name.
    fn with_argument(&self, params: &str) -> Option<String> {
        if let Some(arg) = argument(params, "prefix_element_") {
            return self.element(arg, true);
        }
        if let Some(arg) = argument(params, "suffix_element_") {
            return self.element(arg, false);
        }
        if let Some(key) = argument(params, "meta_") {
            return Some(
                self.view
                    .meta
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default(),
            );
        }
        if let Some(key) = argument(params, "context_") {
            return Some(self.context_value(key));
        }
        if let Some(node) = argument(params, "has_permission_") {
            return flag(self.own_permission(node).is_some_and(|(value, _)| value));
        }
        if let Some(node) = argument(params, "inherits_permission_") {
            return flag(self.inherited_permission(node).is_some_and(|(v, _)| v));
        }
        if let Some(node) = argument(params, "check_permission_") {
            return flag(self.view.set.check(node) == Some(true));
        }
        if let Some(group) = argument(params, "in_group_") {
            return flag(self.direct_groups().iter().any(|g| g == group));
        }
        if let Some(group) = argument(params, "inherits_group_") {
            return flag(self.view.groups.iter().any(|g| g == group));
        }
        if let Some(track) = argument(params, "has_groups_on_track_") {
            return flag(self.groups_on_track(track).next().is_some());
        }
        if let Some(track) = argument(params, "on_track_") {
            return flag(self.on_track(track));
        }
        if let Some(track) = argument(params, "current_group_on_track_") {
            return Some(self.current_on_track(track).unwrap_or_default());
        }
        if let Some(track) = argument(params, "next_group_on_track_") {
            return Some(self.neighbour_on_track(track, 1));
        }
        if let Some(track) = argument(params, "previous_group_on_track_") {
            return Some(self.neighbour_on_track(track, -1));
        }
        if let Some(tracks) = argument(params, "first_group_on_tracks_") {
            return Some(self.group_on_tracks(tracks, true));
        }
        if let Some(tracks) = argument(params, "last_group_on_tracks_") {
            return Some(self.group_on_tracks(tracks, false));
        }
        if let Some(node) = argument(params, "inherited_expiry_time_") {
            return Some(self.expiry_text(self.inherited_permission(node)));
        }
        if let Some(node) = argument(params, "expiry_time_") {
            return Some(self.expiry_text(self.own_permission(node)));
        }
        if let Some(group) = argument(params, "group_expiry_time_") {
            return Some(self.group_expiry(group));
        }
        if let Some(group) = argument(params, "group_prefix_") {
            return Some(self.group_decoration(group, true));
        }
        if let Some(group) = argument(params, "group_suffix_") {
            return Some(self.group_decoration(group, false));
        }
        // Alias `has_<node>` = `has_permission_<node>`; the longer `has_` names above
        // (also with an empty argument) are never read as a node.
        if !params.starts_with("has_permission_")
            && !params.starts_with("has_groups_on_track_")
            && let Some(node) = argument(params, "has_")
        {
            return flag(self.own_permission(node).is_some_and(|(value, _)| value));
        }
        None
    }

    fn now(&self) -> i64 {
        self.service.now_ms()
    }

    fn resolved(&self) -> Vec<ResolvedNode> {
        self.service
            .resolved_nodes(&HolderRef::User(self.uuid), &self.view.context)
            .unwrap_or_default()
    }

    /// `server`, `world` and `gamemode`; the server falls back to the configured name.
    fn context_value(&self, key: &str) -> String {
        let ContextSet {
            server,
            world,
            gamemode,
        } = &self.view.context;
        match key {
            "server" => server
                .clone()
                .unwrap_or_else(|| self.service.settings().server),
            "world" => world.clone().unwrap_or_default(),
            "gamemode" => gamemode.clone().unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// The groups the user is a direct member of: its own `group.<name>` nodes that apply now,
    /// and the default group, which every user is in.
    fn direct_groups(&self) -> Vec<String> {
        let now = self.now();
        let mut groups: Vec<String> = self
            .service
            .own_nodes(&HolderRef::User(self.uuid))
            .unwrap_or_default()
            .iter()
            .filter(|n| n.value && !n.is_expired(now) && n.context.applies_in(&self.view.context))
            .filter_map(|n| match n.kind() {
                NodeKind::Parent(p) => Some(p.to_ascii_lowercase()),
                _ => None,
            })
            .collect();
        let default = self.service.settings().default_group;
        if self.view.groups.contains(&default) && !groups.contains(&default) {
            groups.push(default);
        }
        groups
    }

    /// The group of the user with the highest (or lowest) weight; ties go to the first name.
    fn group_by_weight(&self, highest: bool) -> String {
        let mut best: Option<(i32, &String)> = None;
        for name in &self.view.groups {
            let weight = self.service.group(name).map_or(0, |g| g.weight());
            let better = match best {
                None => true,
                Some((w, n)) => {
                    let beats = if highest { weight > w } else { weight < w };
                    beats || (weight == w && name < n)
                }
            };
            if better {
                best = Some((weight, name));
            }
        }
        best.map(|(_, name)| name.clone()).unwrap_or_default()
    }

    /// A permission set on the user itself: its value and expiry. Wildcards are not expanded.
    fn own_permission(&self, node: &str) -> Entry {
        let now = self.now();
        self.service
            .own_nodes(&HolderRef::User(self.uuid))
            .ok()?
            .iter()
            .filter(|n| !n.is_expired(now) && n.context.applies_in(&self.view.context))
            .find_map(|n| match n.kind() {
                NodeKind::Permission(k) if k.eq_ignore_ascii_case(node) => {
                    Some((n.value, n.expiry_ms))
                }
                _ => None,
            })
    }

    /// The winning entry for the exact node among the user's own and inherited nodes.
    fn inherited_permission(&self, node: &str) -> Entry {
        self.resolved().iter().find_map(|r| match r.node.kind() {
            NodeKind::Permission(k) if k.eq_ignore_ascii_case(node) => {
                Some((r.node.value, r.node.expiry_ms))
            }
            _ => None,
        })
    }

    /// The time left of a granted, temporary permission; empty otherwise.
    fn expiry_text(&self, entry: Entry) -> String {
        match entry {
            Some((true, Some(at))) => format_duration(at - self.now()),
            _ => String::new(),
        }
    }

    /// The time left of the user's membership of a group; empty when it is permanent or none.
    fn group_expiry(&self, group: &str) -> String {
        let now = self.now();
        let expiries: Vec<Option<i64>> = self
            .service
            .own_nodes(&HolderRef::User(self.uuid))
            .unwrap_or_default()
            .iter()
            .filter(|n| n.value && !n.is_expired(now) && n.context.applies_in(&self.view.context))
            .filter(|n| matches!(n.kind(), NodeKind::Parent(p) if p.eq_ignore_ascii_case(group)))
            .map(|n| n.expiry_ms)
            .collect();
        // A permanent membership wins over any temporary one.
        if expiries.contains(&None) {
            return String::new();
        }
        expiries
            .into_iter()
            .flatten()
            .max()
            .map(|at| format_duration(at - now))
            .unwrap_or_default()
    }

    /// The prefix or suffix of a group, resolved through its parents.
    fn group_decoration(&self, group: &str, prefix: bool) -> String {
        let context = ContextSet {
            server: Some(self.service.settings().server),
            ..ContextSet::default()
        };
        let Ok(nodes) = self
            .service
            .resolved_nodes(&HolderRef::Group(group.to_owned()), &context)
        else {
            return String::new();
        };
        let text = if prefix {
            meta::prefix(&nodes)
        } else {
            meta::suffix(&nodes)
        };
        text.map(|t| clean_decoration(&t)).unwrap_or_default()
    }

    // --- tracks ---------------------------------------------------------------------------

    /// The groups of the track the user is in, in track order (lowest rank first).
    fn groups_on_track(&self, track: &str) -> impl Iterator<Item = String> + '_ {
        self.service
            .track(track)
            .map(|t| t.groups)
            .unwrap_or_default()
            .into_iter()
            .filter(|g| self.view.groups.contains(g))
    }

    /// Whether the user's primary group is on the track.
    fn on_track(&self, track: &str) -> bool {
        self.service
            .track(track)
            .is_some_and(|t| t.groups.contains(&self.view.primary_group))
    }

    /// The user's highest group on the track.
    fn current_on_track(&self, track: &str) -> Option<String> {
        self.groups_on_track(track).last()
    }

    /// The group `step` places from the user's current one on the track; empty at either end
    /// and when the user is in none of its groups.
    fn neighbour_on_track(&self, track: &str, step: isize) -> String {
        let Some(current) = self.current_on_track(track) else {
            return String::new();
        };
        let groups = self
            .service
            .track(track)
            .map(|t| t.groups)
            .unwrap_or_default();
        let Some(index) = groups.iter().position(|g| *g == current) else {
            return String::new();
        };
        index
            .checked_add_signed(step)
            .and_then(|i| groups.get(i))
            .cloned()
            .unwrap_or_default()
    }

    /// A group the user has on a comma separated list of tracks. With `first`: the tracks in
    /// the given order, the lowest group of the first track that has one. Without: both
    /// orders reversed, so the highest group of the last track that has one.
    fn group_on_tracks(&self, tracks: &str, first: bool) -> String {
        let names: Vec<&str> = tracks
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect();
        let found = |track: &&str| {
            if first {
                self.groups_on_track(track).next()
            } else {
                self.groups_on_track(track).last()
            }
        };
        let hit = if first {
            names.iter().find_map(found)
        } else {
            names.iter().rev().find_map(found)
        };
        hit.unwrap_or_default()
    }

    // --- prefix and suffix elements ---------------------------------------------------------

    /// One element of the prefix or suffix stacking: `highest`, `lowest`, `highest_own`,
    /// `lowest_own`, `highest_inherited`, `lowest_inherited`, `highest_on_track_<t>`,
    /// `lowest_on_track_<t>`, `highest_not_on_track_<t>` and `lowest_not_on_track_<t>`.
    /// Unknown elements are unresolved; an element with no candidate is empty.
    fn element(&self, element: &str, prefix: bool) -> Option<String> {
        let (highest, rest) = match element.strip_prefix("highest") {
            Some(r) => (true, r),
            None => (false, element.strip_prefix("lowest")?),
        };
        let keep: Box<dyn Fn(&str) -> bool> = match rest {
            "" => Box::new(|_| true),
            "_own" => Box::new(|source| source == "user"),
            "_inherited" => Box::new(|source| source != "user"),
            _ => {
                let (track, on) = match rest.strip_prefix("_on_track_") {
                    Some(t) => (t, true),
                    None => (rest.strip_prefix("_not_on_track_")?, false),
                };
                if track.is_empty() {
                    return None;
                }
                let groups = self
                    .service
                    .track(track)
                    .map(|t| t.groups)
                    .unwrap_or_default();
                Box::new(move |source| {
                    source
                        .strip_prefix("group:")
                        .is_some_and(|g| groups.iter().any(|x| x == g) == on)
                })
            }
        };
        let nodes = self.resolved();
        // The list is in priority order, so the first entry wins a tie.
        let mut best: Option<(i32, &str)> = None;
        for r in nodes.iter().filter(|r| r.node.value && keep(&r.source)) {
            let (weight, text) = match (r.node.kind(), prefix) {
                (NodeKind::Prefix { weight, text }, true)
                | (NodeKind::Suffix { weight, text }, false) => (weight, text),
                _ => continue,
            };
            let better = best.is_none_or(|(w, _)| if highest { weight > w } else { weight < w });
            if better {
                best = Some((weight, text));
            }
        }
        Some(
            best.map(|(_, text)| clean_decoration(text))
                .unwrap_or_default(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;
    use crate::model::Node;
    use crate::service::{ServiceSettings, TempMode};
    use crate::storage::memory::MemoryStorage;

    const U: u128 = 7;
    const HOUR: i64 = 3_600_000;

    fn service() -> (PermsService, Arc<AtomicI64>) {
        let clock = Arc::new(AtomicI64::new(1_000));
        let c = clock.clone();
        let service = PermsService::new(
            Arc::new(MemoryStorage::new()),
            ServiceSettings {
                server: "global".into(),
                default_group: "default".into(),
                limit_grants: false,
            },
            Arc::new(move || c.load(Ordering::SeqCst)),
        )
        .unwrap();
        (service, clock)
    }

    fn set(service: &PermsService, holder: &HolderRef, node: Node) {
        service.set_node(holder, node, TempMode::Replace).unwrap();
    }

    fn parent(service: &PermsService, holder: HolderRef, group: &str, expiry: Option<i64>) {
        service
            .add_parent(
                &holder,
                group,
                ContextSet::default(),
                expiry,
                TempMode::Replace,
            )
            .unwrap();
    }

    /// default < mod (weight 5, track staff) < admin (weight 10, track staff, parent mod);
    /// user 7 is in admin, with a temporary `fly` and a temporary membership of `vip`.
    fn fixture() -> (PermsService, Arc<AtomicI64>) {
        let (service, clock) = service();
        for g in ["mod", "admin", "vip"] {
            service.create_group(g).unwrap();
        }
        let group = |n: &str| HolderRef::Group(n.into());
        set(&service, &group("mod"), Node::weight(5));
        set(&service, &group("admin"), Node::weight(10));
        set(&service, &group("mod"), Node::prefix(5, "\u{a7}a[Mod] "));
        set(&service, &group("mod"), Node::suffix(5, "&7-m"));
        set(&service, &group("admin"), Node::prefix(10, "&c[Admin] "));
        set(&service, &group("mod"), Node::meta("rank", "5"));
        set(&service, &group("mod"), Node::permission("kick", true));
        set(&service, &group("mod"), Node::permission("ban.*", true));
        parent(&service, group("admin"), "mod", None);
        service.create_track("staff").unwrap();
        service.track_add("staff", "mod", None).unwrap();
        service.track_add("staff", "admin", None).unwrap();
        service.create_track("empty").unwrap();
        service
            .player_joined(U, "Steve", ContextSet::global())
            .unwrap();
        parent(&service, HolderRef::User(U), "admin", None);
        parent(&service, HolderRef::User(U), "vip", Some(1_000 + 25 * HOUR));
        let user = HolderRef::User(U);
        set(&service, &user, Node::permission("own.perm", true));
        set(
            &service,
            &user,
            Node::permission("fly", true).expiring_at(1_000 + 2 * HOUR),
        );
        (service, clock)
    }

    fn get(service: &PermsService, params: &str) -> Option<String> {
        placeholder(service, Some(U), params)
    }

    #[test]
    fn identity_and_lists() {
        let (s, _) = fixture();
        assert_eq!(get(&s, "prefix").as_deref(), Some("&c[Admin] "));
        assert_eq!(get(&s, "SUFFIX").as_deref(), Some("&7-m"));
        assert_eq!(get(&s, "primary_group_name").as_deref(), Some("default"));
        let groups = get(&s, "groups").unwrap();
        for g in ["admin", "mod", "vip", "default"] {
            assert!(groups.split(", ").any(|x| x == g), "{groups}");
        }
        assert_eq!(get(&s, "inherited_groups").as_deref(), Some("mod"));
        assert_eq!(get(&s, "highest_group_by_weight").as_deref(), Some("admin"));
        assert_eq!(
            get(&s, "lowest_group_by_weight").as_deref(),
            Some("default")
        );
    }

    #[test]
    fn groups_and_membership() {
        let (s, _) = fixture();
        assert_eq!(get(&s, "in_group_admin").as_deref(), Some("true"));
        assert_eq!(get(&s, "in_group_mod").as_deref(), Some("false"));
        assert_eq!(get(&s, "in_group_default").as_deref(), Some("true"));
        assert_eq!(get(&s, "inherits_group_mod").as_deref(), Some("true"));
        assert_eq!(get(&s, "inherits_group_nope").as_deref(), Some("false"));
        assert_eq!(get(&s, "in_group_"), None);
    }

    #[test]
    fn permissions() {
        let (s, _) = fixture();
        assert_eq!(get(&s, "has_permission_own.perm").as_deref(), Some("true"));
        assert_eq!(get(&s, "has_permission_kick").as_deref(), Some("false"));
        assert_eq!(get(&s, "inherits_permission_kick").as_deref(), Some("true"));
        assert_eq!(
            get(&s, "inherits_permission_ban.x").as_deref(),
            Some("false")
        );
        assert_eq!(get(&s, "check_permission_ban.x").as_deref(), Some("true"));
        assert_eq!(get(&s, "check_permission_other").as_deref(), Some("false"));
        assert_eq!(get(&s, "check_permission_"), None);
    }

    #[test]
    fn meta_and_context() {
        let (s, _) = fixture();
        assert_eq!(get(&s, "meta_RANK").as_deref(), Some("5"));
        assert_eq!(get(&s, "meta_missing").as_deref(), Some(""));
        assert_eq!(get(&s, "meta_"), None);
        assert_eq!(get(&s, "context_server").as_deref(), Some("global"));
        assert_eq!(get(&s, "context_world").as_deref(), Some(""));
        assert_eq!(get(&s, "context_other").as_deref(), Some(""));
        s.set_context(
            U,
            ContextSet {
                world: Some("Nether".into()),
                ..ContextSet::default()
            },
        );
        assert_eq!(get(&s, "context_world").as_deref(), Some("Nether"));
    }

    #[test]
    fn expiry_times() {
        let (s, clock) = fixture();
        assert_eq!(get(&s, "expiry_time_fly").as_deref(), Some("2h"));
        assert_eq!(get(&s, "inherited_expiry_time_fly").as_deref(), Some("2h"));
        assert_eq!(get(&s, "expiry_time_own.perm").as_deref(), Some(""));
        assert_eq!(get(&s, "expiry_time_kick").as_deref(), Some(""));
        assert_eq!(get(&s, "inherited_expiry_time_kick").as_deref(), Some(""));
        assert_eq!(get(&s, "group_expiry_time_vip").as_deref(), Some("1d 1h"));
        assert_eq!(get(&s, "group_expiry_time_admin").as_deref(), Some(""));
        assert_eq!(get(&s, "group_expiry_time_none").as_deref(), Some(""));
        clock.fetch_add(3 * HOUR, Ordering::SeqCst);
        assert_eq!(get(&s, "expiry_time_fly").as_deref(), Some(""));
    }

    #[test]
    fn tracks() {
        let (s, _) = fixture();
        assert_eq!(get(&s, "on_track_staff").as_deref(), Some("false"));
        assert_eq!(
            get(&s, "has_groups_on_track_staff").as_deref(),
            Some("true")
        );
        assert_eq!(
            get(&s, "has_groups_on_track_empty").as_deref(),
            Some("false")
        );
        assert_eq!(
            get(&s, "has_groups_on_track_nope").as_deref(),
            Some("false")
        );
        assert_eq!(
            get(&s, "current_group_on_track_staff").as_deref(),
            Some("admin")
        );
        assert_eq!(
            get(&s, "previous_group_on_track_staff").as_deref(),
            Some("mod")
        );
        assert_eq!(get(&s, "next_group_on_track_staff").as_deref(), Some(""));
        assert_eq!(get(&s, "current_group_on_track_empty").as_deref(), Some(""));
        assert_eq!(
            get(&s, "first_group_on_tracks_empty,staff").as_deref(),
            Some("mod")
        );
        assert_eq!(
            get(&s, "last_group_on_tracks_staff,empty").as_deref(),
            Some("admin")
        );
        assert_eq!(get(&s, "first_group_on_tracks_nope").as_deref(), Some(""));
        s.set_primary_group(U, "mod").unwrap();
        assert_eq!(get(&s, "on_track_staff").as_deref(), Some("true"));
        // The user still inherits admin, so the current group stays the highest one.
        assert_eq!(
            get(&s, "current_group_on_track_staff").as_deref(),
            Some("admin")
        );
    }

    #[test]
    fn group_decorations_and_elements() {
        let (s, _) = fixture();
        assert_eq!(get(&s, "group_prefix_mod").as_deref(), Some("&a[Mod] "));
        assert_eq!(get(&s, "group_suffix_admin").as_deref(), Some("&7-m"));
        assert_eq!(get(&s, "group_prefix_nope").as_deref(), Some(""));
        let p = |e: &str| get(&s, &format!("prefix_element_{e}"));
        assert_eq!(p("highest").as_deref(), Some("&c[Admin] "));
        assert_eq!(p("lowest").as_deref(), Some("&a[Mod] "));
        assert_eq!(p("highest_own").as_deref(), Some(""));
        assert_eq!(p("highest_inherited").as_deref(), Some("&c[Admin] "));
        assert_eq!(p("highest_on_track_staff").as_deref(), Some("&c[Admin] "));
        assert_eq!(p("highest_not_on_track_staff").as_deref(), Some(""));
        assert_eq!(p("bogus"), None);
        assert_eq!(p(""), None);
        assert_eq!(get(&s, "suffix_element_lowest").as_deref(), Some("&7-m"));
    }

    #[test]
    fn unresolved_cases() {
        let (s, _) = fixture();
        assert_eq!(placeholder(&s, None, "prefix"), None);
        assert_eq!(placeholder(&s, Some(99), "prefix"), None);
        assert_eq!(get(&s, ""), None);
        assert_eq!(get(&s, "nope"), None);
        assert_eq!(get(&s, &"x".repeat(1_000_000)), None);
        assert_eq!(get(&s, &format!("meta_{}", "k".repeat(300))), None);
    }

    #[test]
    fn aliases_answer_like_their_canonical_names() {
        let (s, _) = fixture();
        assert_eq!(get(&s, "group"), get(&s, "primary_group_name"));
        assert_eq!(get(&s, "primary_group"), get(&s, "primary_group_name"));
        assert_eq!(get(&s, "GROUP").as_deref(), Some("default"));
        // `has_<node>` is `has_permission_<node>`: the player's own node only, no wildcards.
        assert_eq!(get(&s, "has_own.perm").as_deref(), Some("true"));
        assert_eq!(get(&s, "has_kick").as_deref(), Some("false"));
        assert_eq!(get(&s, "has_ban.x").as_deref(), Some("false"));
        assert_eq!(get(&s, "has_*").as_deref(), Some("false"));
        assert_eq!(get(&s, "has_\u{e4}\u{1F600}").as_deref(), Some("false"));
        assert_eq!(get(&s, "has_"), None);
        // The longer `has_` names with an empty argument stay unresolved.
        assert_eq!(get(&s, "has_permission_"), None);
        assert_eq!(get(&s, "has_groups_on_track_"), None);
        // `has_permission_<node>` is not read as the alias for the node `permission_<node>`.
        assert_eq!(get(&s, "has_permission_own.perm").as_deref(), Some("true"));
        assert_eq!(
            get(&s, "has_groups_on_track_staff").as_deref(),
            Some("true")
        );
    }

    #[test]
    fn whitespace_unknown_and_oversized_input() {
        let (s, _) = fixture();
        assert_eq!(get(&s, "group_prefix_mod").as_deref(), Some("&a[Mod] "));
        assert_eq!(get(&s, " Prefix ").as_deref(), Some("&c[Admin] "));
        assert_eq!(get(&s, "prefixx"), None);
        assert_eq!(get(&s, &format!("has_{}", "k".repeat(300))), None);
        assert_eq!(placeholder(&s, Some(8), "groups"), None);
        assert_eq!(placeholder(&s, None, "groups"), None);
    }
}
