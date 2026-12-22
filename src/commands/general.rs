//! The commands that are not about one user, group or track: `search`, `check`, `verbose`,
//! `info`, `reload`, `export`, `import`, `backup`, `editor` and `applyedits`.

use std::path::PathBuf;

use soulshale_plugin::Concurrent;
use soulshale_plugin::prelude::*;
use soulshale_plugin::{Invocation, Sender};

use super::args::{
    Cx, Kind, MAX_LINES, listed_nodes, now_ms, online_names, owned, parse_context, perm_node,
    permission_candidates, resolve_user, starting_with, target,
};
use super::holder::check_report;
use crate::error::{PermsError, PermsResult};
use crate::lang::{Lang, Msg, render};
use crate::luckperms::apply::Report;
use crate::luckperms::http::{UreqBytebin, host_of, valid_code};
use crate::luckperms::known;
use crate::luckperms::payload::Uploader;
use crate::luckperms::{self, LpError};
use crate::service::{VerboseEntry, format_uuid};
use crate::state::{Perms, uuid_to_u128};
use crate::storage::backup::{prune_backups, read_bundle, write_backup};
use crate::storage::json::atomic_write;
use crate::storage::memory::MemoryStorage;
use crate::storage::{Bundle, Storage};

type Handler = fn(&Perms, &Invocation<'_>) -> Result<i32>;

fn run(command: Command<Perms, Concurrent>, f: Handler) -> Command<Perms, Concurrent> {
    command.executes(move |perms, _, inv| f(perms, inv))
}

fn gated(name: &str) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::literal(name).requires(&perm_node(name))
}

/// A permission node as one greedy argument: it may hold `*`, which a word argument refuses.
fn node_argument(name: &str) -> Command<Perms, Concurrent> {
    Command::<Perms, Concurrent>::argument(name, ArgType::GreedyString)
        .suggests(|perms, _, req| Ok(permission_candidates(perms, req.remaining())))
}

/// All the general commands.
pub fn trees() -> Vec<Command<Perms, Concurrent>> {
    let user = || {
        Command::<Perms, Concurrent>::argument("user", ArgType::Word)
            .suggests(|_, _, req| Ok(starting_with(req.remaining(), online_names())))
    };
    let file = |name: &str| {
        Command::<Perms, Concurrent>::argument(name, ArgType::Word)
            .suggests(|_, _, req| Ok(starting_with(req.remaining(), export_files())))
    };
    vec![
        gated("search").then(run(node_argument("node"), search)),
        gated("check").then(user().then(run(node_argument("line"), check))),
        Command::<Perms, Concurrent>::literal("verbose")
            .requires(&perm_node("verbose"))
            .then(
                run(Command::<Perms, Concurrent>::literal("on"), verbose_on)
                    .then(run(user(), verbose_on)),
            )
            .then(run(
                Command::<Perms, Concurrent>::literal("off"),
                verbose_off,
            ))
            .then(run(
                Command::<Perms, Concurrent>::literal("paste"),
                verbose_paste,
            )),
        run(gated("info"), info),
        run(gated("reload"), reload),
        gated("export")
            .executes(|perms, _, inv| export(perms, inv))
            .then(run(
                Command::<Perms, Concurrent>::argument("file", ArgType::Word),
                export,
            )),
        gated("import").then(run(file("file"), import)),
        run(gated("backup"), backup),
        run(gated("editor"), editor),
        gated("applyedits").then(
            run(
                Command::<Perms, Concurrent>::argument("code", ArgType::Word),
                apply_edits,
            )
            .then(run(
                Command::<Perms, Concurrent>::argument("flag", ArgType::Word)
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

/// How many warnings a reload reply lists before it says "and N more".
const RELOAD_WARNING_LINES: usize = 5;
/// The longest a single warning is shown in chat (characters); the log has it in full.
const MAX_WARNING_CHARS: usize = 200;

/// A warning as one short chat line: control characters become spaces, long text is cut.
fn short_warning(warning: &str) -> String {
    let flat: String = warning
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.trim();
    if flat.chars().count() > MAX_WARNING_CHARS {
        let cut: String = flat.chars().take(MAX_WARNING_CHARS).collect();
        format!("{cut}...")
    } else {
        flat.to_owned()
    }
}

/// The reply to a reload that produced warnings: the counts and up to five warnings, each
/// escaped for MiniMessage by the message template, then "... and N more".
fn reload_warning_text(lang: Lang, groups: usize, tracks: usize, warnings: &[String]) -> String {
    let mut list = String::new();
    for warning in warnings.iter().take(RELOAD_WARNING_LINES) {
        list.push_str(&render(lang, Msg::WarningLine, &[&short_warning(warning)]));
    }
    if warnings.len() > RELOAD_WARNING_LINES {
        let more = (warnings.len() - RELOAD_WARNING_LINES).to_string();
        list.push_str(&render(lang, Msg::WarningsMore, &[&more]));
    }
    // The list is already markup; it must not be escaped a second time, so it is appended
    // after the escaped message instead of being passed as an argument.
    let head = render(
        lang,
        Msg::ReloadedWithWarnings,
        &[
            &groups.to_string(),
            &tracks.to_string(),
            &warnings.len().to_string(),
            "",
        ],
    );
    format!("{head}{list}")
}

fn reload(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    match cx.svc().reload() {
        Ok(()) => {
            let groups = cx.svc().group_names().len();
            let tracks = cx.svc().track_names().len();
            let warnings = cx.svc().take_warnings();
            if warnings.is_empty() {
                return cx.done(Msg::Reloaded, &[&groups.to_string(), &tracks.to_string()]);
            }
            for warning in &warnings {
                soulshale_plugin::warn!("reload: {warning}");
            }
            cx.say_markup(&reload_warning_text(cx.lang, groups, tracks, &warnings))?;
            Ok(1)
        }
        Err(e) => cx.error(&e),
    }
}

/// Whether Windows treats a file with this name as a device (`con.json` opens the console).
fn is_device_name(file: &str) -> bool {
    let stem = file
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.ends_with(|c: char| c.is_ascii_digit()))
}

/// A plain file name for the exports folder, with `.json` added when missing. `None` for
/// anything that could leave the folder: paths, drive letters, names that start with a dot,
/// are longer than 64 characters, hold other characters than letters, digits, `_`, `-` and `.`
/// or are device names.
pub fn export_file_name(typed: &str) -> Option<String> {
    let valid = !typed.is_empty()
        && typed.len() <= 64
        && !typed.starts_with('.')
        && !is_device_name(typed)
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
    let written = (|| -> PermsResult<(PathBuf, bool)> {
        let bundle = cx.svc().export()?;
        let mut text = serde_json::to_string_pretty(&bundle)?;
        text.push('\n');
        let dir = exports_dir()?;
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(&name);
        let existed = path.exists();
        atomic_write(&path, text.as_bytes())?;
        Ok((path, existed))
    })();
    match written {
        Ok((path, existed)) => {
            let msg = if existed {
                Msg::ExportedOverwrote
            } else {
                Msg::Exported
            };
            cx.done(msg, &[&path.display().to_string()])
        }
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

/// MiniMessage markup as plain text for the log: tags are dropped, `\<` becomes `<` and
/// `\\` a single backslash.
fn plain_of(markup: &str) -> String {
    let mut out = String::with_capacity(markup.len());
    let mut chars = markup.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if matches!(chars.peek(), Some('<' | '\\')) => {
                out.extend(chars.next());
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

/// Uploads to the hosted LuckPerms editor on a background thread.
fn editor(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    if !perms.settings.editor_enabled() {
        return cx.fail(Msg::EditorDisabled, &[]);
    }
    let bytebin_url = perms.settings.luckperms_bytebin_url();
    let editor_url = perms.settings.luckperms_editor_url();
    let data = luckperms::collect(&perms.service, listed_nodes());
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
        Msg::EditorUploading,
        &[
            &data.groups.len().to_string(),
            &data.tracks.len().to_string(),
            &data.users.len().to_string(),
            &host_of(&bytebin_url),
        ],
    )?;
    let (lang, dest) = (cx.lang, Dest::of(sender));
    let sessions = perms.luckperms.clone();
    // The server's command tree can only be read on the global owner; the upload itself then
    // goes to a background thread.
    let mut data = data;
    let started = scheduler::run_on(Owner::Global, 0, move |_| {
        data.known_permissions.extend(known::gather());
        let uploaded = scheduler::run_async(move || {
            let result = UreqBytebin::new(&bytebin_url).and_then(|client| {
                luckperms::upload(&client, &sessions, &editor_url, &data, &uploader, now_ms())
            });
            let lines = match result {
                Ok(done) => vec![
                    render(lang, Msg::EditorLink, &[&done.url]),
                    render(lang, Msg::EditorHint, &[]),
                ],
                Err(e) => vec![render(lang, Msg::EditorFailed, &[&e.to_string()])],
            };
            deliver(dest, lines);
        });
        if let Err(e) = uploaded {
            deliver(
                dest,
                vec![render(lang, Msg::EditorFailed, &[&e.to_string()])],
            );
        }
        Ok(())
    });
    match started {
        Ok(_) => Ok(1),
        Err(e) => cx.fail(Msg::EditorFailed, &[&e.to_string()]),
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

/// The lines for a failed application.
fn apply_error_lines(lang: Lang, error: &LpError) -> Vec<String> {
    match error {
        LpError::UnknownSession => vec![render(lang, Msg::ApplyUnknownSession, &[])],
        LpError::SessionDone => vec![render(lang, Msg::ApplySessionDone, &[])],
        LpError::Limit(violation) => vec![
            render(lang, Msg::ApplyRefused, &[]),
            crate::lang::violation(lang, violation),
        ],
        other => vec![render(lang, Msg::ApplyFailed, &[&other.to_string()])],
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
    let actor = cx.actor();
    let sessions = perms.luckperms.clone();
    let service = perms.service.clone();
    let started = scheduler::run_async(move || {
        let fetched = UreqBytebin::new(&bytebin_url)
            .and_then(|client| luckperms::fetch_saved(&client, &code));
        let doc = match fetched {
            Ok(doc) => doc,
            Err(e) => return deliver(dest, apply_error_lines(lang, &e)),
        };
        // The service may notify the game, so the change itself runs on the global owner.
        let applied = scheduler::run_on(Owner::Global, 0, move |_| {
            let lines =
                match luckperms::apply_saved_as(&sessions, &service, &doc, force, now_ms(), &actor)
                {
                    Ok(report) => report_lines(lang, &report),
                    Err(e) => apply_error_lines(lang, &e),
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

    fn warnings(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("warning {i}")).collect()
    }

    #[test]
    fn reload_warnings_show_counts_and_every_warning_up_to_five() {
        let out = reload_warning_text(Lang::En, 3, 1, &warnings(2));
        assert!(out.contains("3 groups and 1 tracks"), "{out}");
        assert!(out.contains("2 warning(s)"), "{out}");
        assert!(
            out.contains("warning 0") && out.contains("warning 1"),
            "{out}"
        );
        assert!(!out.contains("more"), "{out}");
        assert!(
            !out.contains("Reloaded 3 groups and 1 tracks from storage"),
            "{out}"
        );
    }

    #[test]
    fn reload_warnings_are_truncated_with_a_remainder() {
        let out = reload_warning_text(Lang::En, 1, 1, &warnings(8));
        assert!(
            out.contains("warning 4") && !out.contains("warning 5"),
            "{out}"
        );
        assert!(out.contains("... and 3 more"), "{out}");
        let exactly = reload_warning_text(Lang::De, 1, 1, &warnings(5));
        assert!(!exactly.contains("weitere"), "{exactly}");
        let de = reload_warning_text(Lang::De, 1, 1, &warnings(6));
        assert!(de.contains("... und 1 weitere"), "{de}");
    }

    #[test]
    fn reload_warnings_cannot_inject_markup() {
        let attack = vec!["<click:run_command:/op x> bad".to_owned()];
        let out = reload_warning_text(Lang::En, 1, 1, &attack);
        let at = out.find("<click:run_command").expect("kept as text");
        assert_eq!(&out[at - 1..at], "\\", "{out}");
    }

    #[test]
    fn long_or_multiline_warnings_become_one_short_line() {
        assert_eq!(short_warning("a\nb\tc"), "a b c");
        let long = "x".repeat(500);
        let short = short_warning(&long);
        assert_eq!(short.chars().count(), MAX_WARNING_CHARS + 3);
        assert!(short.ends_with("..."));
        assert_eq!(short_warning("  ok  "), "ok");
    }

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
    fn export_names_reject_traversal_devices_and_odd_text() {
        for bad in [
            "../x",
            "..\\x",
            "/etc/passwd",
            "C:\\x",
            "C:/x",
            "\\\\server\\share",
            "con",
            "CON",
            "con.json",
            "Nul.txt",
            "aux.x.json",
            "com1",
            "LPT9.json",
            "a\0b",
            "a\nb",
            "\u{e4}",
            "a:b",
            "a*b",
            "a?b",
            "a<b",
            "a|b",
            "~x",
            "%x",
            "x\u{202e}y",
        ] {
            assert_eq!(export_file_name(bad), None, "{bad:?}");
        }
        // Not devices: only the exact stems are reserved.
        for good in ["console", "com10", "com", "lpt", "auxx", "nul2", "a.con"] {
            assert!(export_file_name(good).is_some(), "{good}");
        }
        // The result is always a plain file name in one folder.
        for typed in ["a", "A.b", "x-y_z", "1.2.3"] {
            let name = export_file_name(typed).expect(typed);
            assert!(name.to_ascii_lowercase().ends_with(".json"));
            assert!(!name.contains(['/', '\\', ':']));
            assert!(std::path::Path::new(&name).components().count() == 1);
        }
        assert_eq!(
            export_file_name("a.json.json").as_deref(),
            Some("a.json.json")
        );
        assert_eq!(export_file_name(&"x".repeat(64)).map(|n| n.len()), Some(69));
    }

    #[test]
    fn log_text_unescapes_backslashes() {
        assert_eq!(plain_of("a \\\\ b \\\\\\<x>"), "a \\ b \\<x>");
        assert_eq!(plain_of("\\q"), "\\q");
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
        let unknown = apply_error_lines(Lang::En, &LpError::UnknownSession).join("\n");
        let done = apply_error_lines(Lang::En, &LpError::SessionDone).join("\n");
        let other = apply_error_lines(Lang::En, &LpError::TooLarge).join("\n");
        assert!(unknown.contains("--force") && done.contains("--force"));
        assert!(other.contains(&LpError::TooLarge.to_string()));
    }
}
