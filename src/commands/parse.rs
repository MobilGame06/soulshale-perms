//! Parsing of the free-form tail of commands: booleans, durations, modes and contexts.

use crate::model::ContextSet;
use crate::model::duration::parse_duration;
use crate::service::TempMode;

/// Why the free-form tail of a command could not be understood.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgError {
    Bool(String),
    Duration { input: String, reason: String },
    Context(String),
    Mode(String),
    Missing(&'static str),
}

/// `true` or `false`.
pub fn parse_bool(token: &str) -> Result<bool, ArgError> {
    match token.to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(ArgError::Bool(token.to_owned())),
    }
}

/// `accumulate`, `replace` or `deny`.
pub fn parse_mode(token: &str) -> Result<TempMode, ArgError> {
    match token.to_ascii_lowercase().as_str() {
        "accumulate" => Ok(TempMode::Accumulate),
        "replace" => Ok(TempMode::Replace),
        "deny" => Ok(TempMode::Deny),
        _ => Err(ArgError::Mode(token.to_owned())),
    }
}

fn parse_length(token: &str) -> Result<i64, ArgError> {
    parse_duration(token).map_err(|e| ArgError::Duration {
        input: token.to_owned(),
        reason: e.to_string(),
    })
}

/// Reads `server=x`, `world=x` and `gamemode=x` tokens into a context.
pub fn parse_context<'a>(
    tokens: impl IntoIterator<Item = &'a str>,
) -> Result<ContextSet, ArgError> {
    let mut context = ContextSet::global();
    for token in tokens {
        let bad = || ArgError::Context(token.to_owned());
        let (key, value) = token.split_once('=').ok_or_else(bad)?;
        if value.is_empty() {
            return Err(bad());
        }
        let slot = match key.to_ascii_lowercase().as_str() {
            "server" => &mut context.server,
            "world" => &mut context.world,
            "gamemode" => &mut context.gamemode,
            _ => return Err(bad()),
        };
        if slot.replace(value.to_ascii_lowercase()).is_some() {
            return Err(bad());
        }
    }
    Ok(context)
}

/// The tail of `permission set`: `[true|false] [context...]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetArgs {
    pub value: bool,
    pub context: ContextSet,
}

/// Parses `[true|false] [context...]`; the value defaults to `true`.
pub fn parse_set_args(tail: &str) -> Result<SetArgs, ArgError> {
    let mut tokens = tail.split_whitespace().peekable();
    let value = match tokens.peek() {
        Some(token) if !token.contains('=') => {
            let value = parse_bool(token)?;
            tokens.next();
            value
        }
        _ => true,
    };
    Ok(SetArgs {
        value,
        context: parse_context(tokens)?,
    })
}

/// The tail of `settemp`: `<true|false> <duration> [mode] [context...]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TempArgs {
    pub value: bool,
    pub duration_ms: i64,
    pub mode: TempMode,
    pub context: ContextSet,
}

/// Parses `<true|false> <duration> [accumulate|replace|deny] [context...]`.
pub fn parse_temp_args(tail: &str) -> Result<TempArgs, ArgError> {
    let mut tokens = tail.split_whitespace();
    let value = parse_bool(tokens.next().ok_or(ArgError::Missing("true|false"))?)?;
    let rest = parse_duration_tail(tokens.collect::<Vec<_>>().join(" ").as_str())?;
    Ok(TempArgs {
        value,
        duration_ms: rest.0,
        mode: rest.1,
        context: rest.2,
    })
}

/// Parses `<duration> [accumulate|replace|deny] [context...]`.
pub fn parse_duration_tail(tail: &str) -> Result<(i64, TempMode, ContextSet), ArgError> {
    let mut tokens = tail.split_whitespace().peekable();
    let duration = parse_length(tokens.next().ok_or(ArgError::Missing("duration"))?)?;
    let mode = match tokens.peek() {
        Some(token) if !token.contains('=') => {
            let mode = parse_mode(token)?;
            tokens.next();
            mode
        }
        _ => TempMode::Replace,
    };
    Ok((duration, mode, parse_context(tokens)?))
}

/// Parses `<value> [context...]` (meta values are one word).
pub fn parse_value_tail(tail: &str) -> Result<(String, ContextSet), ArgError> {
    let mut tokens = tail.split_whitespace();
    let value = tokens.next().ok_or(ArgError::Missing("value"))?.to_owned();
    Ok((value, parse_context(tokens)?))
}

/// Parses `<value> <duration> [mode] [context...]`.
pub fn parse_value_temp_tail(tail: &str) -> Result<(String, i64, TempMode, ContextSet), ArgError> {
    let mut tokens = tail.splitn(2, char::is_whitespace);
    let value = tokens.next().filter(|v| !v.is_empty());
    let value = value.ok_or(ArgError::Missing("value"))?.to_owned();
    let (duration, mode, context) = parse_duration_tail(tokens.next().unwrap_or(""))?;
    Ok((value, duration, mode, context))
}

/// The set fields of a context as `key=value` words.
pub fn context_parts(context: &ContextSet) -> Vec<String> {
    [
        ("server", &context.server),
        ("world", &context.world),
        ("gamemode", &context.gamemode),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.as_ref().map(|v| format!("{key}={v}")))
    .collect()
}

/// A context for display: empty when global, else ` [server=a, world=b]`.
pub fn context_suffix(context: &ContextSet) -> String {
    let parts = context_parts(context);
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(server: Option<&str>, world: Option<&str>) -> ContextSet {
        ContextSet {
            server: server.map(str::to_owned),
            world: world.map(str::to_owned),
            gamemode: None,
        }
    }

    #[test]
    fn set_args_default_to_true() {
        let a = parse_set_args("").unwrap();
        assert!(a.value && a.context.is_global());
        let a = parse_set_args("false server=Lobby world=w").unwrap();
        assert!(!a.value);
        assert_eq!(a.context, ctx(Some("lobby"), Some("w")));
        let a = parse_set_args("server=x").unwrap();
        assert!(a.value);
        assert_eq!(a.context, ctx(Some("x"), None));
    }

    #[test]
    fn set_args_reject_garbage() {
        assert!(matches!(parse_set_args("maybe"), Err(ArgError::Bool(_))));
        assert!(matches!(
            parse_set_args("true foo=1"),
            Err(ArgError::Context(_))
        ));
        assert!(matches!(
            parse_set_args("true server="),
            Err(ArgError::Context(_))
        ));
        assert!(matches!(
            parse_set_args("server=a server=b"),
            Err(ArgError::Context(_))
        ));
        assert!(matches!(
            parse_set_args("true oops"),
            Err(ArgError::Context(_))
        ));
    }

    #[test]
    fn temp_args_parse_duration_mode_and_context() {
        let a = parse_temp_args("true 1d").unwrap();
        assert_eq!(a.duration_ms, 86_400_000);
        assert_eq!(a.mode, TempMode::Replace);
        let a = parse_temp_args("false 1h30m accumulate world=nether").unwrap();
        assert!(!a.value);
        assert_eq!(a.duration_ms, 5_400_000);
        assert_eq!(a.mode, TempMode::Accumulate);
        assert_eq!(a.context.world.as_deref(), Some("nether"));
        let a = parse_temp_args("true 5m server=a").unwrap();
        assert_eq!(a.context.server.as_deref(), Some("a"));
        assert_eq!(a.mode, TempMode::Replace);
    }

    #[test]
    fn temp_args_report_what_is_wrong() {
        assert_eq!(parse_temp_args(""), Err(ArgError::Missing("true|false")));
        assert_eq!(parse_temp_args("true"), Err(ArgError::Missing("duration")));
        assert!(matches!(
            parse_temp_args("true 5"),
            Err(ArgError::Duration { .. })
        ));
        assert!(matches!(
            parse_temp_args("true 5m sometimes"),
            Err(ArgError::Mode(_))
        ));
        assert!(matches!(parse_temp_args("yes 5m"), Err(ArgError::Bool(_))));
    }

    #[test]
    fn value_tails() {
        let (v, c) = parse_value_tail("red server=a").unwrap();
        assert_eq!(v, "red");
        assert_eq!(c.server.as_deref(), Some("a"));
        assert_eq!(parse_value_tail(""), Err(ArgError::Missing("value")));
        let (v, ms, mode, _) = parse_value_temp_tail("gold 2h deny").unwrap();
        assert_eq!((v.as_str(), ms, mode), ("gold", 7_200_000, TempMode::Deny));
        assert!(parse_value_temp_tail("gold").is_err());
    }

    #[test]
    fn context_text() {
        assert_eq!(context_suffix(&ContextSet::global()), "");
        assert_eq!(
            context_suffix(&ctx(Some("a"), Some("b"))),
            " [server=a, world=b]"
        );
    }
}
