//! The permission nodes of the whole server, for the autocomplete of the LuckPerms editor.
//!
//! The editor suggests the `knownPermissions` of the upload. They come from three places:
//!
//! * the commands of the server's command tree, asked through the host (`server_commands`:
//!   Vanilla's `minecraft.command.<name>`, the server's and the plugins' commands);
//! * a static list of Vanilla's command nodes and of the documented `soulshale.command.*`
//!   nodes, so the autocomplete is complete even when the host call fails or a command is
//!   missing from the tree;
//! * this plugin's own nodes and those the groups use (added by [`super::collect`]).
//!
//! Only permission nodes are listed, never command names such as `minecraft:version`.
//! Permissions a plugin registers without a command are not visible to this plugin.

use soulshale_plugin::raw;

/// The standard Vanilla commands. Each is checked by `minecraft.command.<name>`.
pub const VANILLA_COMMANDS: &[&str] = &[
    "advancement",
    "attribute",
    "ban",
    "ban-ip",
    "banlist",
    "bossbar",
    "clear",
    "clone",
    "damage",
    "data",
    "datapack",
    "debug",
    "defaultgamemode",
    "deop",
    "difficulty",
    "effect",
    "enchant",
    "execute",
    "experience",
    "xp",
    "fill",
    "fillbiome",
    "forceload",
    "function",
    "gamemode",
    "gamerule",
    "give",
    "help",
    "item",
    "jfr",
    "kick",
    "kill",
    "list",
    "locate",
    "loot",
    "me",
    "msg",
    "tell",
    "w",
    "op",
    "pardon",
    "pardon-ip",
    "particle",
    "perf",
    "place",
    "playsound",
    "publish",
    "random",
    "recipe",
    "reload",
    "return",
    "ride",
    "rotate",
    "save-all",
    "save-off",
    "save-on",
    "say",
    "schedule",
    "scoreboard",
    "seed",
    "setblock",
    "setidletimeout",
    "setworldspawn",
    "spawnpoint",
    "spectate",
    "spreadplayers",
    "stop",
    "stopsound",
    "summon",
    "tag",
    "team",
    "teammsg",
    "teleport",
    "tp",
    "tellraw",
    "time",
    "title",
    "trigger",
    "version",
    "weather",
    "whitelist",
    "worldborder",
];

/// The `soulshale.command.<...>` nodes the Soulshale documentation (`commands.md`,
/// `schedule.md`) names: one per subcommand of `/soulshale` plus `/tps` and `/mspt`, and the
/// documented sub-nodes.
pub const SOULSHALE_NODES: &[&str] = &[
    "soulshale.command.version",
    "soulshale.command.status",
    "soulshale.command.tps",
    "soulshale.command.mspt",
    "soulshale.command.memory",
    "soulshale.command.chunks",
    "soulshale.command.entities",
    "soulshale.command.profile",
    "soulshale.command.lag",
    "soulshale.command.reload",
    "soulshale.command.config",
    "soulshale.command.debug",
    "soulshale.command.session",
    "soulshale.command.plugins",
    "soulshale.command.players",
    "soulshale.command.ping",
    "soulshale.command.ping.others",
    "soulshale.command.worlds",
    "soulshale.command.restart",
    "soulshale.command.backup",
    "soulshale.command.schedule",
    "soulshale.command.schedule.add",
    "soulshale.command.schedule.remove",
    "soulshale.command.schedule.run",
    "soulshale.command.schedule.skip",
    "soulshale.command.schedule.pause",
    "soulshale.command.pregen",
    "soulshale.command.tunnel",
    "soulshale.command.dump",
];

/// Vanilla's command nodes, `minecraft.command.<name>`.
pub fn vanilla_nodes() -> Vec<String> {
    VANILLA_COMMANDS
        .iter()
        .map(|name| format!("minecraft.command.{name}"))
        .collect()
}

/// The documented nodes of the Soulshale server's own commands.
pub fn soulshale_nodes() -> Vec<String> {
    SOULSHALE_NODES.iter().map(|n| (*n).to_owned()).collect()
}

/// The longest node the service accepts.
const MAX_NODE_LEN: usize = 256;

/// Whether a string can be shown as a permission node: not empty, not longer than the service
/// accepts, no whitespace, no control characters and no `:` (that would be a namespaced command
/// name, not a node).
fn is_node(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() <= MAX_NODE_LEN
        && !candidate.contains(|c: char| c.is_whitespace() || c.is_control() || c == ':')
}

/// Joins lists of nodes into one list: usable nodes only, in lower case (as the service stores
/// them), sorted, without duplicates.
pub fn merge<I>(lists: I) -> Vec<String>
where
    I: IntoIterator<Item = Vec<String>>,
{
    let mut all: Vec<String> = lists
        .into_iter()
        .flatten()
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| is_node(n))
        .collect();
    all.sort();
    all.dedup();
    all
}

/// The permission nodes of the commands in the server's command tree. Must run on the global
/// owner (the host call is `[global]`). Fails when the host refuses the call.
pub fn server_command_nodes() -> soulshale_plugin::Result<Vec<String>> {
    // `ServerCommand` holds its strings as raw `Str` values, which only the SDK may read;
    // `raw::strings` reads each one that is handed to it, so only the permission is pushed.
    raw::strings(|push| raw::commands::server_commands(&mut |command| push(&command.permission)))
}

/// Every node of the server for the autocomplete: the static lists and the commands of the
/// command tree (logged and skipped when the host cannot tell). Run on the global owner.
pub fn gather() -> Vec<String> {
    // A panic inside the host call must not stop the upload: the static list is enough.
    let asked = std::panic::catch_unwind(server_command_nodes);
    let dynamic = match asked {
        Ok(Ok(nodes)) => nodes,
        Ok(Err(error)) => {
            soulshale_plugin::warn!("could not list the server's commands: {error}");
            Vec::new()
        }
        Err(_) => {
            soulshale_plugin::warn!("listing the server's commands failed, using the static list");
            Vec::new()
        }
    };
    merge([vanilla_nodes(), soulshale_nodes(), dynamic])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_list_has_the_command_nodes() {
        let nodes = vanilla_nodes();
        for expected in [
            "minecraft.command.gamemode",
            "minecraft.command.tp",
            "minecraft.command.ban-ip",
            "minecraft.command.worldborder",
        ] {
            assert!(nodes.iter().any(|n| n == expected), "{expected}");
        }
        assert_eq!(nodes.len(), VANILLA_COMMANDS.len());
    }

    #[test]
    fn soulshale_list_has_the_documented_nodes() {
        let nodes = soulshale_nodes();
        assert!(nodes.iter().any(|n| n == "soulshale.command.tps"));
        assert!(nodes.iter().any(|n| n == "soulshale.command.ping.others"));
        assert!(nodes.iter().all(|n| n.starts_with("soulshale.command.")));
    }

    #[test]
    fn static_lists_have_no_duplicates() {
        for list in [vanilla_nodes(), soulshale_nodes()] {
            let merged = merge([list.clone()]);
            assert_eq!(merged.len(), list.len());
        }
    }

    #[test]
    fn merge_sorts_and_removes_duplicates() {
        let merged = merge([
            vec!["b.x".to_owned(), "a.y".to_owned()],
            vec!["b.x".to_owned(), " c.z ".to_owned()],
        ]);
        assert_eq!(merged, ["a.y", "b.x", "c.z"]);
    }

    #[test]
    fn merge_drops_names_and_empty_strings() {
        let merged = merge([vec![
            String::new(),
            "minecraft:version".to_owned(),
            "has space".to_owned(),
            "minecraft.command.version".to_owned(),
        ]]);
        assert_eq!(merged, ["minecraft.command.version"]);
    }
}
