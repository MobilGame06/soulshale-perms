//! The `/perms` command (aliases `/sperms` and `/lp`).
//!
//! # Permission nodes
//!
//! Every command needs `soulshale-perms.command` (the root) and the node of its own subcommand.
//! The console always passes. The host does no wildcard expansion, but this plugin's provider
//! does, so `soulshale-perms.*` grants everything and `soulshale-perms.user.*` every user command.
//! All nodes default to operators only.
//!
//! Containers (`user`, `group`, `track`, `permission`, `parent`, `meta`, `prefix`, `suffix`,
//! `primarygroup`) need a synthetic visibility node `soulshale-perms.visible.<path>`, which the
//! provider grants to whoever may use any node below `<path>` (see
//! [`crate::resolve::effective::EffectiveSet::any_allowed_under`]). Without it the sender gets
//! neither the subcommands nor the usage of the container. The nodes default to operators.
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

use soulshale_plugin::Concurrent;
use soulshale_plugin::prelude::*;
use soulshale_plugin::{Invocation, Sender};

use self::args::{Cx, perm_node, registered_nodes};
use crate::lang::Msg;
use crate::state::Perms;

/// The root node every `/perms` command needs.
const ROOT: &str = "soulshale-perms.command";

/// One help line: usage, English text, German text and the nodes that make it usable. The line
/// is shown when the sender has any of them.
struct HelpEntry {
    usage: &'static str,
    en: &'static str,
    de: &'static str,
    nodes: &'static [&'static str],
}

/// Shorthand for the table below.
const fn entry(
    usage: &'static str,
    en: &'static str,
    de: &'static str,
    nodes: &'static [&'static str],
) -> HelpEntry {
    HelpEntry {
        usage,
        en,
        de,
        nodes,
    }
}

/// The help lines, in the order they are printed.
const HELP: &[HelpEntry] = &[
    entry(
        "/perms help [page]",
        "Shows this help",
        "Zeigt diese Hilfe",
        &[ROOT],
    ),
    entry(
        "/perms info",
        "Version, storage and counts",
        "Version, Speicher und Anzahlen",
        &["soulshale-perms.info"],
    ),
    entry(
        "/perms user <name> info",
        "Shows a user",
        "Zeigt einen Spieler",
        &["soulshale-perms.user.info"],
    ),
    entry(
        "/perms user <name> permission set <node> [true|false] [context]",
        "Sets a permission",
        "Setzt eine Berechtigung",
        &["soulshale-perms.user.permission.set"],
    ),
    entry(
        "/perms user <name> permission settemp <node> <true|false> <duration> [mode] [context]",
        "Sets a temporary permission",
        "Setzt eine temporäre Berechtigung",
        &["soulshale-perms.user.permission.settemp"],
    ),
    entry(
        "/perms user <name> permission unset|unsettemp|check|info",
        "Removes, checks or lists permissions",
        "Entfernt, prüft oder listet Berechtigungen",
        &[
            "soulshale-perms.user.permission.unset",
            "soulshale-perms.user.permission.unsettemp",
            "soulshale-perms.user.permission.check",
            "soulshale-perms.user.permission.info",
        ],
    ),
    entry(
        "/perms user <name> parent add|set|remove|addtemp|removetemp|info <group>",
        "Manages the groups of a user",
        "Verwaltet die Gruppen eines Spielers",
        &["soulshale-perms.visible.user.parent"],
    ),
    entry(
        "/perms user <name> promote|demote <track>",
        "Moves a user along a track",
        "Bewegt einen Spieler auf einer Stufenleiter",
        &[
            "soulshale-perms.user.promote",
            "soulshale-perms.user.demote",
        ],
    ),
    entry(
        "/perms user <name> primarygroup set <group>",
        "Sets the primary group",
        "Setzt die Primärgruppe",
        &["soulshale-perms.user.primarygroup.set"],
    ),
    entry(
        "/perms user <name> meta set|unset|settemp|info",
        "Manages meta values",
        "Verwaltet Meta-Werte",
        &["soulshale-perms.visible.user.meta"],
    ),
    entry(
        "/perms user <name> prefix|suffix add|set|remove <weight> <text>",
        "Manages prefixes and suffixes",
        "Verwaltet Präfixe und Suffixe",
        &[
            "soulshale-perms.visible.user.prefix",
            "soulshale-perms.visible.user.suffix",
        ],
    ),
    entry(
        "/perms user <name> clear|showtracks",
        "Resets a user or shows its tracks",
        "Setzt einen Spieler zurück oder zeigt seine Stufenleitern",
        &[
            "soulshale-perms.user.clear",
            "soulshale-perms.user.showtracks",
        ],
    ),
    entry(
        "/perms creategroup|deletegroup <name>",
        "Creates or deletes a group",
        "Erstellt oder löscht eine Gruppe",
        &[
            "soulshale-perms.group.create",
            "soulshale-perms.group.delete",
        ],
    ),
    entry(
        "/perms listgroups",
        "Lists all groups",
        "Listet alle Gruppen",
        &["soulshale-perms.group.list"],
    ),
    entry(
        "/perms group <name> info|listmembers|clear",
        "Shows, lists the members of or clears a group",
        "Zeigt eine Gruppe, listet ihre Mitglieder oder leert sie",
        &[
            "soulshale-perms.group.info",
            "soulshale-perms.group.listmembers",
            "soulshale-perms.group.clear",
        ],
    ),
    entry(
        "/perms group <name> permission|parent|meta|prefix|suffix ...",
        "Same as for users",
        "Wie bei Spielern",
        &[
            "soulshale-perms.visible.group.permission",
            "soulshale-perms.visible.group.parent",
            "soulshale-perms.visible.group.meta",
            "soulshale-perms.visible.group.prefix",
            "soulshale-perms.visible.group.suffix",
        ],
    ),
    entry(
        "/perms group <name> setweight <n>",
        "Sets the weight",
        "Setzt das Gewicht",
        &["soulshale-perms.group.setweight"],
    ),
    entry(
        "/perms group <name> setdisplayname <name>",
        "Sets the display name",
        "Setzt den Anzeigenamen",
        &["soulshale-perms.group.setdisplayname"],
    ),
    entry(
        "/perms group <name> rename|clone <new>",
        "Renames or copies a group",
        "Benennt eine Gruppe um oder kopiert sie",
        &[
            "soulshale-perms.group.rename",
            "soulshale-perms.group.clone",
        ],
    ),
    entry(
        "/perms createtrack|deletetrack <name>",
        "Creates or deletes a track",
        "Erstellt oder löscht eine Stufenleiter",
        &[
            "soulshale-perms.track.create",
            "soulshale-perms.track.delete",
        ],
    ),
    entry(
        "/perms listtracks",
        "Lists all tracks",
        "Listet alle Stufenleitern",
        &["soulshale-perms.track.list"],
    ),
    entry(
        "/perms track <name> info|append|insert|remove",
        "Edits a track",
        "Bearbeitet eine Stufenleiter",
        &[
            "soulshale-perms.track.info",
            "soulshale-perms.track.append",
            "soulshale-perms.track.insert",
            "soulshale-perms.track.remove",
        ],
    ),
    entry(
        "/perms search <permission>",
        "Finds players that hold a permission",
        "Findet Spieler mit einer Berechtigung",
        &["soulshale-perms.search"],
    ),
    entry(
        "/perms check <name> <permission>",
        "Explains a permission check",
        "Erklärt eine Berechtigungsprüfung",
        &["soulshale-perms.check"],
    ),
    entry(
        "/perms verbose on [name]|off|paste",
        "Records and shows permission checks",
        "Zeichnet Berechtigungsprüfungen auf und zeigt sie",
        &["soulshale-perms.verbose"],
    ),
    entry(
        "/perms reload",
        "Reloads groups and tracks from storage",
        "Lädt Gruppen und Stufenleitern neu",
        &["soulshale-perms.reload"],
    ),
    entry(
        "/perms export [file]",
        "Writes all data to the exports folder",
        "Schreibt alle Daten in den Ordner exports",
        &["soulshale-perms.export"],
    ),
    entry(
        "/perms import <file>",
        "Replaces all data with an export",
        "Ersetzt alle Daten durch einen Export",
        &["soulshale-perms.import"],
    ),
    entry(
        "/perms backup",
        "Writes a backup now",
        "Schreibt jetzt ein Backup",
        &["soulshale-perms.backup"],
    ),
    entry(
        "/perms editor",
        "Uploads the permissions to the LuckPerms editor and prints its link",
        "Lädt die Rechte in den LuckPerms-Editor hoch und gibt den Link aus",
        &["soulshale-perms.editor"],
    ),
    entry(
        "/perms applyedits <code> [--force]",
        "Applies the changes saved in the LuckPerms editor",
        "Übernimmt die im LuckPerms-Editor gespeicherten Änderungen",
        &["soulshale-perms.applyedits"],
    ),
];

/// Lines per help page.
const HELP_PAGE: usize = 8;

/// The help lines a sender may use: those with at least one node `has` accepts, in table order.
fn visible_help<'a>(lines: &'a [HelpEntry], has: &dyn Fn(&str) -> bool) -> Vec<&'a HelpEntry> {
    lines
        .iter()
        .filter(|line| line.nodes.iter().any(|node| has(node)))
        .collect()
}

/// The number of help pages for `count` lines (at least one).
fn help_pages(count: usize) -> usize {
    count.div_ceil(HELP_PAGE).max(1)
}

/// The lines of the page `typed` (clamped into range) and the clamped page number.
fn help_page<'a, 'b>(lines: &'b [&'a HelpEntry], typed: i64) -> (usize, &'b [&'a HelpEntry]) {
    let page = usize::try_from(typed)
        .unwrap_or(1)
        .clamp(1, help_pages(lines.len()));
    let start = ((page - 1) * HELP_PAGE).min(lines.len());
    let end = (start + HELP_PAGE).min(lines.len());
    (page, &lines[start..end])
}

/// Whether the sender may use a node. The console (and anything that is not a player) may do
/// everything; a player is asked on the server, which is what decides when it runs a command.
fn sender_has(inv: &Invocation<'_>, node: &str) -> bool {
    match inv.sender() {
        Sender::Player(uuid) => Player::new(uuid).has_permission(node).unwrap_or(false),
        _ => true,
    }
}

fn help(perms: &Perms, inv: &Invocation<'_>) -> Result<i32> {
    let cx = Cx::new(perms, inv);
    let shown = visible_help(HELP, &|node| sender_has(inv, node));
    if shown.is_empty() {
        return cx.fail(Msg::HelpNone, &[]);
    }
    let (page, lines) = help_page(&shown, inv.int("page").unwrap_or(1));
    let pages = help_pages(shown.len());
    cx.say_markup(&cx.line(Msg::HelpHeader, &[&page.to_string(), &pages.to_string()]))?;
    for line in lines {
        let about = match cx.lang {
            crate::lang::Lang::En => line.en,
            crate::lang::Lang::De => line.de,
        };
        cx.say_markup(&cx.line(Msg::HelpLine, &[line.usage, about]))?;
    }
    Ok(1)
}

/// The whole tree under a root literal.
fn root(name: &str) -> Command<Perms, Concurrent> {
    let mut command = Command::<Perms, Concurrent>::literal(name)
        .requires(&perm_node("command"))
        .executes(|perms, _, inv| help(perms, inv))
        .then(
            Command::<Perms, Concurrent>::literal("help")
                .then(
                    Command::<Perms, Concurrent>::argument(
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

/// Registers the permission nodes and the commands `/perms`, `/sperms` and `/lp`.
pub fn register(load: &mut Load<Perms, Concurrent>) -> Result<()> {
    let commands = [root("perms"), root("sperms"), root("lp")];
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
    use std::collections::BTreeSet;

    use super::args::is_visible_node;
    use super::*;
    use crate::lang::{Lang, render};

    /// A path of the tree that ends in a handler and the nodes it needs on the way (the root
    /// node is implied). Kept next to the registration because the SDK does not expose the
    /// structure of a command; `executable_paths_match_the_registered_nodes` keeps it honest.
    type Path = (String, Vec<String>);

    fn node(suffix: &str) -> String {
        format!("soulshale-perms.{suffix}")
    }

    fn vis(path: &str) -> String {
        format!("soulshale-perms.visible.{path}")
    }

    /// The paths shared by users and groups.
    fn holder_paths(area: &str) -> Vec<Path> {
        let mut paths = Vec::new();
        let groups: [(&str, &[&str]); 3] = [
            (
                "permission",
                &["set", "unset", "settemp", "unsettemp", "check", "info"],
            ),
            (
                "parent",
                &["add", "set", "remove", "addtemp", "removetemp", "info"],
            ),
            ("meta", &["set", "unset", "settemp", "info"]),
        ];
        let mut containers: Vec<(&str, &[&str])> = groups.to_vec();
        containers.push(("prefix", &["add", "set", "remove"]));
        containers.push(("suffix", &["add", "set", "remove"]));
        for (container, leaves) in containers {
            for leaf in leaves {
                paths.push((
                    format!("{area} <x> {container} {leaf}"),
                    vec![
                        vis(area),
                        vis(&format!("{area}.{container}")),
                        node(&format!("{area}.{container}.{leaf}")),
                    ],
                ));
            }
        }
        paths
    }

    fn executable_paths() -> Vec<Path> {
        let mut paths: Vec<Path> = vec![
            ("perms".into(), vec![]),
            ("perms help [page]".into(), vec![]),
        ];
        for leaf in ["info", "promote", "demote", "clear", "showtracks"] {
            paths.push((
                format!("user <x> {leaf}"),
                vec![vis("user"), node(&format!("user.{leaf}"))],
            ));
        }
        paths.push((
            "user <x> primarygroup set".into(),
            vec![
                vis("user"),
                vis("user.primarygroup"),
                node("user.primarygroup.set"),
            ],
        ));
        paths.extend(holder_paths("user"));
        for leaf in [
            "info",
            "setweight",
            "setdisplayname",
            "clear",
            "rename",
            "clone",
            "listmembers",
        ] {
            paths.push((
                format!("group <x> {leaf}"),
                vec![vis("group"), node(&format!("group.{leaf}"))],
            ));
        }
        paths.extend(holder_paths("group"));
        for (name, leaf) in [
            ("creategroup", "create"),
            ("deletegroup", "delete"),
            ("listgroups", "list"),
        ] {
            paths.push((name.into(), vec![node(&format!("group.{leaf}"))]));
        }
        for leaf in ["info", "append", "insert", "remove"] {
            paths.push((
                format!("track <x> {leaf}"),
                vec![vis("track"), node(&format!("track.{leaf}"))],
            ));
        }
        for (name, leaf) in [
            ("createtrack", "create"),
            ("deletetrack", "delete"),
            ("listtracks", "list"),
        ] {
            paths.push((name.into(), vec![node(&format!("track.{leaf}"))]));
        }
        for single in [
            "search",
            "check",
            "verbose",
            "info",
            "reload",
            "export",
            "import",
            "backup",
            "editor",
            "applyedits",
        ] {
            paths.push((single.into(), vec![node(single)]));
        }
        paths
    }

    #[test]
    fn help_lines_render_in_both_languages() {
        for lang in [Lang::En, Lang::De] {
            for line in HELP {
                assert!(!line.usage.is_empty() && !line.en.is_empty() && !line.de.is_empty());
                let text = render(lang, Msg::HelpLine, &[line.usage, line.en]);
                assert!(!line.usage.contains('<') || text.contains("\\<"));
            }
        }
    }

    #[test]
    fn every_help_line_names_registered_nodes() {
        let _ = root("perms");
        let nodes = registered_nodes();
        for line in HELP {
            assert!(!line.nodes.is_empty(), "{}", line.usage);
            for needed in line.nodes {
                assert!(nodes.iter().any(|n| n == needed), "{needed}");
            }
        }
    }

    #[test]
    fn help_shows_everything_to_someone_with_every_node() {
        assert_eq!(visible_help(HELP, &|_| true).len(), HELP.len());
    }

    #[test]
    fn help_shows_nothing_without_any_node() {
        assert!(visible_help(HELP, &|_| false).is_empty());
    }

    #[test]
    fn help_keeps_only_the_lines_a_node_allows() {
        let shown = visible_help(HELP, &|n| n == "soulshale-perms.track.list");
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].usage, "/perms listtracks");
    }

    #[test]
    fn help_shows_a_line_when_any_of_its_nodes_is_allowed() {
        let shown = visible_help(HELP, &|n| n == "soulshale-perms.user.permission.info");
        assert_eq!(shown.len(), 1);
        assert!(shown[0].usage.contains("unset|unsettemp|check|info"));
        let shown = visible_help(HELP, &|n| n == "soulshale-perms.user.promote");
        assert_eq!(shown.len(), 1);
    }

    #[test]
    fn help_uses_visibility_nodes_for_whole_containers() {
        let shown = visible_help(HELP, &|n| n == "soulshale-perms.visible.group.meta");
        assert_eq!(shown.len(), 1);
        assert!(shown[0].usage.starts_with("/perms group <name> permission"));
    }

    #[test]
    fn help_hides_lines_of_other_areas() {
        let shown = visible_help(HELP, &|n| n.starts_with("soulshale-perms.track."));
        assert!(!shown.is_empty());
        assert!(shown.iter().all(|l| l.usage.contains("track")));
    }

    #[test]
    fn help_pages_are_computed_from_the_filtered_list() {
        assert_eq!(help_pages(0), 1);
        assert_eq!(help_pages(1), 1);
        assert_eq!(help_pages(HELP_PAGE), 1);
        assert_eq!(help_pages(HELP_PAGE + 1), 2);
        let all = visible_help(HELP, &|_| true);
        assert_eq!(help_pages(all.len()), HELP.len().div_ceil(HELP_PAGE));
        let few = visible_help(HELP, &|n| n.starts_with("soulshale-perms.track."));
        assert_eq!(help_pages(few.len()), 1);
    }

    #[test]
    fn help_page_clamps_and_slices() {
        let all = visible_help(HELP, &|_| true);
        let (page, lines) = help_page(&all, 1);
        assert_eq!((page, lines.len()), (1, HELP_PAGE));
        let (page, lines) = help_page(&all, 9999);
        assert_eq!(page, help_pages(all.len()));
        assert!(!lines.is_empty() && lines.len() <= HELP_PAGE);
        let (page, _) = help_page(&all, -4);
        assert_eq!(page, 1);
        let (page, lines) = help_page(&[], 3);
        assert_eq!((page, lines.len()), (1, 0));
    }

    #[test]
    fn help_pages_cover_every_line() {
        let all = visible_help(HELP, &|_| true);
        let mut seen = 0;
        for typed in 1..=i64::try_from(help_pages(all.len())).unwrap_or(1) {
            seen += help_page(&all, typed).1.len();
        }
        assert_eq!(seen, HELP.len());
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

    #[test]
    fn visibility_nodes_are_registered() {
        let _ = root("perms");
        let nodes = registered_nodes();
        for expected in [
            "soulshale-perms.visible.user",
            "soulshale-perms.visible.user.permission",
            "soulshale-perms.visible.user.parent",
            "soulshale-perms.visible.user.meta",
            "soulshale-perms.visible.user.prefix",
            "soulshale-perms.visible.user.suffix",
            "soulshale-perms.visible.user.primarygroup",
            "soulshale-perms.visible.group",
            "soulshale-perms.visible.group.permission",
            "soulshale-perms.visible.group.parent",
            "soulshale-perms.visible.group.meta",
            "soulshale-perms.visible.group.prefix",
            "soulshale-perms.visible.group.suffix",
            "soulshale-perms.visible.track",
        ] {
            assert!(nodes.iter().any(|n| n == expected), "{expected}");
        }
        assert!(nodes.iter().filter(|n| is_visible_node(n)).count() >= 14);
    }

    #[test]
    fn visibility_nodes_are_not_suggested() {
        let _ = root("perms");
        assert!(
            super::args::listed_nodes()
                .iter()
                .all(|n| !is_visible_node(n))
        );
        assert!(
            super::args::listed_nodes()
                .iter()
                .any(|n| n == "soulshale-perms.user.info")
        );
    }

    #[test]
    fn executable_paths_match_the_registered_nodes() {
        let _ = root("perms");
        // Other tests register throw-away nodes under `test.`.
        let registered: BTreeSet<String> = registered_nodes()
            .into_iter()
            .filter(|n| !n.starts_with("soulshale-perms.test."))
            .collect();
        let paths = executable_paths();
        let mut used: BTreeSet<String> = BTreeSet::new();
        used.insert(ROOT.to_owned());
        for (path, needs) in &paths {
            for need in needs {
                assert!(
                    registered.contains(need),
                    "{path} needs unregistered {need}"
                );
                used.insert(need.clone());
            }
        }
        // Every registered node guards some executable path and vice versa.
        assert_eq!(used, registered);
    }

    #[test]
    fn every_executable_path_but_help_needs_a_node_of_its_own() {
        for (path, needs) in executable_paths() {
            if path.starts_with("perms") {
                continue;
            }
            assert!(
                needs.iter().any(|n| !is_visible_node(n)),
                "{path} has no real node"
            );
        }
    }

    #[test]
    fn containers_are_gated_by_their_visibility_node() {
        for (path, needs) in executable_paths() {
            let words = path.split(' ').count();
            // `<area> <x> <container> <leaf>` needs the area and the container visibility.
            if words == 4 {
                assert_eq!(needs.len(), 3, "{path}");
                assert!(
                    is_visible_node(&needs[0]) && is_visible_node(&needs[1]),
                    "{path}"
                );
            }
        }
    }

    #[test]
    fn root_and_help_need_only_the_root_node() {
        for (path, needs) in executable_paths() {
            if path.starts_with("perms") {
                assert!(needs.is_empty(), "{path}");
            }
        }
    }
}
