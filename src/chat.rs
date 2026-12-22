//! Chat: puts a player's prefix and suffix around their name in the chat line.
//!
//! The host's chat does not read the groups provider, so the plugin renders the line itself:
//! `<prefix><name><suffix>: <message>`. Players without a prefix and suffix keep the default
//! line.

use std::sync::{Arc, OnceLock};

use serde_json::{Value, json};
use soulshale_plugin::event::ChatRender;
use soulshale_plugin::prelude::*;

use crate::service::PermsService;
use crate::state::{Perms, uuid_to_u128};

/// The render function is a plain `fn`, so it reaches the service through this cell.
static SERVICE: OnceLock<Arc<PermsService>> = OnceLock::new();

/// A text with `&` colour codes as a JSON component.
fn legacy_component(text: &str) -> Value {
    let text = Text::legacy(text);
    if text.is_json() {
        serde_json::from_str(text.as_str()).unwrap_or_else(|_| json!({ "text": text.as_str() }))
    } else {
        json!({ "text": text.as_str() })
    }
}

/// Builds the chat line from its parts. The name and message are JSON components already.
pub(crate) fn compose(
    prefix: Option<&str>,
    name_json: &str,
    suffix: Option<&str>,
    message_json: &str,
) -> String {
    let parse = |json: &str| {
        serde_json::from_str::<Value>(json).unwrap_or_else(|_| json!({ "text": json }))
    };
    let mut parts = Vec::with_capacity(5);
    if let Some(prefix) = prefix {
        parts.push(legacy_component(prefix));
    }
    parts.push(parse(name_json));
    if let Some(suffix) = suffix {
        parts.push(legacy_component(suffix));
    }
    parts.push(json!({ "text": ": ", "color": "white" }));
    parts.push(parse(message_json));
    json!({ "text": "", "extra": parts }).to_string()
}

fn render(_ctx: &Ctx<'_>, request: &ChatRender<'_>) -> Option<Text> {
    let service = SERVICE.get()?;
    let view = service.view(uuid_to_u128(request.player()))?;
    if view.prefix.is_none() && view.suffix.is_none() {
        return None;
    }
    Some(Text::json(compose(
        view.prefix.as_deref(),
        request.display_name(),
        view.suffix.as_deref(),
        request.message(),
    )))
}

pub fn register(load: &mut Load<Perms>, service: Arc<PermsService>) -> Result<()> {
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
}
