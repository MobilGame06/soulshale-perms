//! The `meta`, `prefix` and `suffix` subtrees shared by users and groups.

use soulshale_plugin::Concurrent;
use soulshale_plugin::Invocation;
use soulshale_plugin::prelude::*;

use super::args::{Cx, Kind, Target, now_ms, parse_value_tail, parse_value_temp_tail};
use super::holder::{
    Tail, container, context_tail, extras, gated, key_argument, leaf, list_or_empty, optional_tail,
    report_removed, report_set, required_tail, start,
};
use crate::lang::Msg;
use crate::model::{ContextSet, Node, NodeKind};
use crate::service::TempMode;
use crate::state::Perms;

// ---------------------------------------------------------------------------------------
// meta

/// `meta set|unset|settemp|info`.
pub fn meta_tree(kind: Kind) -> Command<Perms, Concurrent> {
    container("meta", kind, "meta")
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

/// Checks a meta value before anything is removed: no control characters and a key
/// `meta.<key>.<value>` within the key limit.
pub fn meta_value_check(key: &str, value: &str) -> Result<(), TextError> {
    if key.chars().chain(value.chars()).any(char::is_control) {
        return Err(TextError::Control);
    }
    let room = MAX_KEY_BYTES.saturating_sub(Node::meta(key, "").key.len());
    if value.len() > room {
        return Err(TextError::TooLong(room));
    }
    Ok(())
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
    if let Err(e) = meta_value_check(&key, &value) {
        return text_error(&t, &e);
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
    if let Err(e) = meta_value_check(&key, &value) {
        return text_error(&t, &e);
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
pub fn chat_tree(kind: Kind, suffix: bool) -> Command<Perms, Concurrent> {
    let name = if suffix { "suffix" } else { "prefix" };
    let weight = || {
        Command::<Perms, Concurrent>::argument(
            "weight",
            ArgType::Integer {
                min: None,
                max: None,
            },
        )
    };
    let text = || Command::<Perms, Concurrent>::argument("text", ArgType::GreedyString);
    container(name, kind, name)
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

/// The longest node key the service stores, in bytes (mirrors the limit of `set_node`).
const MAX_KEY_BYTES: usize = 256;

/// Why the text of a prefix or suffix is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextError {
    Empty,
    /// More bytes than fit in a node key; carries how many the text may have.
    TooLong(usize),
    Control,
}

/// The text of a prefix or suffix of `weight`: trimmed, not empty, free of control characters
/// and short enough that the whole key `prefix.<weight>.<text>` stays within the key limit
/// (which is below the 256 characters the chat shows). `&` codes pass unchanged.
pub fn chat_text(raw: &str, weight: i32, suffix: bool) -> Result<String, TextError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(TextError::Empty);
    }
    if text.chars().any(char::is_control) {
        return Err(TextError::Control);
    }
    let header = if suffix {
        Node::suffix(weight, "")
    } else {
        Node::prefix(weight, "")
    };
    let room = MAX_KEY_BYTES.saturating_sub(header.key.len());
    if text.len() > room {
        return Err(TextError::TooLong(room));
    }
    Ok(text.to_owned())
}

/// The reply for a refused text.
fn text_error(t: &Target<'_, '_>, error: &TextError) -> Result<i32> {
    match error {
        TextError::Empty => t.cx.fail(Msg::ChatTextEmpty, &[]),
        TextError::TooLong(room) => t.cx.fail(Msg::ChatTextTooLong, &[&room.to_string()]),
        TextError::Control => t.cx.fail(Msg::ChatTextInvalid, &[]),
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
    let text = match chat_text(&t.cx.arg("text"), weight, suffix) {
        Ok(text) => text,
        Err(e) => return text_error(&t, &e),
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_text_is_trimmed_and_kept_as_typed() {
        assert_eq!(
            chat_text("  &c[Admin] ", 10, false).as_deref(),
            Ok("&c[Admin]")
        );
        assert_eq!(
            chat_text("&#ff00ff<x>{0}", 0, true).as_deref(),
            Ok("&#ff00ff<x>{0}")
        );
        assert_eq!(chat_text("a.b.c", -5, false).as_deref(), Ok("a.b.c"));
    }

    #[test]
    fn chat_text_refuses_empty_and_control_characters() {
        for blank in ["", "   ", "\t"] {
            assert_eq!(chat_text(blank, 1, false), Err(TextError::Empty));
        }
        for bad in ["a\nb", "a\0b", "a\u{7}b", "a\u{85}b"] {
            assert_eq!(chat_text(bad, 1, false), Err(TextError::Control), "{bad:?}");
        }
    }

    #[test]
    fn chat_text_is_capped_so_the_key_fits() {
        let at_most = |weight: i32, suffix: bool| -> usize {
            match chat_text(&"x".repeat(1000), weight, suffix) {
                Err(TextError::TooLong(room)) => room,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(at_most(1, false), 256 - "prefix.1.".len());
        assert_eq!(at_most(i32::MIN, true), 256 - "suffix.-2147483648.".len());
        for (weight, suffix) in [(0, false), (i32::MAX, true), (i32::MIN, false)] {
            let room = at_most(weight, suffix);
            let text = "y".repeat(room);
            let ok = chat_text(&text, weight, suffix).expect("fits");
            let node = if suffix {
                Node::suffix(weight, &ok)
            } else {
                Node::prefix(weight, &ok)
            };
            assert_eq!(node.key.len(), 256);
            assert!(chat_text(&format!("{text}y"), weight, suffix).is_err());
        }
        // Multi-byte text counts in bytes: the key limit is in bytes too.
        let umlauts = "\u{e4}".repeat(200);
        assert!(matches!(
            chat_text(&umlauts, 1, false),
            Err(TextError::TooLong(_))
        ));
    }

    #[test]
    fn meta_values_are_checked_before_anything_is_removed() {
        assert_eq!(meta_value_check("rank", "vip"), Ok(()));
        assert_eq!(meta_value_check("rank", "a\u{7}"), Err(TextError::Control));
        assert_eq!(meta_value_check("ra\u{7}nk", "a"), Err(TextError::Control));
        let room = 256 - "meta.rank.".len();
        assert_eq!(meta_value_check("rank", &"v".repeat(room)), Ok(()));
        assert_eq!(
            meta_value_check("rank", &"v".repeat(room + 1)),
            Err(TextError::TooLong(room))
        );
    }

    #[test]
    fn meta_keys_with_dots_are_refused_values_may_have_them() {
        let node = Node::meta("rank", "a.b");
        assert_eq!(
            node.kind(),
            NodeKind::Meta {
                key: "rank",
                value: "a.b"
            }
        );
    }
}
