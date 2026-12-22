//! The commands that are not about one user, group or track: `search`, `check`, `verbose`,
//! `info`, `reload`, `export`, `import`, `backup`, `editor` and `applyedits`.

use std::path::PathBuf;

use soulshale_plugin::prelude::*;
use soulshale_plugin::{Invocation, Sender};

use super::args::{
    Cx, Kind, MAX_LINES, now_ms, online_names, owned, parse_context, perm_node,
    permission_candidates, registered_nodes, resolve_user, starting_with, target,
};
use super::holder::check_report;
use crate::error::{PermsError, PermsResult};
use crate::lang::{Lang, Msg, render};
use crate::luckperms::apply::Report;
use crate::luckperms::http::{UreqBytebin, host_of, valid_code};
use crate::luckperms::payload::Uploader;
use crate::luckperms::{self, LpError};
use crate::service::{VerboseEntry, format_uuid};
use crate::state::{Perms, uuid_to_u128};
use crate::storage::backup::{prune_backups, read_bundle, write_backup};
use crate::storage::json::atomic_write;
use crate::storage::memory::MemoryStorage;
use crate::storage::{Bundle, Storage};

type Handler = fn(&Perms, &Invocation<'_>) -> Result<i32>;

fn run(command: Command<Perms>, f: Handler) -> Command<Perms> {
    command.executes(move |perms, _, inv| f(perms, inv))
}

fn gated(name: &str) -> Command<Perms> {
    Command::<Perms>::literal(name).requires(&perm_node(name))
}

fn node_argument(name: &str) -> Command<Perms> {
    Command::<Perms>::argument(name, ArgType::Word)
        .suggests(|perms, _, req| Ok(permission_candidates(perms, req.remaining())))
}

/// All the general commands.
pub fn trees() -> Vec<Command<Perms>> {
    let user = || {
        Command::<Perms>::argument("user", ArgType::Word)
            .suggests(|_, _, req| Ok(starting_with(req.remaining(), online_names())))
    };
    let file = |name: &str| {
        Command::<Perms>::argument(name, ArgType::Word)
            .suggests(|_, _, req| Ok(starting_with(req.remaining(), export_files())))
    };
    vec![
        gated("search").then(run(node_argument("node"), search)),
        gated("check").then(user().then(run(
            node_argument("node").then(run(
                Command::<Perms>::argument("args", ArgType::GreedyString),
                check,
            )),
            check,
        ))),
        Command::<Perms>::literal("verbose")
            .requires(&perm_node("verbose"))
            .then(run(Command::<Perms>::literal("on"), verbose_on).then(run(user(), verbose_on)))
            .then(run(Command::<Perms>::literal("off"), verbose_off))
            .then(run(Command::<Perms>::literal("paste"), verbose_paste)),
        run(gated("info"), info),
        run(gated("reload"), reload),
        gated("export")
            .executes(|perms, _, inv| export(perms, inv))
            .then(run(
                Command::<Perms>::argument("file", ArgType::Word),
                export,
            )),
        gated("import").then(run(file("file"), import)),
        run(gated("backup"), backup),
        run(gated("editor"), editor).then(run(
            Command::<Perms>::argument("mode", ArgType::Word)
                .suggests(|_, _, req| Ok(starting_with(req.remaining(), owned(&EDITOR_MODES)))),
            editor,
        )),
        gated("applyedits").then(
            run(
                Command::<Perms>::argument("code", ArgType::Word),
                apply_edits,
            )
            .then(run(
                Command::<Perms>::argument("flag", ArgType::Word)
                    .suggests(|_, _, req| Ok(starting_with(req.remaining(), owned(&["--force"])))),
                apply_edits,
            )),
        ),
    ]
}

fn search(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let node = cx.arg("node").to_ascii_lowercase();
    match cx.svc().search_users(&node) {
        Err(e) => cx.error(&e),
        Ok(found) if found.is_empty() => cx.fail(Msg::SearchNone, &[&node]),
        Ok(found) => {
            let lines: Vec<String> = found
                .iter()
                .map(|u| cx.line(Msg::MemberEntry, &[&u.name, &format_uuid(u.uuid)]))
                .collect();
            let header = cx.line(Msg::SearchHeader, &[&node, &lines.len().to_string()]);
            cx.list(&header, &lines)?;
            Ok(1)
        }
    }
}

fn check(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let Some(t) = target(perms, inv, Kind::User)? else {
        return Ok(0);
    };
    let context = match parse_context(t.cx.arg("args").split_whitespace()) {
        Ok(context) => context,
        Err(e) => return t.cx.arg_error(&e),
    };
    check_report(&t, &t.cx.arg("node"), &context)
}

fn verbose_on(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let typed = cx.arg("user");
    if typed.is_empty() {
        cx.svc().set_verbose(true, None);
        return cx.done(Msg::VerboseOn, &[&cx.word(Msg::EveryoneWord, &[])]);
    }
    match resolve_user(perms, &typed) {
        Some((uuid, name)) => {
            cx.svc().set_verbose(true, Some(uuid));
            cx.done(Msg::VerboseOn, &[&name])
        }
        None => cx.fail(Msg::UnknownUser, &[&typed]),
    }
}

fn verbose_off(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    cx.svc().set_verbose(false, None);
    cx.done(Msg::VerboseOff, &[])
}

/// `hh:mm:ss` (UTC) of a time in milliseconds.
fn clock_text(ms: i64) -> String {
    let secs = (ms / 1000).rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn verbose_line(cx: &Cx<'_, '_>, entry: &VerboseEntry) -> String {
    let name = cx.svc().view(entry.uuid).map_or_else(
        || format_uuid(entry.uuid)[..8].to_owned(),
        |v| v.name.clone(),
    );
    let msg = match entry.result {
        Some(true) => Msg::VerboseTrue,
        Some(false) => Msg::VerboseFalse,
        None => Msg::VerboseUnset,
    };
    cx.line(msg, &[&clock_text(entry.at_ms), &name, &entry.node])
}

fn verbose_paste(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let entries = cx.svc().take_verbose();
    if entries.is_empty() {
        return cx.fail(Msg::VerboseNone, &[]);
    }
    let skip = entries.len().saturating_sub(MAX_LINES);
    let lines: Vec<String> = entries
        .iter()
        .skip(skip)
        .map(|e| verbose_line(&cx, e))
        .collect();
    cx.list(
        &cx.line(Msg::VerboseHeader, &[&entries.len().to_string()]),
        &lines,
    )?;
    Ok(1)
}

fn data_dir() -> PermsResult<PathBuf> {
    soulshale_plugin::data_dir().map_err(|e| PermsError::Storage(e.to_string()))
}

fn info(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let dir = data_dir().map_or_else(|_| "?".to_owned(), |d| d.display().to_string());
    let state = if cx.svc().verbose_enabled() {
        Msg::OnWord
    } else {
        Msg::OffWord
    };
    cx.say_markup(&cx.line(Msg::PluginInfoHead, &[env!("CARGO_PKG_VERSION")]))?;
    cx.say_markup(&cx.line(Msg::PluginInfoStorage, &[&dir]))?;
    cx.say_markup(&cx.line(
        Msg::PluginInfoCounts,
        &[
            &cx.svc().group_names().len().to_string(),
            &cx.svc().track_names().len().to_string(),
            &cx.svc().online_uuids().len().to_string(),
        ],
    ))?;
    cx.say_markup(&cx.line(Msg::PluginInfoVerbose, &[&cx.word(state, &[])]))?;
    Ok(1)
}

fn reload(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    match cx.svc().reload() {
        Ok(()) => cx.done(
            Msg::Reloaded,
            &[
                &cx.svc().group_names().len().to_string(),
                &cx.svc().track_names().len().to_string(),
            ],
        ),
        Err(e) => cx.error(&e),
    }
}

/// A plain file name for the exports folder, with `.json` added when missing. `None` for
/// anything that could leave the folder.
pub fn export_file_name(typed: &str) -> Option<String> {
    let valid = !typed.is_empty()
        && typed.len() <= 64
        && !typed.starts_with('.')
        && typed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    valid.then(|| {
        if typed.to_ascii_lowercase().ends_with(".json") {
            typed.to_owned()
        } else {
            format!("{typed}.json")
        }
    })
}

fn exports_dir() -> PermsResult<PathBuf> {
    Ok(data_dir()?.join("exports"))
}

/// The `.json` files in the exports folder, for completion.
fn export_files() -> Vec<String> {
    let Ok(dir) = exports_dir() else {
        return Vec::new();
    };
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.to_ascii_lowercase().ends_with(".json"))
        .collect();
    names.sort();
    names
}

fn export(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let typed = cx.arg("file");
    let typed = if typed.is_empty() {
        format!("export-{}", now_ms() / 1000)
    } else {
        typed
    };
    let Some(name) = export_file_name(&typed) else {
        return cx.fail(Msg::BadFileName, &[&typed]);
    };
    let written = (|| -> PermsResult<PathBuf> {
        let bundle = cx.svc().export()?;
        let mut text = serde_json::to_string_pretty(&bundle)?;
        text.push('\n');
        let dir = exports_dir()?;
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(&name);
        atomic_write(&path, text.as_bytes())?;
        Ok(path)
    })();
    match written {
        Ok(path) => cx.done(Msg::Exported, &[&path.display().to_string()]),
        Err(e) => cx.error(&e),
    }
}

fn import(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let typed = cx.arg("file");
    let Some(name) = export_file_name(&typed) else {
        return cx.fail(Msg::BadFileName, &[&typed]);
    };
    let imported = (|| -> PermsResult<Bundle> {
        let bundle = read_bundle(&exports_dir()?.join(&name))?;
        cx.svc().import(&bundle)?;
        Ok(bundle)
    })();
    match imported {
        Ok(b) => cx.done(
            Msg::Imported,
            &[
                &b.groups.len().to_string(),
                &b.tracks.len().to_string(),
                &b.users.len().to_string(),
                &name,
            ],
        ),
        Err(e) => cx.error(&e),
    }
}

fn backup(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let keep = perms.settings.backups();
    let made = (|| -> PermsResult<(PathBuf, usize)> {
        let copy = MemoryStorage::new();
        copy.import(&cx.svc().export()?)?;
        let dir = data_dir()?.join("backups");
        let path = write_backup(&copy, &dir, now_ms() / 1000)?;
        let pruned = if keep == 0 {
            0
        } else {
            prune_backups(&dir, keep)?
        };
        Ok((path, pruned))
    })();
    match made {
        Ok((path, pruned)) => cx.done(
            Msg::BackupDone,
            &[&path.display().to_string(), &pruned.to_string()],
        ),
        Err(e) => cx.error(&e),
    }
}

/// The choices of `/perms editor`.
const EDITOR_MODES: [&str; 2] = ["builtin", "luckperms"];

/// The most warning lines `applyedits` prints.
const MAX_WARNING_LINES: usize = 7;

/// Where the result of a background task goes: the console log or one player.
#[derive(Clone, Copy)]
enum Dest {
    Console,
    Player(Uuid),
}

impl Dest {
    fn of(sender: Sender) -> Self {
        match sender {
            Sender::Player(uuid) => Self::Player(uuid),
            _ => Self::Console,
        }
    }
}

/// MiniMessage markup as plain text for the log: tags are dropped, `\\<` becomes `<`.
fn plain_of(markup: &str) -> String {
    let mut out = String::with_capacity(markup.len());
    let mut chars = markup.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'<') => {
                out.push('<');
                chars.next();
            }
            '<' => {
                for t in chars.by_ref() {
                    if t == '>' {
                        break;
                    }
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Sends lines of markup to the sender from any thread. Players get them on their own
/// owner; the console gets them in the log. A player who left is not an error.
fn deliver(dest: Dest, lines: Vec<String>) {
    let owner = match dest {
        Dest::Console => Owner::Global,
        Dest::Player(uuid) => match scheduler::owner_of_entity(uuid) {
            Ok(owner) => owner,
            Err(_) => return,
        },
    };
    let sent = scheduler::run_on(owner, 0, move |_| {
        for line in &lines {
            match dest {
                Dest::Console => soulshale_plugin::info!("{}", plain_of(line)),
                Dest::Player(uuid) => Player::new(uuid).send(Text::mini(line))?,
            }
        }
        Ok(())
    });
    if let Err(e) = sent {
        soulshale_plugin::warn!("could not deliver a message: {e}");
    }
}

fn editor(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let typed = cx.arg("mode").to_ascii_lowercase();
    let mode = if typed.is_empty() {
        perms.settings.editor_default()
    } else {
        typed
    };
    match mode.as_str() {
        "builtin" => match crate::web::login_url(perms) {
            Ok(url) => cx.done(Msg::EditorLink, &[&url]),
            Err(e) => cx.fail(Msg::EditorUnavailable, &[&e.to_string()]),
        },
        "luckperms" => editor_luckperms(perms, &cx),
        other => cx.fail(Msg::EditorBadMode, &[other]),
    }
}

/// Uploads to the hosted LuckPerms editor on a background thread.
fn editor_luckperms(perms: &Perms, cx: &Cx<'_, '_>) -> Result<i32> {
    if !perms.settings.luckperms_enabled() {
        return cx.fail(Msg::EditorLpDisabled, &[]);
    }
    let bytebin_url = perms.settings.luckperms_bytebin_url();
    let editor_url = perms.settings.luckperms_editor_url();
    let data = luckperms::collect(&perms.service, registered_nodes());
    let sender = cx.inv.sender();
    let uploader = match sender {
        Sender::Player(uuid) => Uploader {
            name: Player::new(uuid)
                .name()
                .unwrap_or_else(|_| "Player".to_owned()),
            uuid: uuid_to_u128(uuid),
        },
        _ => Uploader::console(),
    };
    cx.say(
        Msg::EditorLpUploading,
        &[
            &data.groups.len().to_string(),
            &data.tracks.len().to_string(),
            &data.users.len().to_string(),
            &host_of(&bytebin_url),
        ],
    )?;
    let (lang, dest) = (cx.lang, Dest::of(sender));
    let sessions = perms.luckperms.clone();
    let started = scheduler::run_async(move || {
        let result = UreqBytebin::new(&bytebin_url).and_then(|client| {
            luckperms::upload(&client, &sessions, &editor_url, &data, &uploader, now_ms())
        });
        let lines = match result {
            Ok(done) => vec![
                render(lang, Msg::EditorLpLink, &[&done.url]),
                render(lang, Msg::EditorLpHint, &[]),
            ],
            Err(e) => vec![render(lang, Msg::EditorLpFailed, &[&e.to_string()])],
        };
        deliver(dest, lines);
    });
    match started {
        Ok(_) => Ok(1),
        Err(e) => cx.fail(Msg::EditorLpFailed, &[&e.to_string()]),
    }
}

/// The lines that tell what an application did: a summary and at most
/// [`MAX_WARNING_LINES`] warnings.
fn report_lines(lang: Lang, report: &Report) -> Vec<String> {
    let mut lines = vec![if report.is_empty() {
        render(lang, Msg::ApplyNothing, &[])
    } else {
        render(
            lang,
            Msg::ApplyDone,
            &[
                &report.holders_changed.to_string(),
                &report.nodes_set.to_string(),
                &report.nodes_removed.to_string(),
                &report.tracks_changed.to_string(),
                &report.groups_created.to_string(),
                &report.deleted.to_string(),
            ],
        )
    }];
    if !report.warnings.is_empty() {
        lines.push(render(
            lang,
            Msg::ApplyWarningHead,
            &[&report.warnings.len().to_string()],
        ));
        for warning in report.warnings.iter().take(MAX_WARNING_LINES) {
            lines.push(render(lang, Msg::ApplyWarning, &[warning]));
        }
        if report.warnings.len() > MAX_WARNING_LINES {
            let more = (report.warnings.len() - MAX_WARNING_LINES).to_string();
            lines.push(render(lang, Msg::ApplyMoreWarnings, &[&more]));
        }
    }
    lines
}

/// The message for a failed application.
fn apply_error_line(lang: Lang, error: &LpError) -> String {
    match error {
        LpError::UnknownSession => render(lang, Msg::ApplyUnknownSession, &[]),
        LpError::SessionDone => render(lang, Msg::ApplySessionDone, &[]),
        other => render(lang, Msg::ApplyFailed, &[&other.to_string()]),
    }
}

/// `/perms applyedits <code> [--force]`: downloads on a background thread, applies on the
/// global owner.
fn apply_edits(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let code = cx.arg("code");
    let flag = cx.arg("flag");
    if !flag.is_empty() && flag != "--force" {
        return cx.fail(Msg::ApplyBadFlag, &[&flag]);
    }
    if !valid_code(&code) {
        return cx.fail(Msg::ApplyBadCode, &[&code]);
    }
    let force = !flag.is_empty();
    let bytebin_url = perms.settings.luckperms_bytebin_url();
    cx.say(Msg::ApplyFetching, &[&host_of(&bytebin_url)])?;
    let (lang, dest) = (cx.lang, Dest::of(inv.sender()));
    let sessions = perms.luckperms.clone();
    let service = perms.service.clone();
    let started = scheduler::run_async(move || {
        let fetched = UreqBytebin::new(&bytebin_url)
            .and_then(|client| luckperms::fetch_saved(&client, &code));
        let doc = match fetched {
            Ok(doc) => doc,
            Err(e) => return deliver(dest, vec![apply_error_line(lang, &e)]),
        };
        // The service may notify the game, so the change itself runs on the global owner.
        let applied = scheduler::run_on(Owner::Global, 0, move |_| {
            let lines = match luckperms::apply_saved(&sessions, &service, &doc, force, now_ms()) {
                Ok(report) => report_lines(lang, &report),
                Err(e) => vec![apply_error_line(lang, &e)],
            };
            deliver(dest, lines);
            Ok(())
        });
        if let Err(e) = applied {
            deliver(
                dest,
                vec![render(lang, Msg::ApplyFailed, &[&e.to_string()])],
            );
        }
    });
    match started {
        Ok(_) => Ok(1),
        Err(e) => cx.fail(Msg::ApplyFailed, &[&e.to_string()]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_names_stay_inside_the_folder() {
        assert_eq!(export_file_name("a").as_deref(), Some("a.json"));
        assert_eq!(export_file_name("a.JSON").as_deref(), Some("a.JSON"));
        assert_eq!(
            export_file_name("backup-1_x.y").as_deref(),
            Some("backup-1_x.y.json")
        );
        for bad in [
            "",
            "..",
            ".hidden",
            "a/b",
            "a\\b",
            "C:x",
            "a b",
            &"x".repeat(65),
        ] {
            assert_eq!(export_file_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn clock_text_wraps_at_midnight() {
        assert_eq!(clock_text(0), "00:00:00");
        assert_eq!(clock_text(86_399_000), "23:59:59");
        assert_eq!(clock_text(86_400_000 + 3_661_000), "01:01:01");
    }

    #[test]
    fn markup_becomes_plain_log_text() {
        assert_eq!(
            plain_of("<green>Link: <click:open_url:'u'><aqua>u</aqua></click> \\<x>"),
            "Link: u <x>"
        );
    }

    #[test]
    fn at_most_ten_lines_are_printed() {
        let report = Report {
            nodes_set: 1,
            warnings: (0..30).map(|i| format!("w{i}")).collect(),
            ..Report::default()
        };
        let lines = report_lines(Lang::En, &report);
        assert_eq!(lines.len(), 10);
        assert!(lines[9].contains("23"));
        assert_eq!(report_lines(Lang::De, &Report::default()).len(), 1);
    }

    #[test]
    fn apply_errors_have_their_own_messages() {
        let unknown = apply_error_line(Lang::En, &LpError::UnknownSession);
        let done = apply_error_line(Lang::En, &LpError::SessionDone);
        let other = apply_error_line(Lang::En, &LpError::TooLarge);
        assert!(unknown.contains("--force") && done.contains("--force"));
        assert!(other.contains("larger"));
    }
}
