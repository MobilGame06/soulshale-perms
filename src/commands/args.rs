//! Shared helpers of the commands: the registry of permission nodes, argument parsing, finding
//! users, the reply context and tab completion.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use soulshale_plugin::prelude::*;
use soulshale_plugin::{Invocation, OfflinePlayer, Sender};

use crate::error::PermsError;
use crate::lang::{Lang, Msg, lang_of, text};
use crate::model::NodeKind;
use crate::resolve::effective::VISIBLE_PREFIX;
use crate::service::{Acting, Actor, HolderRef, PermsService, format_uuid, parse_uuid};
use crate::state::{Perms, uuid_to_u128};
use crate::storage::json::valid_name;

pub use super::parse::{
    ArgError, context_parts, context_suffix, parse_context, parse_duration_tail, parse_set_args,
    parse_temp_args, parse_value_tail, parse_value_temp_tail,
};

/// Every permission node the commands require, filled while the command tree is built.
static NODES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The full node `soulshale-perms.<suffix>` of a command; remembered for registration.
pub fn perm_node(suffix: &str) -> String {
    let full = format!("soulshale-perms.{suffix}");
    let mut nodes = NODES.lock().unwrap_or_else(|e| e.into_inner());
    if !nodes.contains(&full) {
        nodes.push(full.clone());
    }
    full
}

/// The synthetic visibility node `soulshale-perms.visible.<path>` of a container literal;
/// `<path>` is the dotted path of the permission nodes below it. It is remembered for
/// registration like every node. The provider answers it from what the player may do below
/// the path, so a container is only reachable for players who may use one of its children.
pub fn visible_node(path: &str) -> String {
    perm_node(&format!("visible.{path}"))
}

/// Every node asked for through [`perm_node`], in the order they were first used. Includes the
/// synthetic visibility nodes.
pub fn registered_nodes() -> Vec<String> {
    NODES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Whether a node is a synthetic visibility node.
pub fn is_visible_node(node: &str) -> bool {
    node.starts_with(VISIBLE_PREFIX)
}

/// The nodes worth suggesting to a user (editor autocomplete, tab completion): the registered
/// nodes without the synthetic visibility nodes.
pub fn listed_nodes() -> Vec<String> {
    let mut nodes = registered_nodes();
    nodes.retain(|n| !is_visible_node(n));
    nodes
}

/// The current time in milliseconds since the Unix epoch (the service's clock).
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Whether a node is a group membership, a prefix, a suffix or meta (not a plain permission).
pub fn is_permission(kind: &NodeKind<'_>) -> bool {
    matches!(kind, NodeKind::Permission(_))
}

/// Which kind of holder a command works on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    User,
    Group,
}

impl Kind {
    /// The name of the command argument that holds the user or group.
    pub const fn arg(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Group => "group",
        }
    }

    /// The area of the permission nodes.
    pub const fn area(self) -> &'static str {
        self.arg()
    }
}

/// The most list lines one command prints; the rest is summarised as "... and N more".
pub const MAX_LINES: usize = 50;

/// The most tab-completion suggestions one argument offers.
pub const MAX_SUGGESTIONS: usize = 100;

/// The first `max` items and how many were left out.
pub fn cap_lines<T>(items: &[T], max: usize) -> (&[T], usize) {
    let shown = items.len().min(max);
    (&items[..shown], items.len() - shown)
}

/// The reply context of one command run.
pub struct Cx<'a, 'b> {
    pub perms: &'a Perms,
    pub inv: &'a Invocation<'b>,
    pub lang: Lang,
}

impl<'a, 'b> Cx<'a, 'b> {
    pub fn new(perms: &'a Perms, inv: &'a Invocation<'b>) -> Self {
        let lang = match inv.sender() {
            Sender::Player(uuid) => lang_of(perms, uuid),
            _ => Lang::En,
        };
        Self { perms, inv, lang }
    }

    /// Who runs the command: a player is limited by `security.limit_grants`, the console,
    /// command blocks and everything else are not.
    pub fn actor(&self) -> Actor {
        match self.inv.sender() {
            Sender::Player(uuid) => Actor::Player(uuid_to_u128(uuid)),
            _ => Actor::Console,
        }
    }

    /// The service for this command: its mutating methods act on behalf of the sender.
    pub fn svc(&self) -> Acting<'a> {
        self.perms.service.acting(self.actor())
    }

    /// A text argument, empty when absent.
    pub fn arg(&self, name: &str) -> String {
        let direct = self.inv.string(name).unwrap_or_default();
        if !direct.is_empty() {
            return direct.to_owned();
        }
        // `node` and `args` may come as one greedy `line` (a node can hold `*`).
        let line = self.inv.string("line").unwrap_or_default().trim();
        let (node, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        match name {
            "node" => node.to_owned(),
            "args" => rest.trim().to_owned(),
            _ => String::new(),
        }
    }

    pub fn say(&self, msg: Msg, args: &[&str]) -> Result<()> {
        self.inv.reply(&text(self.lang, msg, args))
    }

    /// A small plain word in the sender's language.
    pub fn word(&self, msg: Msg, args: &[&str]) -> String {
        crate::lang::word(self.lang, msg, args)
    }

    /// A message as MiniMessage markup, for building lists.
    pub fn line(&self, msg: Msg, args: &[&str]) -> String {
        crate::lang::render(self.lang, msg, args)
    }

    /// Sends a prepared line of markup.
    pub fn say_markup(&self, markup: &str) -> Result<()> {
        self.inv.reply(&Text::mini(markup))
    }

    /// A header followed by the lines, at most [`MAX_LINES`] of them.
    pub fn list(&self, header: &str, lines: &[String]) -> Result<()> {
        let (shown, hidden) = cap_lines(lines, MAX_LINES);
        self.say_markup(header)?;
        for line in shown {
            self.say_markup(line)?;
        }
        if hidden > 0 {
            self.say_markup(&self.line(Msg::More, &[&hidden.to_string()]))?;
        }
        Ok(())
    }

    /// Replies and reports success.
    pub fn done(&self, msg: Msg, args: &[&str]) -> Result<i32> {
        self.say(msg, args)?;
        Ok(1)
    }

    /// Replies and reports failure.
    pub fn fail(&self, msg: Msg, args: &[&str]) -> Result<i32> {
        self.say(msg, args)?;
        Ok(0)
    }

    /// Reports a service error with its text.
    pub fn error(&self, error: &PermsError) -> Result<i32> {
        if let PermsError::Limit(violation) = error {
            self.say_markup(&crate::lang::violation(self.lang, violation))?;
            return Ok(0);
        }
        self.fail(Msg::Error, &[&error.to_string()])
    }

    /// Reports an argument that could not be parsed.
    pub fn arg_error(&self, error: &ArgError) -> Result<i32> {
        match error {
            ArgError::Bool(v) => self.fail(Msg::BadBool, &[v]),
            ArgError::Duration { input, reason } => self.fail(Msg::BadDuration, &[input, reason]),
            ArgError::Context(v) => self.fail(Msg::BadContext, &[v]),
            ArgError::Mode(v) => self.fail(Msg::BadMode, &[v]),
            ArgError::Missing(what) => self.fail(Msg::MissingArg, &[what]),
        }
    }
}

/// What a command works on: the holder, its label and the reply context.
pub struct Target<'a, 'b> {
    pub cx: Cx<'a, 'b>,
    pub holder: HolderRef,
    /// `user Name` or `group name`, in the sender's language.
    pub label: String,
    /// The user's UUID, for users.
    pub uuid: Option<u128>,
    /// The user's name or the group's name.
    pub name: String,
}

/// Finds the user or group a command names. Replies with an error and gives `None` when it
/// is unknown.
pub fn target<'a, 'b>(
    perms: &'a Perms,
    inv: &'a Invocation<'b>,
    kind: Kind,
) -> Result<Option<Target<'a, 'b>>> {
    let cx = Cx::new(perms, inv);
    let input = cx.arg(kind.arg());
    match kind {
        Kind::Group => {
            let Some(name) = group_name_arg(&input) else {
                cx.say(Msg::BadGroupName, &[&input])?;
                return Ok(None);
            };
            let label = cx.word(Msg::HolderGroup, &[&name]);
            Ok(Some(Target {
                cx,
                holder: HolderRef::Group(name.clone()),
                label,
                uuid: None,
                name,
            }))
        }
        Kind::User => match resolve_user(perms, &input) {
            Some((uuid, name)) => {
                let label = cx.word(Msg::HolderUser, &[&name]);
                Ok(Some(Target {
                    cx,
                    holder: HolderRef::User(uuid),
                    label,
                    uuid: Some(uuid),
                    name,
                }))
            }
            None => {
                cx.say(Msg::UnknownUser, &[&input])?;
                Ok(None)
            }
        },
    }
}

/// A group name as typed: lower-cased, or `None` when it cannot be the name of a group
/// (empty, too long, characters outside `a-z0-9_-`, reserved file names).
pub fn group_name_arg(input: &str) -> Option<String> {
    let name = input.to_ascii_lowercase();
    valid_name(&name).then_some(name)
}

/// Finds a user by online name, server-known name, stored name or UUID text.
pub fn resolve_user(perms: &Perms, input: &str) -> Option<(u128, String)> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Ok(player) = Player::find(input) {
        let name = player.name().unwrap_or_else(|_| input.to_owned());
        return Some((uuid_to_u128(player.uuid()), name));
    }
    if let Ok((offline, name)) = OfflinePlayer::find(input) {
        let name = if name.is_empty() {
            input.to_owned()
        } else {
            name
        };
        return Some((uuid_to_u128(offline.uuid), name));
    }
    resolve_known(&perms.service, input)
}

/// The part of [`resolve_user`] that needs no running server: a stored name (any case) or a
/// UUID text (32 hex digits, with or without dashes). A name wins over a UUID, but no player
/// name can look like a UUID. Text such as `@name`, a 33-digit hex string or a UUID with the
/// dashes in the wrong places is not understood and gives `None`.
pub fn resolve_known(svc: &PermsService, input: &str) -> Option<(u128, String)> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Ok(Some(found)) = svc.find_user_by_name(input) {
        return Some((found.uuid, found.name));
    }
    let uuid = parse_uuid(input).ok()?;
    let name = match svc.user(uuid) {
        Ok(Some(user)) if !user.name.is_empty() => user.name,
        _ => format_uuid(uuid),
    };
    Some((uuid, name))
}

/// Names of the online players, for tab completion.
pub fn online_names() -> Vec<String> {
    Player::online()
        .unwrap_or_default()
        .iter()
        .filter_map(|p| p.name().ok())
        .collect()
}

/// Keeps the items that start with `typed` (ignoring case), at most [`MAX_SUGGESTIONS`] of
/// them. Items with whitespace are dropped: they would split the argument they complete.
pub fn starting_with(typed: &str, items: Vec<String>) -> Vec<String> {
    let typed = typed.to_lowercase();
    items
        .into_iter()
        .filter(|i| !i.contains(char::is_whitespace) && i.to_lowercase().starts_with(&typed))
        .take(MAX_SUGGESTIONS)
        .collect()
}

/// Known permission nodes: the plugin's own and the ones groups hold.
pub fn permission_candidates(perms: &Perms, typed: &str) -> Vec<String> {
    let mut nodes = listed_nodes();
    for name in perms.service.group_names() {
        if let Some(group) = perms.service.group(&name) {
            nodes.extend(
                group
                    .nodes
                    .iter()
                    .filter(|n| is_permission(&n.kind()))
                    .map(|n| n.key.clone()),
            );
        }
    }
    nodes.sort();
    nodes.dedup();
    starting_with(typed, nodes)
}

/// Typical durations.
pub const DURATIONS: [&str; 8] = ["30m", "1h", "6h", "12h", "1d", "7d", "30d", "1d12h"];

/// Context tokens to offer.
pub fn context_candidates(perms: &Perms) -> Vec<String> {
    let mut items = vec![
        format!("server={}", perms.service.settings().server),
        "world=world".to_owned(),
        "world=world_nether".to_owned(),
        "world=world_the_end".to_owned(),
    ];
    items.extend(
        ["survival", "creative", "adventure", "spectator"].map(|m| format!("gamemode={m}")),
    );
    items
}

/// Completes the last word of a free-form tail. `slots[i]` holds what fits at the i-th word,
/// `rest` what fits after the last slot. Results contain the whole tail typed so far, because
/// the suggestion replaces the argument.
pub fn tail_suggestions(remaining: &str, slots: &[Vec<String>], rest: &[String]) -> Vec<String> {
    let (done, partial) = match remaining.rfind(char::is_whitespace) {
        Some(at) => remaining.split_at(at + 1),
        None => ("", remaining),
    };
    let index = done.split_whitespace().count();
    let items = slots.get(index).map_or(rest, Vec::as_slice);
    starting_with(partial, items.to_vec())
        .into_iter()
        .map(|item| format!("{done}{item}"))
        .collect()
}

/// Strings of a slice as owned strings.
pub fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_suggestions_complete_the_last_word() {
        let slots = vec![owned(&["true", "false"]), owned(&["1d", "1h"])];
        let rest = owned(&["server=x"]);
        assert_eq!(tail_suggestions("", &slots, &rest), ["true", "false"]);
        assert_eq!(tail_suggestions("tr", &slots, &rest), ["true"]);
        assert_eq!(
            tail_suggestions("true ", &slots, &rest),
            ["true 1d", "true 1h"]
        );
        assert_eq!(
            tail_suggestions("true 1d se", &slots, &rest),
            ["true 1d server=x"]
        );
    }

    #[test]
    fn nodes_are_remembered_once() {
        let a = perm_node("test.once");
        assert_eq!(a, "soulshale-perms.test.once");
        perm_node("test.once");
        let count = registered_nodes().iter().filter(|n| **n == a).count();
        assert_eq!(count, 1);
    }

    use std::sync::Arc;

    use crate::model::ContextSet;
    use crate::service::ServiceSettings;
    use crate::storage::memory::MemoryStorage;

    fn service() -> PermsService {
        let settings = ServiceSettings {
            server: "main".to_owned(),
            default_group: "default".to_owned(),
            limit_grants: false,
        };
        PermsService::new(Arc::new(MemoryStorage::new()), settings, Arc::new(|| 1_000))
            .expect("service")
    }

    #[test]
    fn long_lists_are_cut_with_a_count() {
        let many: Vec<usize> = (0..10_000).collect();
        let (shown, hidden) = cap_lines(&many, MAX_LINES);
        assert_eq!((shown.len(), hidden), (MAX_LINES, 10_000 - MAX_LINES));
        let (shown, hidden) = cap_lines(&many[..MAX_LINES], MAX_LINES);
        assert_eq!((shown.len(), hidden), (MAX_LINES, 0));
        assert_eq!(cap_lines::<u8>(&[], MAX_LINES), (&[][..], 0));
    }

    #[test]
    fn starting_with_ignores_case_and_caps() {
        let items = owned(&["Alpha", "alps", "beta"]);
        assert_eq!(starting_with("AL", items.clone()), ["Alpha", "alps"]);
        assert_eq!(starting_with("", items.clone()).len(), 3);
        assert!(starting_with("z", items).is_empty());
        let many: Vec<String> = (0..10_000).map(|i| format!("n{i}")).collect();
        assert_eq!(starting_with("n", many.clone()).len(), MAX_SUGGESTIONS);
        assert_eq!(tail_suggestions("", &[many], &[]).len(), MAX_SUGGESTIONS);
    }

    #[test]
    fn starting_with_never_offers_text_with_whitespace() {
        let items = owned(&["a b", "a\tb", "ab", "a\nb"]);
        assert_eq!(starting_with("a", items), ["ab"]);
    }

    #[test]
    fn tail_suggestions_edge_cases() {
        let slots = vec![owned(&["true", "false"])];
        let rest = owned(&["server=x"]);
        // Several spaces and tabs: the finished words still count once each.
        assert_eq!(
            tail_suggestions("true   \t", &slots, &rest),
            ["true   \tserver=x"]
        );
        assert!(tail_suggestions("nope", &slots, &rest).is_empty());
        assert_eq!(tail_suggestions("TR", &slots, &rest), ["true"]);
        assert!(tail_suggestions("", &[], &[]).is_empty());
        // Past the last slot the rest is offered again and again.
        assert_eq!(
            tail_suggestions("true a b c s", &slots, &rest),
            ["true a b c server=x"]
        );
    }

    #[test]
    fn group_names_are_lowered_and_checked() {
        assert_eq!(group_name_arg("Admin").as_deref(), Some("admin"));
        assert_eq!(group_name_arg("a_b-1").as_deref(), Some("a_b-1"));
        for bad in [
            "",
            "a b",
            "a.b",
            "a/b",
            "<click:x>",
            "\u{e4}",
            "con",
            "COM1",
            &"x".repeat(65),
        ] {
            assert_eq!(group_name_arg(bad), None, "{bad}");
        }
    }

    #[test]
    fn users_resolve_by_name_in_any_case_or_by_uuid() {
        let svc = service();
        svc.player_joined(0xab, "Notch", ContextSet::global())
            .expect("join");
        svc.player_left(0xab);
        for typed in ["notch", "NOTCH", " Notch "] {
            assert_eq!(
                resolve_known(&svc, typed),
                Some((0xab, "Notch".to_owned())),
                "{typed}"
            );
        }
        let plain = format_uuid(0xab);
        assert_eq!(resolve_known(&svc, &plain).map(|r| r.0), Some(0xab));
        let dashed = "00000000-0000-0000-0000-0000000000ab";
        assert_eq!(resolve_known(&svc, dashed).map(|r| r.0), Some(0xab));
        assert_eq!(
            resolve_known(&svc, &dashed.to_uppercase()).map(|r| r.0),
            Some(0xab)
        );
        // A UUID nobody has seen still resolves, and is shown as its text.
        let other = format_uuid(0xcd);
        assert_eq!(resolve_known(&svc, &other), Some((0xcd, other.clone())));
    }

    #[test]
    fn users_that_cannot_be_found_give_none() {
        let svc = service();
        svc.player_joined(0xab, "Notch", ContextSet::global())
            .expect("join");
        let too_long = format!("{}0", format_uuid(1));
        for bad in [
            "",
            "   ",
            "@Notch",
            "Nobody",
            &too_long,
            "0000000-00000-0000-0000-0000000000ab",
            "+0000000000000000000000000000ab1",
            "zzzzzzzz-0000-0000-0000-0000000000ab",
        ] {
            assert_eq!(resolve_known(&svc, bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_user_named_like_a_group_is_still_a_user() {
        let svc = service();
        svc.player_joined(0x1, "default", ContextSet::global())
            .expect("join");
        assert_eq!(resolve_known(&svc, "default").map(|r| r.0), Some(1));
        assert_eq!(group_name_arg("default").as_deref(), Some("default"));
    }

    #[test]
    fn names_that_differ_by_case_resolve_to_the_lowest_uuid() {
        let svc = service();
        svc.player_joined(0x9, "Steve", ContextSet::global())
            .expect("join");
        svc.player_joined(0x2, "steve", ContextSet::global())
            .expect("join");
        assert_eq!(resolve_known(&svc, "STEVE").map(|r| r.0), Some(2));
        assert_eq!(resolve_known(&svc, "steve").map(|r| r.0), Some(2));
    }
}
