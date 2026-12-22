//! The subtrees `permission`, `parent`, `meta`, `prefix` and `suffix`, shared by
//! `/perms user <name>` and `/perms group <name>`.

use soulshale_plugin::Concurrent;
use soulshale_plugin::Invocation;
use soulshale_plugin::prelude::*;

use super::args::{
    ArgError, Cx, DURATIONS, Kind, Target, context_candidates, context_parts, context_suffix,
    now_ms, owned, parse_context, parse_duration_tail, parse_set_args, parse_temp_args, perm_node,
    permission_candidates, starting_with, tail_suggestions, target, visible_node,
};
use crate::lang::Msg;
use crate::model::duration::format_duration;
use crate::model::{ContextSet, Node, NodeKind};
use crate::service::{SetOutcome, TempMode};
use crate::state::{Perms, u128_to_uuid};

pub(super) type Handler = fn(&Perms, &Invocation<'_>, Kind) -> Result<i32>;

pub(super) fn run(
    command: Command<Perms, Concurrent>,
    kind: Kind,
    f: Handler,
) -> Command<Perms, Concurrent> {
    command.executes(move |perms, _, inv| f(perms, inv, kind))
}

/// What can follow in the free-form tail of a command.
#[derive(Clone, Copy)]
pub(super) enum Tail {
    /// `[true|false] [context...]`
    Set,
    /// `[context...]`
    Context,
    /// `<true|false> <duration> [mode] [context...]`
    Temp,
    /// `<duration> [mode] [context...]`
    Duration,
    /// `<value> [context...]`
    Value,
    /// `<value> <duration> [mode] [context...]`
    ValueTemp,
}

pub(super) fn tail_slots(perms: &Perms, tail: Tail) -> (Vec<Vec<String>>, Vec<String>) {
    let contexts = context_candidates(perms);
    let with = |mut base: Vec<String>| {
        base.extend(contexts.clone());
        base
    };
    let booleans = owned(&["true", "false"]);
    let durations = owned(&DURATIONS);
    let modes = with(owned(&["accumulate", "replace", "deny"]));
    let slots = match tail {
        Tail::Set => vec![with(booleans)],
        Tail::Context => Vec::new(),
        Tail::Temp => vec![booleans, durations, modes],
        Tail::Duration => vec![durations, modes],
        Tail::Value => Vec::new(),
        Tail::ValueTemp => vec![Vec::new(), durations, modes],
    };
    (slots, contexts)
}

pub(super) fn tail_argument(tail: Tail, kind: Kind, f: Handler) -> Command<Perms, Concurrent> {
    run(
        Command::<Perms, Concurrent>::argument("args", ArgType::GreedyString).suggests(
            move |perms, _, req| {
                let (slots, rest) = tail_slots(perms, tail);
                Ok(tail_suggestions(req.remaining(), &slots, &rest))
            },
        ),
        kind,
        f,
    )
}

/// `<argument> [tail]`: the command also runs without the tail.
pub(super) fn optional_tail(
    arg: Command<Perms, Concurrent>,
    tail: Tail,
    kind: Kind,
    f: Handler,
) -> Command<Perms, Concurrent> {
    run(arg.then(tail_argument(tail, kind, f)), kind, f)
}

/// `<argument> <tail>`: the tail is required.
pub(super) fn required_tail(
    arg: Command<Perms, Concurrent>,
    tail: Tail,
    kind: Kind,
    f: Handler,
) -> Command<Perms, Concurrent> {
    arg.then(tail_argument(tail, kind, f))
}

/// `<node> [tail]` as one greedy argument. A node may hold `*`, which a word argument refuses;
/// [`Cx::arg`] splits the line into `node` and `args` again.
pub(super) fn node_line(tail: Tail, kind: Kind, f: Handler) -> Command<Perms, Concurrent> {
    run(
        Command::<Perms, Concurrent>::argument("line", ArgType::GreedyString).suggests(
            move |perms, _, req| {
                let remaining = req.remaining();
                let Some((node, rest)) = remaining.split_once(char::is_whitespace) else {
                    return Ok(permission_candidates(perms, remaining));
                };
                let (slots, contexts) = tail_slots(perms, tail);
                Ok(tail_suggestions(rest.trim_start(), &slots, &contexts)
                    .into_iter()
                    .map(|item| format!("{node} {item}"))
                    .collect())
            },
        ),
        kind,
        f,
    )
}

pub(super) fn key_argument() -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::argument("key", ArgType::Word)
}

fn group_argument(name: &str) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::argument(name, ArgType::Word)
        .suggests(|perms, _, req| Ok(starting_with(req.remaining(), perms.service.group_names())))
}

pub(super) fn leaf(name: &str, kind: Kind, node: &str, f: Handler) -> Command<Perms, Concurrent> {
    run(
        Command::<Perms, Concurrent>::literal(name)
            .requires(&perm_node(&format!("{}.{node}", kind.area()))),
        kind,
        f,
    )
}

/// A literal that only groups subcommands (`permission`, `parent`, `meta`, ...): it needs the
/// visibility node of its area, so a sender who may use none of its children never reaches it.
pub(super) fn container(name: &str, kind: Kind, path: &str) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::literal(name)
        .requires(&visible_node(&format!("{}.{path}", kind.area())))
}

pub(super) fn gated(name: &str, kind: Kind, node: &str) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::literal(name)
        .requires(&perm_node(&format!("{}.{node}", kind.area())))
}

/// What a change did, as a message. `thing` names the entry, `expiry` is set for temporary ones.
pub fn report_set(
    t: &Target<'_, '_>,
    thing: &str,
    context: &ContextSet,
    expiry: Option<i64>,
    outcome: SetOutcome,
) -> Result<i32> {
    let ctx = context_suffix(context);
    let left = |expiry: i64| format_duration(expiry.saturating_sub(now_ms()));
    match (outcome, expiry) {
        (SetOutcome::Added | SetOutcome::Replaced, Some(at)) => {
            t.cx.done(Msg::EntrySetTemp, &[thing, &t.label, &ctx, &left(at)])
        }
        (SetOutcome::Added | SetOutcome::Replaced, None) => {
            t.cx.done(Msg::EntrySet, &[thing, &t.label, &ctx])
        }
        (SetOutcome::Extended(at), _) => {
            t.cx.done(Msg::EntryExtended, &[thing, &t.label, &ctx, &left(at)])
        }
        (SetOutcome::Unchanged, _) => t.cx.done(Msg::EntryUnchanged, &[thing, &t.label, &ctx]),
        (SetOutcome::Denied, _) => t.cx.fail(Msg::EntryDenied, &[thing, &t.label, &ctx]),
    }
}

/// Says whether an entry was removed.
pub(super) fn report_removed(
    t: &Target<'_, '_>,
    thing: &str,
    context: &ContextSet,
    removed: bool,
) -> Result<i32> {
    let ctx = context_suffix(context);
    if removed {
        t.cx.done(Msg::EntryRemoved, &[thing, &t.label, &ctx])
    } else {
        t.cx.fail(Msg::EntryMissing, &[thing, &t.label, &ctx])
    }
}

/// ` (expires in 1d, server=lobby)` for a node, empty when it has neither.
pub(super) fn extras(cx: &Cx<'_, '_>, node: &Node, now: i64) -> String {
    let mut parts = Vec::new();
    if let Some(at) = node.expiry_ms {
        parts.push(cx.word(Msg::ExpiresIn, &[&format_duration(at.saturating_sub(now))]));
    }
    parts.extend(context_parts(&node.context));
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(", "))
    }
}

/// Starts a handler: the target, or `None` after an error message.
pub(super) fn start<'a, 'b>(
    perms: &'a Perms,
    inv: &'a Invocation<'b>,
    kind: Kind,
) -> Result<Option<Target<'a, 'b>>> {
    target(perms, inv, kind)
}

/// Reads the context-only tail of a command.
pub(super) fn context_tail(cx: &Cx<'_, '_>) -> Result<ContextSet, ArgError> {
    parse_context(cx.arg("args").split_whitespace())
}

// ---------------------------------------------------------------------------------------
// permission

/// `permission set|unset|settemp|unsettemp|check|info`.
pub fn permission_tree(kind: Kind) -> Command<Perms, Concurrent> {
    container("permission", kind, "permission")
        .then(gated("set", kind, "permission.set").then(node_line(Tail::Set, kind, permission_set)))
        .then(gated("unset", kind, "permission.unset").then(node_line(
            Tail::Context,
            kind,
            permission_unset,
        )))
        .then(gated("settemp", kind, "permission.settemp").then(node_line(
            Tail::Temp,
            kind,
            permission_settemp,
        )))
        .then(
            gated("unsettemp", kind, "permission.unsettemp").then(node_line(
                Tail::Context,
                kind,
                permission_unsettemp,
            )),
        )
        .then(gated("check", kind, "permission.check").then(node_line(
            Tail::Context,
            kind,
            permission_check,
        )))
        .then(leaf("info", kind, "permission.info", permission_info))
}

/// The node of `permission set` and `settemp`, lower-cased, if it is a plain permission. A key
/// such as `group.admin`, `prefix.1.x`, `suffix.1.x`, `meta.a.b`, `weight.5` or `displayname.x`
/// has its own meaning, so setting it here would silently add a parent, a prefix or a weight
/// with the wrong semantics (and no checks); the error holds the command to use instead.
pub fn plain_permission_key(raw: &str) -> Result<String, &'static str> {
    let key = raw.trim().to_ascii_lowercase();
    match Node::permission(&key, true).kind() {
        NodeKind::Permission(_) => Ok(key),
        NodeKind::Parent(_) => Err("/perms <user|group> <name> parent add <group>"),
        NodeKind::Prefix { .. } => Err("/perms <user|group> <name> prefix add <weight> <text>"),
        NodeKind::Suffix { .. } => Err("/perms <user|group> <name> suffix add <weight> <text>"),
        NodeKind::Meta { .. } => Err("/perms <user|group> <name> meta set <key> <value>"),
        NodeKind::Weight(_) => Err("/perms group <name> setweight <weight>"),
        NodeKind::DisplayName(_) => Err("/perms group <name> setdisplayname <name>"),
    }
}

/// [`plain_permission_key`] of the `node` argument, or the reply that explains the refusal.
fn checked_key(t: &Target<'_, '_>) -> std::result::Result<String, Result<i32>> {
    let raw = t.cx.arg("node");
    plain_permission_key(&raw).map_err(|hint| {
        t.cx.fail(Msg::NodeNotPlain, &[&raw.to_ascii_lowercase(), hint])
    })
}

fn permission_set(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let args = match parse_set_args(&t.cx.arg("args")) {
        Ok(args) => args,
        Err(e) => return t.cx.arg_error(&e),
    };
    let key = match checked_key(&t) {
        Ok(key) => key,
        Err(reply) => return reply,
    };
    let node = Node::permission(&key, args.value).in_context(args.context.clone());
    match t.cx.svc().set_node(&t.holder, node, TempMode::Replace) {
        Ok(outcome) => report_set(
            &t,
            &format!("{key}={}", args.value),
            &args.context,
            None,
            outcome,
        ),
        Err(e) => t.cx.error(&e),
    }
}

fn permission_settemp(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let args = match parse_temp_args(&t.cx.arg("args")) {
        Ok(args) => args,
        Err(e) => return t.cx.arg_error(&e),
    };
    let key = match checked_key(&t) {
        Ok(key) => key,
        Err(reply) => return reply,
    };
    let expiry = now_ms().saturating_add(args.duration_ms);
    let node = Node::permission(&key, args.value)
        .in_context(args.context.clone())
        .expiring_at(expiry);
    match t.cx.svc().set_node(&t.holder, node, args.mode) {
        Ok(outcome) => report_set(
            &t,
            &format!("{key}={}", args.value),
            &args.context,
            Some(expiry),
            outcome,
        ),
        Err(e) => t.cx.error(&e),
    }
}

fn unset(perms: &Perms, inv: &Invocation<'_>, kind: Kind, temporary_only: bool) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let context = match context_tail(&t.cx) {
        Ok(context) => context,
        Err(e) => return t.cx.arg_error(&e),
    };
    let key = t.cx.arg("node").to_ascii_lowercase();
    match t
        .cx
        .svc()
        .unset_node(&t.holder, &key, &context, temporary_only)
    {
        Ok(removed) => report_removed(&t, &key, &context, removed),
        Err(e) => t.cx.error(&e),
    }
}

fn permission_unset(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    unset(perms, inv, kind, false)
}

fn permission_unsettemp(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    unset(perms, inv, kind, true)
}

fn permission_check(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let context = match context_tail(&t.cx) {
        Ok(context) => context,
        Err(e) => return t.cx.arg_error(&e),
    };
    check_report(&t, &t.cx.arg("node"), &context)
}

/// Explains a permission check of a holder. For an online user it adds what the server itself
/// decides (provider plus operator level), which is what counts when a command runs.
pub fn check_report(t: &Target<'_, '_>, node: &str, context: &ContextSet) -> Result<i32> {
    match t.cx.svc().explain(&t.holder, node, context) {
        Err(e) => t.cx.error(&e),
        Ok(found) => {
            let shown = found.node.as_str();
            let matched = found.matched_key.as_deref().unwrap_or(shown);
            let source = found.source.as_deref().unwrap_or("-");
            let status = match found.result {
                Some(true) => {
                    t.cx.done(Msg::CheckAllowed, &[shown, &t.label, matched, source])
                }
                Some(false) => {
                    t.cx.done(Msg::CheckDenied, &[shown, &t.label, matched, source])
                }
                None => t.cx.done(Msg::CheckUnset, &[shown, &t.label]),
            }?;
            server_decision(t, shown)?;
            Ok(status)
        }
    }
}

/// Says what the server decides for an online user: the answer of `Player::has_permission`.
/// Nothing is said for groups and offline users.
fn server_decision(t: &Target<'_, '_>, node: &str) -> Result<()> {
    let Some(uuid) = t.uuid else {
        return Ok(());
    };
    if t.cx.svc().view(uuid).is_none() {
        return Ok(());
    }
    match Player::new(u128_to_uuid(uuid)).has_permission(node) {
        Ok(true) => t.cx.say(Msg::CheckServerAllowed, &[&t.label, node]),
        Ok(false) => t.cx.say(Msg::CheckServerDenied, &[&t.label, node]),
        Err(_) => Ok(()),
    }
}

fn permission_info(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let nodes = match t.cx.svc().own_nodes(&t.holder) {
        Ok(nodes) => nodes,
        Err(e) => return t.cx.error(&e),
    };
    let now = now_ms();
    let mut nodes: Vec<Node> = nodes
        .into_iter()
        .filter(|n| matches!(n.kind(), NodeKind::Permission(_)) && !n.is_expired(now))
        .collect();
    nodes.sort_by(|a, b| a.key.cmp(&b.key));
    let lines: Vec<String> = nodes
        .iter()
        .map(|n| {
            let msg = if n.value {
                Msg::EntryAllow
            } else {
                Msg::EntryDeny
            };
            t.cx.line(msg, &[&n.key, &extras(&t.cx, n, now)])
        })
        .collect();
    list_or_empty(&t, Msg::PermInfoHeader, &lines)
}

pub(super) fn list_or_empty(t: &Target<'_, '_>, header: Msg, lines: &[String]) -> Result<i32> {
    if lines.is_empty() {
        return t.cx.fail(Msg::NoEntries, &[&t.label]);
    }
    let count = lines.len().to_string();
    t.cx.list(&t.cx.line(header, &[&t.label, &count]), lines)?;
    Ok(1)
}

// ---------------------------------------------------------------------------------------
// parent

/// `parent add|set|remove|addtemp|removetemp|info`, under the literal `name` (`parent`, or
/// `group` as the alias for users).
pub fn parent_tree(kind: Kind, name: &str) -> Command<Perms, Concurrent> {
    let parent = || group_argument("parent");
    container(name, kind, "parent")
        .then(gated("add", kind, "parent.add").then(optional_tail(
            parent(),
            Tail::Context,
            kind,
            parent_add,
        )))
        .then(gated("set", kind, "parent.set").then(optional_tail(
            parent(),
            Tail::Context,
            kind,
            parent_set,
        )))
        .then(gated("remove", kind, "parent.remove").then(optional_tail(
            parent(),
            Tail::Context,
            kind,
            parent_remove,
        )))
        .then(gated("addtemp", kind, "parent.addtemp").then(required_tail(
            parent(),
            Tail::Duration,
            kind,
            parent_addtemp,
        )))
        .then(
            gated("removetemp", kind, "parent.removetemp").then(optional_tail(
                parent(),
                Tail::Context,
                kind,
                parent_removetemp,
            )),
        )
        .then(leaf("info", kind, "parent.info", parent_info))
}

fn parent_add(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let context = match context_tail(&t.cx) {
        Ok(context) => context,
        Err(e) => return t.cx.arg_error(&e),
    };
    let group = t.cx.arg("parent").to_ascii_lowercase();
    let result =
        t.cx.svc()
            .add_parent(&t.holder, &group, context.clone(), None, TempMode::Replace);
    match result {
        Ok(outcome) => report_set(&t, &format!("parent {group}"), &context, None, outcome),
        Err(e) => t.cx.error(&e),
    }
}

fn parent_addtemp(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let (duration, mode, context) = match parse_duration_tail(&t.cx.arg("args")) {
        Ok(parsed) => parsed,
        Err(e) => return t.cx.arg_error(&e),
    };
    let group = t.cx.arg("parent").to_ascii_lowercase();
    let expiry = now_ms().saturating_add(duration);
    let result =
        t.cx.svc()
            .add_parent(&t.holder, &group, context.clone(), Some(expiry), mode);
    match result {
        Ok(outcome) => report_set(
            &t,
            &format!("parent {group}"),
            &context,
            Some(expiry),
            outcome,
        ),
        Err(e) => t.cx.error(&e),
    }
}

fn parent_set(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let context = match context_tail(&t.cx) {
        Ok(context) => context,
        Err(e) => return t.cx.arg_error(&e),
    };
    let group = t.cx.arg("parent").to_ascii_lowercase();
    match t.cx.svc().set_parent(&t.holder, &group, &context) {
        Ok(()) => t.cx.done(
            Msg::EntrySet,
            &[
                &format!("parent {group}"),
                &t.label,
                &context_suffix(&context),
            ],
        ),
        Err(e) => t.cx.error(&e),
    }
}

fn remove_parent(
    perms: &Perms,
    inv: &Invocation<'_>,
    kind: Kind,
    temporary_only: bool,
) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let context = match context_tail(&t.cx) {
        Ok(context) => context,
        Err(e) => return t.cx.arg_error(&e),
    };
    let group = t.cx.arg("parent").to_ascii_lowercase();
    match t
        .cx
        .svc()
        .remove_parent(&t.holder, &group, &context, temporary_only)
    {
        Ok(removed) => report_removed(&t, &format!("parent {group}"), &context, removed),
        Err(e) => t.cx.error(&e),
    }
}

fn parent_remove(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    remove_parent(perms, inv, kind, false)
}

fn parent_removetemp(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    remove_parent(perms, inv, kind, true)
}

fn parent_info(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let nodes = match t.cx.svc().own_nodes(&t.holder) {
        Ok(nodes) => nodes,
        Err(e) => return t.cx.error(&e),
    };
    let now = now_ms();
    let lines: Vec<String> = nodes
        .iter()
        .filter(|n| n.value && !n.is_expired(now))
        .filter_map(|n| match n.kind() {
            NodeKind::Parent(group) => {
                Some(t.cx.line(Msg::EntryPlain, &[group, &extras(&t.cx, n, now)]))
            }
            _ => None,
        })
        .collect();
    list_or_empty(&t, Msg::ParentInfoHeader, &lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_permissions_pass_in_lower_case() {
        for (typed, key) in [
            ("a.b", "a.b"),
            ("Minecraft.Command.GAMEMODE", "minecraft.command.gamemode"),
            ("  spaced.node  ", "spaced.node"),
            ("*", "*"),
            ("a.*", "a.*"),
            ("a..b", "a..b"),
            ("true", "true"),
            ("group", "group"),
            ("group.", "group."),
            ("meta.only", "meta.only"),
            ("prefix.x.y", "prefix.x.y"),
            ("weight.x", "weight.x"),
            ("weightless.5", "weightless.5"),
            ("soulshale:x", "soulshale:x"),
        ] {
            assert_eq!(plain_permission_key(typed).as_deref(), Ok(key), "{typed}");
        }
        let long = "a".repeat(300);
        assert_eq!(plain_permission_key(&long).as_deref(), Ok(long.as_str()));
    }

    #[test]
    fn keys_with_their_own_meaning_are_refused_with_a_pointer() {
        for (typed, hint) in [
            ("group.admin", "parent add"),
            ("GROUP.Admin", "parent add"),
            ("prefix.1.x", "prefix add"),
            ("prefix.-5.&cHi", "prefix add"),
            ("suffix.1.x", "suffix add"),
            ("meta.a.b", "meta set"),
            ("weight.5", "setweight"),
            ("weight.-5", "setweight"),
            ("displayname.x", "setdisplayname"),
            ("displayname.", "setdisplayname"),
        ] {
            let err = plain_permission_key(typed).expect_err(typed);
            assert!(err.contains(hint), "{typed}: {err}");
        }
    }
}
