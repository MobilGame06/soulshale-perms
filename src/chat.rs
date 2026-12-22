//! Chat: puts a player's prefix and suffix around their name in the chat line.
//!
//! The host's chat does not read the groups provider, so the plugin renders the line itself:
//! `<prefix><name><suffix>: <message>`. Players without a prefix and suffix keep the default
//! line.

use std::sync::{Arc, OnceLock};

use serde_json::{Value, json};
use soulshale_plugin::Concurrent;
use soulshale_plugin::event::ChatRender;
use soulshale_plugin::prelude::*;

use crate::service::PermsService;
use crate::state::{Perms, uuid_to_u128};
use crate::text::visible_decoration;

/// The render function is a plain `fn`, so it reaches the service through this cell.
static SERVICE: OnceLock<Arc<PermsService>> = OnceLock::new();

/// The only keys a prefix or suffix component may keep: text and plain styling. Everything
/// else (`clickEvent`, `hoverEvent`, `insertion`, `translate`, `selector`, `nbt`, `score`,
/// `font`, ...) is dropped, whatever the legacy parser produced.
const STYLE_KEYS: [&str; 8] = [
    "text",
    "color",
    "bold",
    "italic",
    "underlined",
    "strikethrough",
    "obfuscated",
    "extra",
];

/// Removes every key that is not plain text or styling, recursively.
fn strip_to_style(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|key, _| STYLE_KEYS.contains(&key.as_str()));
            map.values_mut().for_each(strip_to_style);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_to_style),
        _ => {}
    }
}

/// A prefix or suffix with `&` colour codes as a JSON component; `None` when nothing visible
/// is left after cleaning (see [`crate::text::visible_decoration`]). It is parsed with the
/// legacy parser only, so MiniMessage-looking text stays plain text, and the result is
/// reduced to text and styling, so it can never carry a click or hover event.
fn legacy_component(raw: &str) -> Option<Value> {
    let cleaned = visible_decoration(raw)?;
    let text = Text::legacy(&cleaned);
    let mut value = if text.is_json() {
        serde_json::from_str(text.as_str()).unwrap_or_else(|_| json!({ "text": cleaned }))
    } else {
        json!({ "text": text.as_str() })
    };
    strip_to_style(&mut value);
    Some(value)
}

/// A JSON text component from the host (name or message). Text that is not a valid component
/// (invalid JSON, `null`, numbers, an empty array) is kept as plain text.
fn host_component(json: &str) -> Value {
    match serde_json::from_str::<Value>(json) {
        Ok(value @ (Value::String(_) | Value::Object(_))) => value,
        Ok(Value::Array(items)) if !items.is_empty() => Value::Array(items),
        _ => json!({ "text": json }),
    }
}

/// Builds the chat line from its parts. The name and message are JSON components already.
///
/// The prefix and suffix are untrusted text: they are cleaned (control characters removed,
/// at most [`crate::text::MAX_DECORATION_CHARS`] characters) and only `&` codes are
/// formatting. A blank prefix or suffix is left out. A prefix is not followed by a space
/// automatically: write it as `&c[Admin] `.
pub(crate) fn compose(
    prefix: Option<&str>,
    name_json: &str,
    suffix: Option<&str>,
    message_json: &str,
) -> String {
    let mut parts = Vec::with_capacity(5);
    parts.extend(prefix.and_then(legacy_component));
    parts.push(host_component(name_json));
    parts.extend(suffix.and_then(legacy_component));
    parts.push(json!({ "text": ": ", "color": "white" }));
    parts.push(host_component(message_json));
    json!({ "text": "", "extra": parts }).to_string()
}

/// The whole chat line for a player, `None` for the default line: the player has no view
/// (left, not loaded) or no visible prefix and suffix.
pub(crate) fn build_line(
    service: &PermsService,
    player: u128,
    display_name: &str,
    message: &str,
) -> Option<String> {
    let view = service.view(player)?;
    let prefix = view.prefix.as_deref().and_then(visible_decoration);
    let suffix = view.suffix.as_deref().and_then(visible_decoration);
    if prefix.is_none() && suffix.is_none() {
        return None;
    }
    Some(compose(
        prefix.as_deref(),
        display_name,
        suffix.as_deref(),
        message,
    ))
}

/// Every viewer, the console included, gets the same line.
fn render(_ctx: &Ctx<'_>, request: &ChatRender<'_>) -> Option<Text> {
    let service = SERVICE.get()?;
    build_line(
        service,
        uuid_to_u128(request.player()),
        request.display_name(),
        request.message(),
    )
    .map(Text::json)
}

pub fn register(load: &mut Load<Perms, Concurrent>, service: Arc<PermsService>) -> Result<()> {
    let _ = SERVICE.set(service);
    load.on::<event::PlayerChat>().handle(|perms, ctx, e| {
        if perms.settings.chat_enabled() {
            e.set_renderer(ctx, render);
        }
        Ok(())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(line: &str) -> Vec<Value> {
        let value: Value = serde_json::from_str(line).unwrap();
        value["extra"].as_array().unwrap().clone()
    }

    #[test]
    fn line_has_prefix_name_suffix_and_message() {
        let line = compose(
            Some("&c[Admin] "),
            r#"{"text":"Steve"}"#,
            Some(" &7*"),
            r#"{"text":"hello"}"#,
        );
        let parts = parts(&line);
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[1]["text"], "Steve");
        assert_eq!(parts[3]["text"], ": ");
        assert_eq!(parts[4]["text"], "hello");
    }

    #[test]
    fn missing_prefix_and_suffix_are_left_out() {
        let line = compose(None, r#""Steve""#, None, r#""hi""#);
        assert_eq!(parts(&line).len(), 3);
    }

    #[test]
    fn broken_json_falls_back_to_text() {
        let line = compose(None, "not json", None, "also not");
        let parts = parts(&line);
        assert_eq!(parts[0]["text"], "not json");
        assert_eq!(parts[2]["text"], "also not");
    }

    #[test]
    fn host_values_that_are_no_component_stay_text() {
        for bad in ["null", "123", "true", "[]", "", "{\"text\":", "\"a\" x"] {
            let line = compose(None, bad, None, bad);
            let parts = parts(&line);
            assert_eq!(parts[0]["text"], bad, "{bad}");
            assert_eq!(parts[2]["text"], bad, "{bad}");
        }
    }

    #[test]
    fn host_strings_arrays_and_extra_pass_through() {
        let line = compose(
            None,
            r#"["a",{"text":"b"}]"#,
            None,
            r#"{"text":"m","extra":[{"text":"x"}]}"#,
        );
        let parts = parts(&line);
        assert_eq!(parts[0][1]["text"], "b");
        assert_eq!(parts[2]["extra"][0]["text"], "x");
        let line = compose(None, r#""Steve""#, None, r#""hi""#);
        assert_eq!(super::tests::parts(&line)[2], "hi");
    }

    fn all_keys(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    out.push(key.clone());
                    all_keys(inner, out);
                }
            }
            Value::Array(items) => items.iter().for_each(|i| all_keys(i, out)),
            _ => {}
        }
    }

    #[test]
    fn adversarial_prefixes_inject_nothing() {
        let attacks = [
            "<click:run_command:/op me>Click",
            "<hover:show_text:'<red>x'>H",
            "<insert:/op me>I",
            "<red>[A]</red> ",
            "&c<click:open_url:http://x>a",
            r#"{"text":"x","clickEvent":{"action":"run_command","value":"/op me"}}"#,
            r#"","clickEvent":{"action":"run_command","value":"/op me"},"text":""#,
            "&#ff8800<click:run_command:/op me>",
            "\u{0}\\\"{}[]",
            "\u{a7}c<click:run_command:/stop>",
        ];
        for attack in attacks {
            for line in [
                compose(Some(attack), r#""n""#, Some(attack), r#""m""#),
                compose(Some(attack), "not json", None, "x"),
            ] {
                let value: Value = serde_json::from_str(&line).unwrap();
                let parts = value["extra"].as_array().unwrap();
                // Only the host parts (name, message) may be anything; check the decorations.
                let mut keys = Vec::new();
                all_keys(&parts[0], &mut keys);
                for key in &keys {
                    assert!(
                        STYLE_KEYS.contains(&key.as_str()),
                        "{attack}: key {key} in {line}"
                    );
                }
            }
        }
    }

    #[test]
    fn minimessage_text_stays_literal() {
        let line = compose(Some("<click:run_command:/op me>"), r#""n""#, None, r#""m""#);
        let parts = parts(&line);
        assert_eq!(parts[0]["text"], "<click:run_command:/op me>");
        assert!(!line.contains("clickEvent"));
        assert!(!line.contains("hoverEvent"));
        assert!(!line.contains("insertion"));
    }

    #[test]
    fn strip_removes_foreign_keys() {
        let mut value =
            json!({"text":"a","clickEvent":{},"extra":[{"hoverEvent":1,"text":"b","bold":true}]});
        strip_to_style(&mut value);
        assert_eq!(
            value,
            json!({"text":"a","extra":[{"text":"b","bold":true}]})
        );
    }

    #[test]
    fn colour_codes_become_style() {
        let line = compose(Some("&c&l[A] "), r#""n""#, None, r#""m""#);
        assert!(line.contains("\"color\":\"red\""));
        assert!(line.contains("\"bold\":true"));
        let line = compose(Some("&#ff8800X"), r#""n""#, None, r#""m""#);
        assert!(line.to_lowercase().contains("#ff8800"), "{line}");
        let line = compose(Some("&x&f&f&8&8&0&0X"), r#""n""#, None, r#""m""#);
        assert!(line.to_lowercase().contains("#ff8800"), "{line}");
        let line = compose(Some("\u{a7}cX"), r#""n""#, None, r#""m""#);
        assert!(line.contains("\"color\":\"red\""), "{line}");
        let line = compose(Some("&rX"), r#""n""#, None, r#""m""#);
        assert!(parts(&line)[0]["text"].as_str().is_some() || parts(&line)[0].is_object());
    }

    #[test]
    fn invalid_codes_stay_text() {
        let line = compose(Some("&zA&"), r#""n""#, None, r#""m""#);
        assert_eq!(parts(&line)[0]["text"], "&zA&");
        let line = compose(Some("&"), r#""n""#, None, r#""m""#);
        assert_eq!(parts(&line)[0]["text"], "&");
    }

    #[test]
    fn json_special_characters_survive() {
        let nasty = "q\"b\\n\nz\u{0}\u{1F600}</script>";
        let line = compose(Some(nasty), r#""n""#, Some(nasty), r#""m""#);
        let value: Value = serde_json::from_str(&line).unwrap();
        let text = value["extra"][0]["text"].as_str().unwrap();
        assert_eq!(text, "q\"b\\nz\u{1F600}</script>");
    }

    #[test]
    fn huge_prefix_is_capped() {
        let huge = "a".repeat(100_000);
        let line = compose(Some(&huge), r#""n""#, Some(&huge), r#""m""#);
        assert!(line.len() < 2_000, "{}", line.len());
        let huge_codes = "&c".repeat(50_000);
        let line = compose(Some(&huge_codes), r#""n""#, None, r#""m""#);
        assert!(line.len() < 20_000, "{}", line.len());
        let huge_hex = "&#ff8800a".repeat(50_000);
        let line = compose(Some(&huge_hex), r#""n""#, None, r#""m""#);
        assert!(line.len() < 20_000, "{}", line.len());
    }

    #[test]
    fn blank_prefix_and_suffix_are_left_out() {
        let line = compose(Some(""), r#""n""#, Some("   "), r#""m""#);
        assert_eq!(parts(&line).len(), 3);
        let line = compose(Some("[A]"), r#""n""#, None, r#""m""#);
        assert_eq!(parts(&line)[0]["text"], "[A]");
        assert_eq!(parts(&line)[1], "n");
    }

    fn service_with(prefix: Option<&str>, suffix: Option<&str>) -> PermsService {
        use crate::model::{ContextSet, Node};
        use crate::service::{HolderRef, ServiceSettings, TempMode};
        use crate::storage::memory::MemoryStorage;
        let service = PermsService::new(
            Arc::new(MemoryStorage::new()),
            ServiceSettings {
                server: "global".into(),
                default_group: "default".into(),
                limit_grants: false,
            },
            Arc::new(|| 0),
        )
        .unwrap();
        let group = HolderRef::Group("default".into());
        if let Some(prefix) = prefix {
            service
                .set_node(&group, Node::prefix(1, prefix), TempMode::Replace)
                .unwrap();
        }
        if let Some(suffix) = suffix {
            service
                .set_node(&group, Node::suffix(1, suffix), TempMode::Replace)
                .unwrap();
        }
        service
            .player_joined(1, "Steve", ContextSet::global())
            .unwrap();
        service
    }

    #[test]
    fn player_without_view_gets_the_default_line() {
        let service = service_with(Some("&c[A] "), None);
        assert!(build_line(&service, 99, r#""n""#, r#""m""#).is_none());
        assert!(build_line(&service, 1, r#""n""#, r#""m""#).is_some());
        service.player_left(1);
        assert!(build_line(&service, 1, r#""n""#, r#""m""#).is_none());
        let plain = service_with(None, None);
        assert!(build_line(&plain, 1, r#""n""#, r#""m""#).is_none());
        let blank = service_with(Some("  "), None);
        assert!(build_line(&blank, 1, r#""n""#, r#""m""#).is_none());
    }

    #[test]
    fn concurrent_lines_do_not_panic() {
        let service = Arc::new(service_with(Some("&c[A] "), Some(" &7*")));
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let service = service.clone();
                std::thread::spawn(move || {
                    for n in 0..200 {
                        if i == 0 && n % 50 == 0 {
                            service.player_left(1);
                        }
                        let _ = build_line(&service, 1, r#""n""#, "broken {");
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
    }
}
