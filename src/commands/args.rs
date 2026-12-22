//! Shared helpers of the commands: the registry of permission nodes, argument parsing, finding
//! users, the reply context and tab completion.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use soulshale_plugin::prelude::*;
use soulshale_plugin::{Invocation, OfflinePlayer, Sender};

use crate::error::PermsError;
use crate::lang::{Lang, Msg, lang_of, text};
use crate::model::NodeKind;
use crate::service::{HolderRef, PermsService, format_uuid, parse_uuid};
use crate::state::{Perms, uuid_to_u128};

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

/// Every node asked for through [`perm_node`], in the order they were first used.
pub fn registered_nodes() -> Vec<String> {
    NODES.lock().unwrap_or_else(|e| e.into_inner()).clone()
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

/// The most list lines one command prints.
pub const MAX_LINES: usize = 40;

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

    pub fn svc(&self) -> &'a PermsService {
        &self.perms.service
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
        self.say_markup(header)?;
        for line in lines.iter().take(MAX_LINES) {
            self.say_markup(line)?;
        }
        if lines.len() > MAX_LINES {
            let more = (lines.len() - MAX_LINES).to_string();
            self.say_markup(&self.line(Msg::More, &[&more]))?;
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
            let name = input.to_ascii_lowercase();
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
    if let Ok(Some(found)) = perms.service.find_user_by_name(input) {
        return Some((found.uuid, found.name));
    }
    let uuid = parse_uuid(input).ok()?;
    let name = match perms.service.user(uuid) {
        Ok(Some(user)) => user.name,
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

/// Keeps the items that start with `typed` (ignoring case).
pub fn starting_with(typed: &str, items: Vec<String>) -> Vec<String> {
    let typed = typed.to_ascii_lowercase();
    items
        .into_iter()
        .filter(|i| i.to_ascii_lowercase().starts_with(&typed))
        .collect()
}

/// Known permission nodes: the plugin's own and the ones groups hold.
pub fn permission_candidates(perms: &Perms, typed: &str) -> Vec<String> {
    let mut nodes = registered_nodes();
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
    let mut found = starting_with(typed, nodes);
    found.truncate(200);
    found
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
}
