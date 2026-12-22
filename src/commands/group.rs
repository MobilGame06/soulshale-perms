//! `/perms group <name> ...`, `/perms creategroup`, `/perms deletegroup`, `/perms listgroups`.

use soulshale_plugin::Concurrent;
use soulshale_plugin::Invocation;
use soulshale_plugin::prelude::*;

use super::args::{Cx, Kind, perm_node, starting_with, target, visible_node};
use super::holder::{parent_tree, permission_tree};
use super::meta::{chat_tree, meta_tree};
use crate::lang::Msg;
use crate::model::NodeKind;
use crate::service::format_uuid;
use crate::state::Perms;

type Handler = fn(&Perms, &Invocation<'_>) -> Result<i32>;

fn group_argument(name: &str) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::argument(name, ArgType::Word)
        .suggests(|perms, _, req| Ok(starting_with(req.remaining(), perms.service.group_names())))
}

fn leaf(name: &str, node: &str, f: Handler) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::literal(name)
        .requires(&perm_node(&format!("group.{node}")))
        .executes(move |perms, _, inv| f(perms, inv))
}

fn word_leaf(name: &str, node: &str, arg: &str, f: Handler) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::literal(name)
        .requires(&perm_node(&format!("group.{node}")))
        .then(
            Command::<Perms, Concurrent>::argument(arg, ArgType::Word)
                .executes(move |perms, _, inv| f(perms, inv)),
        )
}

/// The `group` subtree.
pub fn tree() -> Command<Perms, Concurrent> {
    let group = group_argument("group")
        .then(leaf("info", "info", info))
        .then(permission_tree(Kind::Group))
        .then(parent_tree(Kind::Group, "parent"))
        .then(meta_tree(Kind::Group))
        .then(chat_tree(Kind::Group, false))
        .then(chat_tree(Kind::Group, true))
        .then(
            Command::<Perms, Concurrent>::literal("setweight")
                .requires(&perm_node("group.setweight"))
                .then(
                    Command::<Perms, Concurrent>::argument(
                        "weight",
                        ArgType::Integer {
                            min: None,
                            max: None,
                        },
                    )
                    .executes(|perms, _, inv| set_weight(perms, inv)),
                ),
        )
        .then(
            Command::<Perms, Concurrent>::literal("setdisplayname")
                .requires(&perm_node("group.setdisplayname"))
                .then(
                    Command::<Perms, Concurrent>::argument("name", ArgType::GreedyString)
                        .executes(|perms, _, inv| set_display_name(perms, inv)),
                ),
        )
        .then(leaf("clear", "clear", clear))
        .then(word_leaf("rename", "rename", "new", rename))
        .then(word_leaf("clone", "clone", "new", clone))
        .then(leaf("listmembers", "listmembers", list_members));
    Command::<Perms, Concurrent>::literal("group")
        .requires(&visible_node("group"))
        .then(group)
}

/// `creategroup`, `deletegroup` and `listgroups`.
pub fn top_level() -> Vec<Command<Perms, Concurrent>> {
    vec![
        Command::<Perms, Concurrent>::literal("creategroup")
            .requires(&perm_node("group.create"))
            .then(
                Command::<Perms, Concurrent>::argument("name", ArgType::Word)
                    .executes(|perms, _, inv| create(perms, inv)),
            ),
        Command::<Perms, Concurrent>::literal("deletegroup")
            .requires(&perm_node("group.delete"))
            .then(group_argument("name").executes(|perms, _, inv| delete(perms, inv))),
        Command::<Perms, Concurrent>::literal("listgroups")
            .requires(&perm_node("group.list"))
            .executes(|perms, _, inv| list(perms, inv)),
    ]
}

fn create(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let name = cx.arg("name").to_ascii_lowercase();
    match cx.svc().create_group(&name) {
        Ok(()) => cx.done(Msg::GroupCreated, &[&name]),
        Err(e) => cx.error(&e),
    }
}

fn delete(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let name = cx.arg("name").to_ascii_lowercase();
    match cx.svc().delete_group(&name) {
        Ok(()) => cx.done(Msg::GroupDeleted, &[&name]),
        Err(e) => cx.error(&e),
    }
}

fn list(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let mut groups: Vec<_> = cx
        .svc()
        .group_names()
        .iter()
        .filter_map(|name| cx.svc().group(name))
        .collect();
    groups.sort_by(|a, b| {
        b.weight()
            .cmp(&a.weight())
            .then_with(|| a.name.cmp(&b.name))
    });
    let lines: Vec<String> = groups
        .iter()
        .map(|g| cx.line(Msg::GroupEntry, &[&g.name, &g.weight().to_string()]))
        .collect();
    cx.list(
        &cx.line(Msg::GroupListHeader, &[&lines.len().to_string()]),
        &lines,
    )?;
    Ok(1)
}

fn info(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::Group)? else {
        return Ok(0);
    };
    let cx = &t.cx;
    let Some(group) = cx.svc().group(&t.name) else {
        return cx.fail(Msg::Error, &[&format!("group {} does not exist", t.name)]);
    };
    let parents: Vec<&str> = group
        .nodes
        .iter()
        .filter(|n| n.value)
        .filter_map(|n| match n.kind() {
            NodeKind::Parent(g) => Some(g),
            _ => None,
        })
        .collect();
    let none = cx.word(Msg::NoneWord, &[]);
    let parents = if parents.is_empty() {
        none
    } else {
        parents.join(", ")
    };
    let members = cx.svc().members_of(&group.name).map_or(0, |m| m.len());
    cx.say_markup(&cx.line(Msg::InfoName, &[&group.name, "group"]))?;
    cx.say_markup(&cx.line(Msg::InfoDisplay, &[group.display_name()]))?;
    cx.say_markup(&cx.line(Msg::InfoWeight, &[&group.weight().to_string()]))?;
    cx.say_markup(&cx.line(Msg::InfoParents, &[&parents]))?;
    cx.say_markup(&cx.line(Msg::InfoOwnEntries, &[&group.nodes.len().to_string()]))?;
    cx.say_markup(&cx.line(Msg::InfoMembers, &[&members.to_string()]))?;
    Ok(1)
}

fn set_weight(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::Group)? else {
        return Ok(0);
    };
    let weight = i32::try_from(inv.int("weight").unwrap_or(0)).unwrap_or(0);
    match t.cx.svc().set_weight(&t.name, weight) {
        Ok(()) => t.cx.done(Msg::WeightSet, &[&t.name, &weight.to_string()]),
        Err(e) => t.cx.error(&e),
    }
}

fn set_display_name(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::Group)? else {
        return Ok(0);
    };
    let name = t.cx.arg("name");
    let name = name.trim();
    let clear = name.eq_ignore_ascii_case("none") || name.eq_ignore_ascii_case("clear");
    let result =
        t.cx.svc()
            .set_display_name(&t.name, (!clear).then_some(name));
    match (result, clear) {
        (Ok(()), true) => t.cx.done(Msg::DisplayNameCleared, &[&t.name]),
        (Ok(()), false) => t.cx.done(Msg::DisplayNameSet, &[&t.name, name]),
        (Err(e), _) => t.cx.error(&e),
    }
}

fn clear(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::Group)? else {
        return Ok(0);
    };
    match t.cx.svc().clear_nodes(&t.holder, None, false) {
        Ok(count) => t.cx.done(Msg::Cleared, &[&t.label, &count.to_string()]),
        Err(e) => t.cx.error(&e),
    }
}

fn rename(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::Group)? else {
        return Ok(0);
    };
    let new = t.cx.arg("new").to_ascii_lowercase();
    match t.cx.svc().rename_group(&t.name, &new) {
        Ok(()) => t.cx.done(Msg::GroupRenamed, &[&t.name, &new]),
        Err(e) => t.cx.error(&e),
    }
}

fn clone(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::Group)? else {
        return Ok(0);
    };
    let new = t.cx.arg("new").to_ascii_lowercase();
    match t.cx.svc().clone_group(&t.name, &new) {
        Ok(()) => t.cx.done(Msg::GroupCloned, &[&t.name, &new]),
        Err(e) => t.cx.error(&e),
    }
}

fn list_members(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::Group)? else {
        return Ok(0);
    };
    match t.cx.svc().members_of(&t.name) {
        Err(e) => t.cx.error(&e),
        Ok(members) => {
            let lines: Vec<String> = members
                .iter()
                .map(|m| {
                    t.cx.line(Msg::MemberEntry, &[&m.name, &format_uuid(m.uuid)])
                })
                .collect();
            let header =
                t.cx.line(Msg::MemberHeader, &[&t.name, &lines.len().to_string()]);
            t.cx.list(&header, &lines)?;
            Ok(1)
        }
    }
}
