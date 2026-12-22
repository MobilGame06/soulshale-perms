//! The `meta`, `prefix` and `suffix` subtrees shared by users and groups.

use soulshale_plugin::Invocation;
use soulshale_plugin::prelude::*;

use super::args::{Cx, Kind, Target, now_ms, parse_value_tail, parse_value_temp_tail};
use super::holder::{
    Tail, context_tail, extras, gated, key_argument, leaf, list_or_empty, optional_tail,
    report_removed, report_set, required_tail, start,
};
use crate::lang::Msg;
use crate::model::{ContextSet, Node, NodeKind};
use crate::service::TempMode;
use crate::state::Perms;

// ---------------------------------------------------------------------------------------
// meta

/// `meta set|unset|settemp|info`.
pub fn meta_tree(kind: Kind) -> Command<Perms> {
    Command::<Perms>::literal("meta")
        .then(gated("set", kind, "meta.set").then(required_tail(
            key_argument(),
            Tail::Value,
            kind,
            meta_set,
        )))
        .then(gated("unset", kind, "meta.unset").then(optional_tail(
            key_argument(),
            Tail::Context,
            kind,
            meta_unset,
        )))
        .then(gated("settemp", kind, "meta.settemp").then(required_tail(
            key_argument(),
            Tail::ValueTemp,
            kind,
            meta_settemp,
        )))
        .then(leaf("info", kind, "meta.info", meta_info))
}

/// Removes the meta entries with this key in a context, except the one that is about to be set.
fn clear_meta_key(t: &Target<'_, '_>, key: &str, context: &ContextSet) -> Result<usize, String> {
    let nodes = t.cx.svc().own_nodes(&t.holder).map_err(|e| e.to_string())?;
    let mut removed = 0;
    for node in nodes {
        if matches!(node.kind(), NodeKind::Meta { key: k, .. } if k == key)
            && node.context == *context
        {
            let done = t.cx.svc().unset_node(&t.holder, &node.key, context, false);
            removed += usize::from(done.map_err(|e| e.to_string())?);
        }
    }
    Ok(removed)
}

fn meta_key_error(t: &Target<'_, '_>, key: &str) -> Option<Result<i32>> {
    key.contains('.')
        .then(|| t.cx.fail(Msg::Error, &["meta keys cannot contain '.'"]))
}

fn meta_set(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let (value, context) = match parse_value_tail(&t.cx.arg("args")) {
        Ok(parsed) => parsed,
        Err(e) => return t.cx.arg_error(&e),
    };
    let key = t.cx.arg("key").to_ascii_lowercase();
    if let Some(reply) = meta_key_error(&t, &key) {
        return reply;
    }
    if let Err(e) = clear_meta_key(&t, &key, &context) {
        return t.cx.fail(Msg::Error, &[&e]);
    }
    let node = Node::meta(&key, &value).in_context(context.clone());
    match t.cx.svc().set_node(&t.holder, node, TempMode::Replace) {
        Ok(outcome) => report_set(&t, &format!("meta {key}={value}"), &context, None, outcome),
        Err(e) => t.cx.error(&e),
    }
}

fn meta_settemp(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let (value, duration, mode, context) = match parse_value_temp_tail(&t.cx.arg("args")) {
        Ok(parsed) => parsed,
        Err(e) => return t.cx.arg_error(&e),
    };
    let key = t.cx.arg("key").to_ascii_lowercase();
    if let Some(reply) = meta_key_error(&t, &key) {
        return reply;
    }
    let expiry = now_ms().saturating_add(duration);
    let node = Node::meta(&key, &value)
        .in_context(context.clone())
        .expiring_at(expiry);
    match t.cx.svc().set_node(&t.holder, node, mode) {
        Ok(outcome) => report_set(
            &t,
            &format!("meta {key}={value}"),
            &context,
            Some(expiry),
            outcome,
        ),
        Err(e) => t.cx.error(&e),
    }
}

fn meta_unset(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let context = match context_tail(&t.cx) {
        Ok(context) => context,
        Err(e) => return t.cx.arg_error(&e),
    };
    let key = t.cx.arg("key").to_ascii_lowercase();
    match clear_meta_key(&t, &key, &context) {
        Ok(count) => report_removed(&t, &format!("meta {key}"), &context, count > 0),
        Err(e) => t.cx.fail(Msg::Error, &[&e]),
    }
}

fn meta_info(perms: &Perms, inv: &Invocation<'_>, kind: Kind) -> Result<i32> {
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
        .filter(|n| !n.is_expired(now))
        .filter_map(|n| {
            let (label, value) = match n.kind() {
                NodeKind::Meta { key, value } => (key.to_owned(), value),
                NodeKind::Prefix { weight, text } => (
                    format!("{} {weight}", t.cx.word(Msg::KindPrefix, &[])),
                    text,
                ),
                NodeKind::Suffix { weight, text } => (
                    format!("{} {weight}", t.cx.word(Msg::KindSuffix, &[])),
                    text,
                ),
                _ => return None,
            };
            Some(t.cx.line(Msg::EntryKv, &[&label, value, &extras(&t.cx, n, now)]))
        })
        .collect();
    list_or_empty(&t, Msg::MetaInfoHeader, &lines)
}

// ---------------------------------------------------------------------------------------
// prefix and suffix

/// `prefix` or `suffix` with `add|set|remove <weight> ...`.
pub fn chat_tree(kind: Kind, suffix: bool) -> Command<Perms> {
    let name = if suffix { "suffix" } else { "prefix" };
    let weight = || {
        Command::<Perms>::argument(
            "weight",
            ArgType::Integer {
                min: None,
                max: None,
            },
        )
    };
    let text = || Command::<Perms>::argument("text", ArgType::GreedyString);
    Command::<Perms>::literal(name)
        .then(gated("add", kind, &format!("{name}.add")).then(
            weight().then(text().executes(move |p, _, i| chat_write(p, i, kind, suffix, false))),
        ))
        .then(gated("set", kind, &format!("{name}.set")).then(
            weight().then(text().executes(move |p, _, i| chat_write(p, i, kind, suffix, true))),
        ))
        .then(
            gated("remove", kind, &format!("{name}.remove")).then(
                weight()
                    .executes(move |p, _, i| chat_remove(p, i, kind, suffix))
                    .then(text().executes(move |p, _, i| chat_remove(p, i, kind, suffix))),
            ),
        )
}

fn chat_word(cx: &Cx<'_, '_>, suffix: bool) -> String {
    cx.word(
        if suffix {
            Msg::KindSuffix
        } else {
            Msg::KindPrefix
        },
        &[],
    )
}

/// The weight and kind of a stored chat entry.
fn chat_entry(node: &Node, suffix: bool) -> Option<(i32, &str)> {
    match (node.kind(), suffix) {
        (NodeKind::Prefix { weight, text }, false) | (NodeKind::Suffix { weight, text }, true) => {
            Some((weight, text))
        }
        _ => None,
    }
}

fn chat_write(
    perms: &Perms,
    inv: &Invocation<'_>,
    kind: Kind,
    suffix: bool,
    replace: bool,
) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let weight = i32::try_from(inv.int("weight").unwrap_or(0)).unwrap_or(0);
    let text = t.cx.arg("text").trim().to_owned();
    if replace {
        let own = match t.cx.svc().own_nodes(&t.holder) {
            Ok(own) => own,
            Err(e) => return t.cx.error(&e),
        };
        for node in own
            .iter()
            .filter(|n| chat_entry(n, suffix).is_some_and(|(w, _)| w == weight))
        {
            if let Err(e) =
                t.cx.svc()
                    .unset_node(&t.holder, &node.key, &node.context, false)
            {
                return t.cx.error(&e);
            }
        }
    }
    let node = if suffix {
        Node::suffix(weight, &text)
    } else {
        Node::prefix(weight, &text)
    };
    let thing = format!("{} {weight}: {text}", chat_word(&t.cx, suffix));
    match t.cx.svc().set_node(&t.holder, node, TempMode::Replace) {
        Ok(outcome) => report_set(&t, &thing, &ContextSet::global(), None, outcome),
        Err(e) => t.cx.error(&e),
    }
}

fn chat_remove(perms: &Perms, inv: &Invocation<'_>, kind: Kind, suffix: bool) -> Result<i32> {
    let Some(t) = start(perms, inv, kind)? else {
        return Ok(0);
    };
    let weight = i32::try_from(inv.int("weight").unwrap_or(0)).unwrap_or(0);
    let text = t.cx.arg("text");
    let text = text.trim();
    let own = match t.cx.svc().own_nodes(&t.holder) {
        Ok(own) => own,
        Err(e) => return t.cx.error(&e),
    };
    let mut removed = false;
    for node in own.iter().filter(|n| {
        chat_entry(n, suffix).is_some_and(|(w, tx)| w == weight && (text.is_empty() || tx == text))
    }) {
        match t
            .cx
            .svc()
            .unset_node(&t.holder, &node.key, &node.context, false)
        {
            Ok(done) => removed |= done,
            Err(e) => return t.cx.error(&e),
        }
    }
    let thing = format!("{} {weight}", chat_word(&t.cx, suffix));
    report_removed(&t, &thing, &ContextSet::global(), removed)
}
