//! `/perms track <name> ...`, `/perms createtrack`, `/perms deletetrack`, `/perms listtracks`.

use soulshale_plugin::Concurrent;
use soulshale_plugin::Invocation;
use soulshale_plugin::prelude::*;

use super::args::{Cx, perm_node, starting_with, visible_node};
use crate::lang::Msg;
use crate::state::Perms;

type Handler = fn(&Perms, &Invocation<'_>) -> Result<i32>;

fn track_argument(name: &str) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::argument(name, ArgType::Word)
        .suggests(|perms, _, req| Ok(starting_with(req.remaining(), perms.service.track_names())))
}

fn group_argument() -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::argument("group_name", ArgType::Word)
        .suggests(|perms, _, req| Ok(starting_with(req.remaining(), perms.service.group_names())))
}

fn gated(name: &str, node: &str) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::literal(name).requires(&perm_node(&format!("track.{node}")))
}

fn run(command: Command<Perms, Concurrent>, f: Handler) -> Command<Perms, Concurrent> {
    command.executes(move |perms, _, inv| f(perms, inv))
}

/// The `track` subtree.
pub fn tree() -> Command<Perms, Concurrent> {
    let position = Command::<Perms, Concurrent>::argument(
        "position",
        ArgType::Integer {
            min: Some(1),
            max: None,
        },
    );
    Command::<Perms, Concurrent>::literal("track")
        .requires(&visible_node("track"))
        .then(
            track_argument("track")
                .then(run(gated("info", "info"), info))
                .then(gated("append", "append").then(run(group_argument(), append)))
                .then(gated("insert", "insert").then(group_argument().then(run(position, insert))))
                .then(gated("remove", "remove").then(run(group_argument(), remove))),
        )
}

/// `createtrack`, `deletetrack` and `listtracks`.
pub fn top_level() -> Vec<Command<Perms, Concurrent>> {
    vec![
        Command::<Perms, Concurrent>::literal("createtrack")
            .requires(&perm_node("track.create"))
            .then(run(
                Command::<Perms, Concurrent>::argument("name", ArgType::Word),
                create,
            )),
        Command::<Perms, Concurrent>::literal("deletetrack")
            .requires(&perm_node("track.delete"))
            .then(run(track_argument("name"), delete)),
        run(
            Command::<Perms, Concurrent>::literal("listtracks").requires(&perm_node("track.list")),
            list,
        ),
    ]
}

fn create(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let name = cx.arg("name").to_ascii_lowercase();
    match cx.svc().create_track(&name) {
        Ok(()) => cx.done(Msg::TrackCreated, &[&name]),
        Err(e) => cx.error(&e),
    }
}

fn delete(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let name = cx.arg("name").to_ascii_lowercase();
    match cx.svc().delete_track(&name) {
        Ok(()) => cx.done(Msg::TrackDeleted, &[&name]),
        Err(e) => cx.error(&e),
    }
}

fn chain(cx: &Cx<'_, '_>, groups: &[String]) -> String {
    if groups.is_empty() {
        cx.word(Msg::TrackEmpty, &[])
    } else {
        groups.join(" > ")
    }
}

fn list(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let names = cx.svc().track_names();
    if names.is_empty() {
        return cx.fail(Msg::NoTracks, &[]);
    }
    let lines: Vec<String> = names
        .iter()
        .filter_map(|n| cx.svc().track(n))
        .map(|t| cx.line(Msg::TrackEntry, &[&t.name, &chain(&cx, &t.groups)]))
        .collect();
    cx.list(
        &cx.line(Msg::TrackListHeader, &[&lines.len().to_string()]),
        &lines,
    )?;
    Ok(1)
}

fn info(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let name = cx.arg("track").to_ascii_lowercase();
    match cx.svc().track(&name) {
        Some(track) => cx.done(Msg::TrackInfo, &[&name, &chain(&cx, &track.groups)]),
        None => cx.fail(Msg::Error, &[&format!("track {name} does not exist")]),
    }
}

fn add(perms: &Perms, inv: &Invocation<'_>, index: Option<usize>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let track = cx.arg("track").to_ascii_lowercase();
    let group = cx.arg("group_name").to_ascii_lowercase();
    match cx.svc().track_add(&track, &group, index) {
        Ok(()) => cx.done(Msg::TrackAdded, &[&group, &track]),
        Err(e) => cx.error(&e),
    }
}

fn append(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    add(perms, inv, None)
}

/// `insert <group> <position>`: the position counts from 1 and is stored 0-based.
fn insert(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let position = inv.int("position").unwrap_or(1).max(1);
    add(perms, inv, usize::try_from(position - 1).ok())
}

fn remove(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let track = cx.arg("track").to_ascii_lowercase();
    let group = cx.arg("group_name").to_ascii_lowercase();
    match cx.svc().track_remove(&track, &group) {
        Ok(()) => cx.done(Msg::TrackRemoved, &[&group, &track]),
        Err(e) => cx.error(&e),
    }
}
