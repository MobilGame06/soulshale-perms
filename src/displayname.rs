//! Display name: shows a player's prefix and suffix in the name other parts of the server use
//! (death messages, kick messages, plugins that read the display name).
//!
//! Off by default (`display_name.enabled`). The display name is built from
//! `display_name.format` with the same prefix and suffix as the chat line (cleaned, `&` codes,
//! hex colours). It is set again after every change that can alter the prefix or suffix of an
//! online player, and reset to the plain name when the feature is disabled or the player has
//! neither a prefix nor a suffix. Only names this plugin set are ever reset, so the display
//! name another plugin set is never touched.
//!
//! The listener on the service may run on any thread and must not call into the host, so it
//! only schedules a task on the player's own owner. That task reads the current view and the
//! current config, so several quick changes end in the right state.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use soulshale_plugin::prelude::*;
use soulshale_plugin::{ErrorCode, Owner, scheduler};

use crate::lifecycle::players_to_refresh;
use crate::service::PermsService;
use crate::settings::Settings;
use crate::state::{lock, u128_to_uuid};
use crate::text::{clean_decoration, visible_decoration};

/// The format used when the configured one is empty or has no `{name}`.
pub const DEFAULT_FORMAT: &str = "{prefix}{name}{suffix}";

/// Longest format, in characters, that is used.
const MAX_FORMAT_CHARS: usize = 128;

/// Ticks between a change and the call that applies it.
const DELAY_TICKS: u64 = 1;

/// The format to use: cleaned like a prefix (control characters removed, `\u{a7}` read as `&`),
/// cut to [`MAX_FORMAT_CHARS`], the default when it is blank or does not contain `{name}` (the
/// player's name must stay readable).
pub(crate) fn effective_format(configured: &str) -> String {
    let cut: String = clean_decoration(configured)
        .chars()
        .take(MAX_FORMAT_CHARS)
        .collect();
    if cut.trim().is_empty() || !cut.contains("{name}") {
        DEFAULT_FORMAT.to_owned()
    } else {
        cut
    }
}

/// The `&` text of the display name, or `None` when the plain name should show (the feature
/// is off, or no visible prefix and no visible suffix is left).
///
/// `{prefix}`, `{name}` and `{suffix}` are replaced in a single pass, so a prefix that itself
/// contains `{name}` stays literal. Each part is followed (prefix) or preceded (suffix) by a
/// reset code so the colours of one part do not leak into the next, like in the chat line.
/// Other braces stay as they are. A `&` or `§` in the name is dropped.
pub(crate) fn target(
    enabled: bool,
    format: &str,
    name: &str,
    prefix: Option<&str>,
    suffix: Option<&str>,
) -> Option<String> {
    if !enabled {
        return None;
    }
    let prefix = prefix.and_then(visible_decoration);
    let suffix = suffix.and_then(visible_decoration);
    if prefix.is_none() && suffix.is_none() {
        return None;
    }
    let name: String = name
        .chars()
        .filter(|c| !matches!(c, '&' | '\u{a7}'))
        .collect();
    let format = effective_format(format);
    let mut out = String::with_capacity(format.len() + name.len() + 64);
    let mut rest = format.as_str();
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        if let Some(after) = tail.strip_prefix("{prefix}") {
            if let Some(p) = &prefix {
                out.push_str(p);
                out.push_str("&r");
            }
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{name}") {
            out.push_str(&name);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{suffix}") {
            if let Some(s) = &suffix {
                out.push_str("&r");
                out.push_str(s);
            }
            rest = after;
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    Some(out)
}

/// What a sync did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Set,
    Reset,
    Unchanged,
    Failed,
}

/// The call into the host, behind a trait so tests can replace it.
pub(crate) trait NameSink {
    /// Sets the display name from `&` text, or resets it to the plain name for `None`.
    fn set(&self, player: u128, text: Option<&str>) -> Result<()>;
}

struct HostSink;

impl NameSink for HostSink {
    fn set(&self, player: u128, text: Option<&str>) -> Result<()> {
        let name = match text {
            Some(text) => Text::legacy(text),
            // An empty text shows the name again.
            None => Text::plain(""),
        };
        Player::new(u128_to_uuid(player)).set_display_name(&name)
    }
}

/// The display names this plugin set, by player.
#[derive(Default)]
pub(crate) struct Applied(Mutex<HashMap<u128, String>>);

impl Applied {
    /// Brings the player's display name to `desired`, calling the sink only when that changes
    /// something. A failed call keeps the old record so the next change tries again; a player
    /// the host no longer knows is forgotten.
    pub(crate) fn sync(&self, player: u128, desired: Option<&str>, sink: &dyn NameSink) -> Outcome {
        let current = lock(&self.0).get(&player).cloned();
        if current.as_deref() == desired {
            return Outcome::Unchanged;
        }
        match sink.set(player, desired) {
            Ok(()) => {
                let mut map = lock(&self.0);
                match desired {
                    Some(text) => {
                        map.insert(player, text.to_owned());
                        Outcome::Set
                    }
                    None => {
                        map.remove(&player);
                        Outcome::Reset
                    }
                }
            }
            Err(error) => {
                if error.code() == ErrorCode::NotFound {
                    lock(&self.0).remove(&player);
                } else {
                    soulshale_plugin::debug!("could not set a display name: {error}");
                }
                Outcome::Failed
            }
        }
    }

    /// Drops the record of a player that left (the host clears the name itself).
    pub(crate) fn forget(&self, player: u128) {
        lock(&self.0).remove(&player);
    }

    /// Whether no name is recorded (nothing to take back).
    pub(crate) fn is_empty(&self) -> bool {
        lock(&self.0).is_empty()
    }

    #[cfg(test)]
    pub(crate) fn get(&self, player: u128) -> Option<String> {
        lock(&self.0).get(&player).cloned()
    }
}

/// The players with a refresh task that has not run yet, so a burst of changes (a group edit
/// with 1000 players online, a loop of parent changes) schedules one task per player instead
/// of one per change. The task reads the latest state when it runs, so nothing is lost.
#[derive(Default)]
pub(crate) struct Pending(Mutex<HashSet<u128>>);

impl Pending {
    /// Marks the player; `true` when a task has to be scheduled (none is waiting).
    pub(crate) fn claim(&self, player: u128) -> bool {
        lock(&self.0).insert(player)
    }

    /// The task of the player runs now (or could not be scheduled, or the player left).
    pub(crate) fn release(&self, player: u128) {
        lock(&self.0).remove(&player);
    }
}

static APPLIED: LazyLock<Applied> = LazyLock::new(Applied::default);
static PENDING: LazyLock<Pending> = LazyLock::new(Pending::default);

/// Re-reads the player's view and the config and applies the result. Must run on the owner of
/// the player.
pub(crate) fn refresh(
    service: &PermsService,
    settings: &Settings,
    applied: &Applied,
    sink: &dyn NameSink,
    player: u128,
) -> Outcome {
    let Some(view) = service.view(player) else {
        applied.forget(player);
        return Outcome::Unchanged;
    };
    let enabled = settings.display_name_enabled();
    let format = settings.display_name_format();
    let (prefix, suffix) = (view.prefix.as_deref(), view.suffix.as_deref());
    let desired = target(enabled, &format, &view.name, prefix, suffix);
    applied.sync(player, desired.as_deref(), sink)
}

/// Schedules the refresh of one player on its own owner.
/// A task that is already waiting for the player covers this change too.
fn schedule(service: Arc<PermsService>, settings: Settings, player: u128) {
    if !PENDING.claim(player) {
        return;
    }
    let scheduled = scheduler::run_on(
        Owner::of_entity(u128_to_uuid(player)),
        DELAY_TICKS,
        move |_| {
            PENDING.release(player);
            refresh(&service, &settings, &APPLIED, &HostSink, player);
            Ok(())
        },
    );
    if let Err(error) = scheduled {
        PENDING.release(player);
        soulshale_plugin::debug!("could not schedule a display name update: {error}");
    }
}

/// A player left.
pub fn left(player: u128) {
    APPLIED.forget(player);
    // The task of a player that left may never run: do not block the next join.
    PENDING.release(player);
}

/// Wires the feature: refreshes the affected online players after every change of the model
/// (join, groups, prefix, suffix, parents, weight, meta, reload, import, editor).
pub fn register(settings: Settings, service: Arc<PermsService>) {
    // The listener owns what it needs (no statics), so a plugin reload that keeps the library
    // loaded still works on the new service.
    let for_listener = service.clone();
    service.on_change(Box::new(move |change| {
        // Off and nothing to take back: no task at all for every permission change.
        if !settings.display_name_enabled() && APPLIED.is_empty() {
            return;
        }
        for player in players_to_refresh(change, &for_listener.online_uuids()) {
            schedule(for_listener.clone(), settings, player);
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const F: &str = DEFAULT_FORMAT;

    fn t(prefix: Option<&str>, suffix: Option<&str>) -> Option<String> {
        target(true, F, "Steve", prefix, suffix)
    }

    #[test]
    fn disabled_gives_the_plain_name() {
        assert_eq!(target(false, F, "Steve", Some("&c[A] "), None), None);
    }

    #[test]
    fn no_prefix_and_no_suffix_gives_the_plain_name() {
        assert_eq!(t(None, None), None);
        assert_eq!(t(Some(""), Some("   ")), None);
        assert_eq!(t(Some("\n\t"), None), None);
    }

    #[test]
    fn prefix_and_suffix_surround_the_name() {
        assert_eq!(
            t(Some("&c[Admin] "), Some(" &7*")).as_deref(),
            Some("&c[Admin] &rSteve&r &7*")
        );
        assert_eq!(t(Some("&c[A] "), None).as_deref(), Some("&c[A] &rSteve"));
        assert_eq!(t(None, Some("&7!")).as_deref(), Some("Steve&r&7!"));
    }

    #[test]
    fn hex_colours_and_section_signs_are_kept_like_in_chat() {
        assert_eq!(
            t(Some("&#ff8800[X] "), None).as_deref(),
            Some("&#ff8800[X] &rSteve")
        );
        assert_eq!(
            t(Some("\u{a7}c[X] "), None).as_deref(),
            Some("&c[X] &rSteve")
        );
    }

    #[test]
    fn control_characters_in_a_prefix_are_removed() {
        assert_eq!(t(Some("&c[A]\n "), None).as_deref(), Some("&c[A] &rSteve"));
    }

    #[test]
    fn long_prefixes_are_cut_like_in_chat() {
        let long = "x".repeat(10_000);
        let out = t(Some(&long), None).unwrap();
        assert!(out.chars().count() <= crate::text::MAX_DECORATION_CHARS + "&rSteve".len());
    }

    #[test]
    fn long_and_unicode_names_are_kept() {
        let name = "N".repeat(64);
        assert_eq!(
            target(true, F, &name, Some("[A]"), None),
            Some(format!("[A]&r{name}"))
        );
        assert_eq!(
            target(true, F, "Zoë_日本", Some("[A]"), None).as_deref(),
            Some("[A]&rZoë_日本")
        );
    }

    #[test]
    fn ampersands_in_the_name_are_dropped() {
        assert_eq!(
            target(true, F, "a&cb\u{a7}4", Some("[A]"), None).as_deref(),
            Some("[A]&racb4")
        );
    }

    #[test]
    fn placeholders_are_replaced_in_one_pass() {
        let out = t(Some("{name}"), Some("{suffix}")).unwrap();
        assert_eq!(out, "{name}&rSteve&r{suffix}");
    }

    #[test]
    fn other_braces_and_literal_text_stay() {
        let out = target(true, "<{prefix}{name}> {x} {", "Steve", Some("A"), None).unwrap();
        assert_eq!(out, "<A&rSteve> {x} {");
        let out = target(true, "{{name}}", "Steve", Some("A"), None).unwrap();
        assert_eq!(out, "{Steve}");
    }

    #[test]
    fn a_format_without_name_falls_back_to_the_default() {
        assert_eq!(effective_format(""), DEFAULT_FORMAT);
        assert_eq!(effective_format("   "), DEFAULT_FORMAT);
        assert_eq!(effective_format("{prefix}"), DEFAULT_FORMAT);
        assert_eq!(effective_format("[{name}]"), "[{name}]");
    }

    #[test]
    fn a_long_format_is_cut() {
        let format = format!("{{name}}{}", "y".repeat(500));
        assert_eq!(effective_format(&format).chars().count(), MAX_FORMAT_CHARS);
    }

    #[test]
    fn section_signs_and_control_characters_in_the_format_are_cleaned() {
        assert_eq!(effective_format("\u{a7}c{name}\n"), "&c{name}");
        assert_eq!(effective_format("\n\0"), DEFAULT_FORMAT);
    }

    #[test]
    fn a_burst_of_changes_claims_one_task_per_player() {
        let pending = Pending::default();
        assert!(pending.claim(1));
        assert!(!pending.claim(1));
        assert!(pending.claim(2));
        pending.release(1);
        assert!(pending.claim(1));
        // Releasing a player that has nothing waiting is harmless.
        pending.release(9);
    }

    #[test]
    fn nothing_is_recorded_until_a_name_is_set() {
        let (applied, sink) = (Applied::default(), Mock::default());
        assert!(applied.is_empty());
        applied.sync(1, Some("a"), &sink);
        assert!(!applied.is_empty());
        applied.sync(1, None, &sink);
        assert!(applied.is_empty());
    }

    #[test]
    fn a_cut_inside_name_placeholder_falls_back() {
        let format = format!("{}{{name}}", "y".repeat(126));
        assert_eq!(effective_format(&format), DEFAULT_FORMAT);
    }

    #[derive(Default)]
    struct Mock {
        calls: RefCell<Vec<(u128, Option<String>)>>,
        fail: RefCell<Option<ErrorCode>>,
    }

    impl NameSink for Mock {
        fn set(&self, player: u128, text: Option<&str>) -> Result<()> {
            if let Some(code) = *self.fail.borrow() {
                return Err(Error::new(code, "mock"));
            }
            self.calls
                .borrow_mut()
                .push((player, text.map(str::to_owned)));
            Ok(())
        }
    }

    #[test]
    fn sync_sets_then_skips_the_same_value() {
        let (applied, sink) = (Applied::default(), Mock::default());
        assert_eq!(applied.sync(1, Some("a"), &sink), Outcome::Set);
        assert_eq!(applied.sync(1, Some("a"), &sink), Outcome::Unchanged);
        assert_eq!(applied.sync(1, Some("b"), &sink), Outcome::Set);
        assert_eq!(sink.calls.borrow().len(), 2);
        assert_eq!(applied.get(1).as_deref(), Some("b"));
    }

    #[test]
    fn sync_resets_only_what_it_set() {
        let (applied, sink) = (Applied::default(), Mock::default());
        // Nothing was set by us: a foreign display name is never touched.
        assert_eq!(applied.sync(1, None, &sink), Outcome::Unchanged);
        assert!(sink.calls.borrow().is_empty());
        applied.sync(1, Some("a"), &sink);
        assert_eq!(applied.sync(1, None, &sink), Outcome::Reset);
        assert_eq!(sink.calls.borrow().last().unwrap(), &(1, None));
        assert_eq!(applied.get(1), None);
        assert_eq!(applied.sync(1, None, &sink), Outcome::Unchanged);
    }

    #[test]
    fn players_are_tracked_separately() {
        let (applied, sink) = (Applied::default(), Mock::default());
        applied.sync(1, Some("a"), &sink);
        applied.sync(2, Some("a"), &sink);
        assert_eq!(sink.calls.borrow().len(), 2);
        applied.sync(1, None, &sink);
        assert_eq!(applied.get(2).as_deref(), Some("a"));
    }

    #[test]
    fn a_failed_call_is_retried_and_never_panics() {
        let (applied, sink) = (Applied::default(), Mock::default());
        *sink.fail.borrow_mut() = Some(ErrorCode::Other);
        assert_eq!(applied.sync(1, Some("a"), &sink), Outcome::Failed);
        assert_eq!(applied.get(1), None);
        *sink.fail.borrow_mut() = None;
        assert_eq!(applied.sync(1, Some("a"), &sink), Outcome::Set);
    }

    #[test]
    fn a_player_that_is_gone_is_forgotten() {
        let (applied, sink) = (Applied::default(), Mock::default());
        applied.sync(1, Some("a"), &sink);
        *sink.fail.borrow_mut() = Some(ErrorCode::NotFound);
        assert_eq!(applied.sync(1, None, &sink), Outcome::Failed);
        assert_eq!(applied.get(1), None);
    }

    #[test]
    fn forget_allows_a_fresh_set_after_rejoin() {
        let (applied, sink) = (Applied::default(), Mock::default());
        applied.sync(1, Some("a"), &sink);
        applied.forget(1);
        assert_eq!(applied.sync(1, Some("a"), &sink), Outcome::Set);
    }
}
