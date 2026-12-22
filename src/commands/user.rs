//! `/perms user <name|uuid> ...`.

use soulshale_plugin::Concurrent;
use soulshale_plugin::Invocation;
use soulshale_plugin::prelude::*;

use super::args::{Kind, online_names, perm_node, starting_with, target, visible_node};
use super::holder::{container, parent_tree, permission_tree};
use super::meta::{chat_tree, meta_tree};
use crate::lang::Msg;
use crate::model::NodeKind;
use crate::service::{Moved, format_uuid};
use crate::state::Perms;

type Handler = fn(&Perms, &Invocation<'_>) -> Result<i32>;

fn leaf(name: &str, node: &str, f: Handler) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::literal(name)
        .requires(&perm_node(&format!("user.{node}")))
        .executes(move |perms, _, inv| f(perms, inv))
}

fn track_argument(f: Handler) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::argument("track", ArgType::Word)
        .suggests(|perms, _, req| Ok(starting_with(req.remaining(), perms.service.track_names())))
        .executes(move |perms, _, inv| f(perms, inv))
}

/// The `user` subtree.
pub fn tree() -> Command<Perms, Concurrent> {
    let user = Command::<Perms, Concurrent>::argument("user", ArgType::Word)
        .suggests(|_, _, req| Ok(starting_with(req.remaining(), online_names())))
        .then(leaf("info", "info", info))
        .then(permission_tree(Kind::User))
        .then(parent_tree(Kind::User, "parent"))
        .then(parent_tree(Kind::User, "group"))
        .then(meta_tree(Kind::User))
        .then(chat_tree(Kind::User, false))
        .then(chat_tree(Kind::User, true))
        .then(
            Command::<Perms, Concurrent>::literal("promote")
                .requires(&perm_node("user.promote"))
                .then(track_argument(promote)),
        )
        .then(
            Command::<Perms, Concurrent>::literal("demote")
                .requires(&perm_node("user.demote"))
                .then(track_argument(demote)),
        )
        .then(leaf("clear", "clear", clear))
        .then(leaf("showtracks", "showtracks", showtracks))
        .then(
            container("primarygroup", Kind::User, "primarygroup").then(
                Command::<Perms, Concurrent>::literal("set")
                    .requires(&perm_node("user.primarygroup.set"))
                    .then(
                        Command::<Perms, Concurrent>::argument("group_name", ArgType::Word)
                            .suggests(|perms, _, req| {
                                Ok(starting_with(req.remaining(), perms.service.group_names()))
                            })
                            .executes(|perms, _, inv| primary_group(perms, inv)),
                    ),
            ),
        );
    Command::<Perms, Concurrent>::literal("user")
        .requires(&visible_node("user"))
        .then(user)
}

fn info(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::User)? else {
        return Ok(0);
    };
    let cx = &t.cx;
    let uuid = t.uuid.unwrap_or_default();
    let stored = match cx.svc().user(uuid) {
        Ok(Some(user)) => user,
        Ok(None) => {
            return cx.fail(Msg::Error, &[&format!("user {} does not exist", t.name)]);
        }
        Err(e) => return cx.error(&e),
    };
    let view = cx.svc().view(uuid);
    let groups = match &view {
        Some(view) => view.groups.clone(),
        None => {
            let mut groups = vec![stored.primary_group.clone()];
            for node in &stored.nodes {
                if let NodeKind::Parent(g) = node.kind()
                    && node.value
                    && !groups.iter().any(|x| x == g)
                {
                    groups.push(g.to_owned());
                }
            }
            groups
        }
    };
    let online = cx.word(
        if view.is_some() {
            Msg::YesWord
        } else {
            Msg::NoWord
        },
        &[],
    );
    cx.say_markup(&cx.line(Msg::InfoName, &[&t.name, &format_uuid(uuid)]))?;
    cx.say_markup(&cx.line(Msg::InfoPrimary, &[&stored.primary_group]))?;
    cx.say_markup(&cx.line(Msg::InfoGroups, &[&groups.join(", ")]))?;
    if let Some(view) = &view {
        let none = cx.word(Msg::NoneWord, &[]);
        let prefix = view.prefix.as_deref().unwrap_or(&none);
        let suffix = view.suffix.as_deref().unwrap_or(&none);
        cx.say_markup(&cx.line(Msg::InfoPrefixSuffix, &[prefix, suffix]))?;
    }
    cx.say_markup(&cx.line(Msg::InfoOnline, &[&online]))?;
    cx.say_markup(&cx.line(Msg::InfoOwnEntries, &[&stored.nodes.len().to_string()]))?;
    Ok(1)
}

fn step(perms: &Perms, inv: &Invocation<'_>, up: bool) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::User)? else {
        return Ok(0);
    };
    let uuid = t.uuid.unwrap_or_default();
    let track = t.cx.arg("track").to_ascii_lowercase();
    let moved = if up {
        t.cx.svc().promote(uuid, &track)
    } else {
        t.cx.svc().demote(uuid, &track)
    };
    match moved {
        Ok(Moved::To { from, to }) => {
            let from = from.unwrap_or_else(|| t.cx.word(Msg::NoneWord, &[]));
            t.cx.done(Msg::Promoted, &[&t.name, &from, &to, &track])
        }
        Ok(Moved::AtEnd) => t.cx.fail(Msg::AtEnd, &[&t.name, &track]),
        Err(e) => t.cx.error(&e),
    }
}

fn promote(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    step(perms, inv, true)
}

fn demote(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    step(perms, inv, false)
}

fn clear(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::User)? else {
        return Ok(0);
    };
    match t.cx.svc().clear_user(t.uuid.unwrap_or_default()) {
        Ok(()) => t.cx.done(Msg::ClearedAll, &[&t.label]),
        Err(e) => t.cx.error(&e),
    }
}

fn primary_group(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::User)? else {
        return Ok(0);
    };
    let group = t.cx.arg("group_name").to_ascii_lowercase();
    match t
        .cx
        .svc()
        .set_primary_group(t.uuid.unwrap_or_default(), &group)
    {
        Ok(()) => t.cx.done(Msg::PrimarySet, &[&t.name, &group]),
        Err(e) => t.cx.error(&e),
    }
}

fn showtracks(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::User)? else {
        return Ok(0);
    };
    let svc = t.cx.svc();
    let user = match svc.user(t.uuid.unwrap_or_default()) {
        Ok(Some(user)) => user,
        Ok(None) => {
            return t
                .cx
                .fail(Msg::Error, &[&format!("user {} does not exist", t.name)]);
        }
        Err(e) => return t.cx.error(&e),
    };
    let mut member: Vec<&str> = vec![user.primary_group.as_str()];
    member.extend(
        user.nodes
            .iter()
            .filter(|n| n.value)
            .filter_map(|n| match n.kind() {
                NodeKind::Parent(g) => Some(g),
                _ => None,
            }),
    );
    let names = svc.track_names();
    if names.is_empty() {
        return t.cx.fail(Msg::NoTracks, &[]);
    }
    for name in names {
        let Some(track) = svc.track(&name) else {
            continue;
        };
        let chain = track
            .groups
            .iter()
            .map(|g| {
                if member.contains(&g.as_str()) {
                    format!("[{g}]")
                } else {
                    g.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" > ");
        t.cx.say_markup(&t.cx.line(Msg::TrackEntry, &[&name, &chain]))?;
    }
    Ok(1)
}
