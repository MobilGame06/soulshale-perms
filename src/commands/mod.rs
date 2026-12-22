//! The `/perms` command (alias `/sperms`).
//!
//! # Permission nodes
//!
//! Every command needs `soulshale-perms.command` (the root) and the node of its own subcommand.
//! The console always passes. The host does no wildcard expansion, but this plugin's provider
//! does, so `soulshale-perms.*` grants everything and `soulshale-perms.user.*` every user command.
//! All nodes default to operators only.
//!
//! * `soulshale-perms.command`
//! * User commands, `soulshale-perms.user.<...>`: `info`, `promote`, `demote`, `clear`,
//!   `showtracks`, `primarygroup.set`, `permission.{set,unset,settemp,unsettemp,check,info}`,
//!   `parent.{add,set,remove,addtemp,removetemp,info}` (also used by the alias `group`),
//!   `meta.{set,unset,settemp,info}`, `prefix.{add,set,remove}`, `suffix.{add,set,remove}`.
//! * Group commands, `soulshale-perms.group.<...>`: `create`, `delete`, `list`, `info`,
//!   `setweight`, `setdisplayname`, `clear`, `rename`, `clone`, `listmembers`, plus the same
//!   `permission.*`, `parent.*`, `meta.*`, `prefix.*` and `suffix.*` nodes as for users.
//! * Track commands, `soulshale-perms.track.<...>`: `create`, `delete`, `list`, `info`,
//!   `append`, `insert`, `remove`.
//! * General commands: `soulshale-perms.{search,check,verbose,info,reload,export,import,backup,
//!   editor,applyedits}`. `help` needs only the root node.

mod args;
mod general;
mod group;
mod holder;
mod meta;
mod parse;
mod track;
mod user;

use soulshale_plugin::Invocation;
use soulshale_plugin::prelude::*;

use self::args::{Cx, perm_node, registered_nodes};
use crate::lang::Msg;
use crate::state::Perms;

/// The root node every `/perms` command needs.
const ROOT: &str = "soulshale-perms.command";

/// Help lines: usage, English text, German text.
const HELP: &[(&str, &str, &str)] = &[
    ("/perms help [page]", "Shows this help", "Zeigt diese Hilfe"),
    (
        "/perms info",
        "Version, storage and counts",
        "Version, Speicher und Anzahlen",
    ),
    (
        "/perms user <name> info",
        "Shows a user",
        "Zeigt einen Spieler",
    ),
    (
        "/perms user <name> permission set <node> [true|false] [context]",
        "Sets a permission",
        "Setzt eine Berechtigung",
    ),
    (
        "/perms user <name> permission settemp <node> <true|false> <duration> [mode] [context]",
        "Sets a temporary permission",
        "Setzt eine temporäre Berechtigung",
    ),
    (
        "/perms user <name> permission unset|unsettemp|check|info",
        "Removes, checks or lists permissions",
        "Entfernt, prüft oder listet Berechtigungen",
    ),
    (
        "/perms user <name> parent add|set|remove|addtemp|removetemp|info <group>",
        "Manages the groups of a user",
        "Verwaltet die Gruppen eines Spielers",
    ),
    (
        "/perms user <name> promote|demote <track>",
        "Moves a user along a track",
        "Bewegt einen Spieler auf einer Stufenleiter",
    ),
    (
        "/perms user <name> primarygroup set <group>",
        "Sets the primary group",
        "Setzt die Primärgruppe",
    ),
    (
        "/perms user <name> meta set|unset|settemp|info",
        "Manages meta values",
        "Verwaltet Meta-Werte",
    ),
    (
        "/perms user <name> prefix|suffix add|set|remove <weight> <text>",
        "Manages prefixes and suffixes",
        "Verwaltet Präfixe und Suffixe",
    ),
    (
        "/perms user <name> clear|showtracks",
        "Resets a user or shows its tracks",
        "Setzt einen Spieler zurück oder zeigt seine Stufenleitern",
    ),
    (
        "/perms creategroup|deletegroup <name>",
        "Creates or deletes a group",
        "Erstellt oder löscht eine Gruppe",
    ),
    (
        "/perms listgroups",
        "Lists all groups",
        "Listet alle Gruppen",
    ),
    (
        "/perms group <name> info|listmembers|clear",
        "Shows, lists the members of or clears a group",
        "Zeigt eine Gruppe, listet ihre Mitglieder oder leert sie",
    ),
    (
        "/perms group <name> permission|parent|meta|prefix|suffix ...",
        "Same as for users",
        "Wie bei Spielern",
    ),
    (
        "/perms group <name> setweight <n>",
        "Sets the weight",
        "Setzt das Gewicht",
    ),
    (
        "/perms group <name> setdisplayname <name>",
        "Sets the display name",
        "Setzt den Anzeigenamen",
    ),
    (
        "/perms group <name> rename|clone <new>",
        "Renames or copies a group",
        "Benennt eine Gruppe um oder kopiert sie",
    ),
    (
        "/perms createtrack|deletetrack <name>",
        "Creates or deletes a track",
        "Erstellt oder löscht eine Stufenleiter",
    ),
    (
        "/perms listtracks",
        "Lists all tracks",
        "Listet alle Stufenleitern",
    ),
    (
        "/perms track <name> info|append|insert|remove",
        "Edits a track",
        "Bearbeitet eine Stufenleiter",
    ),
    (
        "/perms search <permission>",
        "Finds players that hold a permission",
        "Findet Spieler mit einer Berechtigung",
    ),
    (
        "/perms check <name> <permission>",
        "Explains a permission check",
        "Erklärt eine Berechtigungsprüfung",
    ),
    (
        "/perms verbose on [name]|off|paste",
        "Records and shows permission checks",
        "Zeichnet Berechtigungsprüfungen auf und zeigt sie",
    ),
    (
        "/perms reload",
        "Reloads groups and tracks from storage",
        "Lädt Gruppen und Stufenleitern neu",
    ),
    (
        "/perms export [file]",
        "Writes all data to the exports folder",
        "Schreibt alle Daten in den Ordner exports",
    ),
    (
        "/perms import <file>",
        "Replaces all data with an export",
        "Ersetzt alle Daten durch einen Export",
    ),
    (
        "/perms backup",
        "Writes a backup now",
        "Schreibt jetzt ein Backup",
    ),
    (
        "/perms editor [builtin|luckperms]",
        "Opens the built-in web editor or uploads to the LuckPerms editor",
        "Öffnet den eingebauten Web-Editor oder lädt in den LuckPerms-Editor hoch",
    ),
    (
        "/perms applyedits <code> [--force]",
        "Applies the changes saved in the LuckPerms editor",
        "Übernimmt die im LuckPerms-Editor gespeicherten Änderungen",
    ),
];

/// Lines per help page.
const HELP_PAGE: usize = 8;

/// The number of help pages.
fn help_pages() -> usize {
    HELP.len().div_ceil(HELP_PAGE)
}

fn help(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let pages = help_pages();
    let typed = inv.int("page").unwrap_or(1);
    let page = usize::try_from(typed).unwrap_or(1).clamp(1, pages);
    cx.say_markup(&cx.line(Msg::HelpHeader, &[&page.to_string(), &pages.to_string()]))?;
    for (usage, en, de) in HELP.iter().skip((page - 1) * HELP_PAGE).take(HELP_PAGE) {
        let about = match cx.lang {
            crate::lang::Lang::En => en,
            crate::lang::Lang::De => de,
        };
        cx.say_markup(&cx.line(Msg::HelpLine, &[usage, about]))?;
    }
    Ok(1)
}

/// The whole tree under a root literal.
fn root(name: &str) -> Command<Perms> {
    let mut command = Command::<Perms>::literal(name)
        .requires(&perm_node("command"))
        .executes(|perms, _, inv| help(perms, inv))
        .then(
            Command::<Perms>::literal("help")
                .then(
                    Command::<Perms>::argument(
                        "page",
                        ArgType::Integer {
                            min: Some(1),
                            max: None,
                        },
                    )
                    .executes(|perms, _, inv| help(perms, inv)),
                )
                .executes(|perms, _, inv| help(perms, inv)),
        )
        .then(user::tree())
        .then(group::tree())
        .then(track::tree());
    for child in group::top_level()
        .into_iter()
        .chain(track::top_level())
        .chain(general::trees())
    {
        command = command.then(child);
    }
    command
}

/// Registers the permission nodes and the commands `/perms` and `/sperms`.
pub fn register(load: &mut Load<Perms>) -> Result<()> {
    let commands = [root("perms"), root("sperms")];
    debug_assert!(registered_nodes().iter().any(|n| n == ROOT));
    for node in registered_nodes() {
        load.permission(&node, PermissionDefault::Op)?;
    }
    for command in commands {
        load.command(command)?;
    }
    soulshale_plugin::info!(
        "registered /perms with {} permission nodes",
        registered_nodes().len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::{Lang, render};

    #[test]
    fn help_pages_cover_every_line() {
        assert!(help_pages() * HELP_PAGE >= HELP.len());
        assert!((help_pages() - 1) * HELP_PAGE < HELP.len());
    }

    #[test]
    fn help_lines_render_in_both_languages() {
        for lang in [Lang::En, Lang::De] {
            for (usage, en, de) in HELP {
                assert!(!usage.is_empty() && !en.is_empty() && !de.is_empty());
                let line = render(lang, Msg::HelpLine, &[usage, en]);
                assert!(line.contains("\\<name>") || !usage.contains('<') || line.contains("\\<"));
            }
        }
    }

    #[test]
    fn root_registers_the_expected_nodes() {
        let _ = root("perms");
        let nodes = registered_nodes();
        for expected in [
            ROOT,
            "soulshale-perms.user.info",
            "soulshale-perms.user.permission.set",
            "soulshale-perms.user.permission.unset",
            "soulshale-perms.user.permission.settemp",
            "soulshale-perms.user.parent.add",
            "soulshale-perms.group.create",
            "soulshale-perms.track.append",
            "soulshale-perms.verbose",
            "soulshale-perms.editor",
            "soulshale-perms.applyedits",
        ] {
            assert!(nodes.iter().any(|n| n == expected), "{expected}");
        }
    }
}
