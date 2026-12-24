# Soulshale Perms

A LuckPerms-style permissions plugin for a [Soulshale](https://soulshale.org) server. It is a
native Soulshale plugin written in Rust. Groups, users, inheritance, temporary permissions and
ranks, prefixes and suffixes, a `/perms` command tree (in game and on the console), a bridge to
the hosted LuckPerms editor, and an API for other plugins.

**Version 1.0.2**, built against Soulshale `0.1.0-beta.38` for Minecraft `26.4.1`. The plugin
needs Soulshale `0.1.0-beta.38` or newer (plugin API `1.0`; the optional display name needs
the players ABI 1.24, which beta.38 ships).

## Features

- **Groups.** Create, delete, rename, clone and list groups. Each group has a weight, an
  optional display name, permissions, parents, prefixes, suffixes and meta.
- **Users.** Every player that joins gets a user. A user has one primary group and any number of
  parent groups. The default group (`general.default_group`, `default` unless changed) is
  inherited by everybody and cannot be deleted or renamed.
- **Inheritance by weight.** A user's groups are ordered: the primary group first, then the
  others by descending weight. Cycles between groups are refused. A permission set on a heavier
  group wins over the same permission on a lighter one.
- **Permissions.** `true` or `false` per node, wildcards `a.b.*` and `*`, and negation
  (`false` denies a node, also when a parent grants it). The most specific matching node wins.
- **Temporary permissions, parents and meta.** Any node, parent or meta entry can expire after a
  duration such as `30m`, `1d12h` or `2w`. Three modes decide what happens when a temporary
  entry already exists: `accumulate`, `replace` and `deny`.
- **Contexts.** Nodes can be limited with `server=<name>`. `world=` and `gamemode=` are stored
  and shown, but not applied yet (see Limitations).
- **Tracks.** An ordered ladder of groups. `promote` and `demote` move a user one step along it.
- **Prefixes, suffixes and meta.** Each prefix or suffix has a weight; the highest weight wins
  (no stacking). Key-value meta is available to other plugins and placeholders.
- **Chat.** Players with a prefix or suffix get it around their name in the chat line.
- **Display name (optional).** With `display_name.enabled` the prefix and suffix are also part of
  the player's display name (death messages, kick messages, plugins that read it).
- **LuckPerms editor.** `/perms editor` uploads the permission data to the hosted LuckPerms
  editor and prints its link. `/perms applyedits <code>` brings the saved changes back. See
  [The LuckPerms editor](#the-luckperms-editor).
- **API for other plugins.** A groups provider (primary group, groups, prefix, suffix, meta) and
  placeholders under the `perms` namespace.
- **Storage.** One JSON file per group, track and user, written atomically. Corrupt files are
  set aside, never overwritten. Manual backups, export and import.

## Installation

1. Download `soulshale-perms-<version>.soul` from the releases and put it as it is into the
   server's `plugins/` folder. Check it against `SHA256SUMS`.
2. Start the server once. The folder `plugins/soulshale-perms/` is created with `config.toml`
   (the defaults shown in [Configuration](#configuration)) and the data folders.
3. Operators get every `/perms` node by default. Other players need the nodes granted to them
   through the plugin (see the quick start).

The plugin answers permission checks for every plugin and every command a player runs. Only one
permission provider can be active on a server; see Limitations.

## Quick start

Create a group and give it permissions, a weight and a prefix:

```
/perms creategroup admin
/perms group admin permission set essentials.fly true
/perms group admin permission set worldedit.* true
/perms group admin setweight 100
/perms group admin prefix add 100 &c[Admin] &f
```

Put a player into the group, and give a temporary membership of another group:

```
/perms creategroup vip
/perms user Steve parent add admin
/perms user Steve parent addtemp vip 1d12h
```

Give a permission only on the server named by `general.server` (`global` by default), for one day:

```
/perms user Steve permission settemp essentials.fly true 1d replace server=global
```

Create a track and promote a player along it:

```
/perms createtrack staff
/perms track staff append member
/perms track staff append mod
/perms track staff append admin
/perms user Steve promote staff
```

Check what a player has:

```
/perms user Steve info
/perms check Steve essentials.fly
```

## Commands

`/perms` has the aliases `/sperms` and `/lp`. `/perms help [page]` lists the commands in game. Names of
groups and tracks are lower case (`a-z`, `0-9`, `_`, `-`, up to 64 characters). A user is named
by player name or UUID. The console can run every command.

Optional `[context]` is one or more of `server=<name>`, `world=<name>`, `gamemode=<name>`, each
at most once. `<duration>` is a number with the units `s`, `m`, `h`, `d`, `w`, combined if needed
(`30m`, `1d12h`, `1h30m5s`). `[mode]` is `accumulate`, `replace` or `deny`.

### General

| Command | What |
|---|---|
| `/perms help [page]` | the command list |
| `/perms info` | version, data folder, counts, verbose state |
| `/perms search <permission>` | users that hold this exact node |
| `/perms check <user> <permission> [context]` | explains how a check is decided |
| `/perms verbose on [user]`, `off`, `paste` | records live permission checks (all or one user) and shows them |
| `/perms reload` | reads groups and tracks from storage again; when storage reported problems (for example unreadable files) the reply says so and lists up to 5 warnings, all of them are in the server log |
| `/perms export [file]` | writes all data to `exports/<file>.json` |
| `/perms import <file>` | replaces all data with `exports/<file>.json` |
| `/perms backup` | writes `backups/backup-<unix seconds>.json` now |
| `/perms editor` | uploads the permission data to the LuckPerms editor and prints its link (see below) |
| `/perms applyedits <code> [--force]` | applies the changes saved in the LuckPerms editor (see below) |

### Groups

| Command | What |
|---|---|
| `/perms creategroup <name>` | creates a group |
| `/perms deletegroup <name>` | deletes a group and its references (not the default group) |
| `/perms listgroups` | lists the groups with their weights |
| `/perms group <name> info` | parents, display name, weight, member count |
| `/perms group <name> listmembers` | users whose primary group or parent is this group |
| `/perms group <name> clear` | removes all entries of the group |
| `/perms group <name> setweight <weight>` | sets the weight (`0` removes it) |
| `/perms group <name> setdisplayname <name>` | sets the display name (`none` or `clear` removes it) |
| `/perms group <name> rename <new>` | renames the group and updates every reference |
| `/perms group <name> clone <new>` | copies the group with its entries |
| `/perms group <name> permission ...` | see [Permission entries](#permission-entries) |
| `/perms group <name> parent ...` | see [Parents](#parents) |
| `/perms group <name> meta ...`, `prefix ...`, `suffix ...` | see [Meta, prefixes and suffixes](#meta-prefixes-and-suffixes) |

### Users

| Command | What |
|---|---|
| `/perms user <name> info` | primary group, groups, prefix, suffix, online state |
| `/perms user <name> clear` | removes all entries and resets the primary group |
| `/perms user <name> showtracks` | the tracks and the position of the user on each |
| `/perms user <name> primarygroup set <group>` | sets the primary group |
| `/perms user <name> promote <track>` | moves the user one step up the track |
| `/perms user <name> demote <track>` | moves the user one step down the track (out of the track at the first group) |
| `/perms user <name> permission ...` | see [Permission entries](#permission-entries) |
| `/perms user <name> parent ...` (or `group ...`) | see [Parents](#parents) |
| `/perms user <name> meta ...`, `prefix ...`, `suffix ...` | see [Meta, prefixes and suffixes](#meta-prefixes-and-suffixes) |

### Tracks

| Command | What |
|---|---|
| `/perms createtrack <name>` | creates an empty track |
| `/perms deletetrack <name>` | deletes a track |
| `/perms listtracks` | lists the tracks with their groups |
| `/perms track <name> info` | the groups of the track in order |
| `/perms track <name> append <group>` | adds a group at the end |
| `/perms track <name> insert <group> <position>` | inserts a group at a position (counts from 1) |
| `/perms track <name> remove <group>` | removes a group from the track |

### Permission entries

These work the same for `user <name>` and `group <name>`.

| Command | What |
|---|---|
| `permission set <node> [true\|false] [context]` | sets a node (default `true`) |
| `permission unset <node> [context]` | removes a node |
| `permission settemp <node> <true\|false> <duration> [mode] [context]` | sets a node that expires |
| `permission unsettemp <node> [context]` | removes only the temporary entry |
| `permission check <node> [context]` | explains the check for this holder |
| `permission info` | lists the entries of the holder |

### Parents

`group` is an alias of `parent` for users.

| Command | What |
|---|---|
| `parent add <group> [context]` | adds a parent |
| `parent set <group> [context]` | makes it the only parent in that context (for users it is also the primary group) |
| `parent remove <group> [context]` | removes a parent |
| `parent addtemp <group> <duration> [mode] [context]` | adds a parent that expires |
| `parent removetemp <group> [context]` | removes only a temporary parent |
| `parent info` | lists the parents |

### Meta, prefixes and suffixes

| Command | What |
|---|---|
| `meta set <key> <value> [context]` | sets a meta value (one word, no dots in the key) |
| `meta unset <key> [context]` | removes a meta value |
| `meta settemp <key> <value> <duration> [mode] [context]` | sets a meta value that expires |
| `meta info` | lists the meta values, prefixes and suffixes |
| `prefix add <weight> <text>` | adds a prefix (the text may contain spaces and `&` colour codes) |
| `prefix set <weight> <text>` | replaces the prefix with this weight |
| `prefix remove <weight> [text]` | removes the prefix with this weight (and text, when given) |
| `suffix add\|set\|remove ...` | the same for suffixes |

## Permission nodes

Every command needs `soulshale-perms.command` and the node of its subcommand. The root node
`soulshale-perms.*` grants everything, and `soulshale-perms.user.*` every user command. All nodes
default to operators only.

| Node | Command |
|---|---|
| `soulshale-perms.command` | any `/perms` command (required for all of them; `help` needs only this) |
| `soulshale-perms.user.info`, `user.clear`, `user.showtracks`, `user.promote`, `user.demote` | the user commands of the same name |
| `soulshale-perms.user.primarygroup.set` | `user <name> primarygroup set` |
| `soulshale-perms.user.permission.{set,unset,settemp,unsettemp,check,info}` | permission entries of a user |
| `soulshale-perms.user.parent.{add,set,remove,addtemp,removetemp,info}` | parents of a user (also `group` alias) |
| `soulshale-perms.user.meta.{set,unset,settemp,info}` | meta of a user |
| `soulshale-perms.user.prefix.{add,set,remove}`, `user.suffix.{add,set,remove}` | prefixes and suffixes of a user |
| `soulshale-perms.group.create`, `group.delete`, `group.list` | `creategroup`, `deletegroup`, `listgroups` |
| `soulshale-perms.group.info`, `group.listmembers`, `group.clear` | group info, members, clear |
| `soulshale-perms.group.setweight`, `group.setdisplayname`, `group.rename`, `group.clone` | weight, display name, rename, clone |
| `soulshale-perms.group.permission.*`, `group.parent.*`, `group.meta.*`, `group.prefix.*`, `group.suffix.*` | the same entries as for users |
| `soulshale-perms.track.create`, `track.delete`, `track.list` | `createtrack`, `deletetrack`, `listtracks` |
| `soulshale-perms.track.info`, `track.append`, `track.insert`, `track.remove` | the track subcommands |
| `soulshale-perms.search`, `soulshale-perms.check` | `search`, `check` |
| `soulshale-perms.verbose` | `verbose` |
| `soulshale-perms.info`, `soulshale-perms.reload` | `info`, `reload` |
| `soulshale-perms.export`, `soulshale-perms.import`, `soulshale-perms.backup` | export, import, backup |
| `soulshale-perms.editor`, `soulshale-perms.applyedits` | `editor` (upload) and `applyedits` (apply the saved changes) |

### Security: privilege escalation

By default (`security.limit_grants = false`) anyone who may use `user permission set`,
`group permission set`, the parent commands (`user|group parent add|set|addtemp`),
`user promote`, `import` or `applyedits` can give themselves `*` and with it every permission.
Grant these nodes only to fully trusted staff, or turn the limit on.

With `security.limit_grants = true` a **player** is limited; the console, command blocks and the
plugin itself (join, the expiry sweep, other plugins using the API) never are:

1. **Only what you hold.** A player may add, change or remove a permission node, on a user or a
   group (`set`, `unset`, `settemp`, `unsettemp`, `clear`, `true` or `false`), only when it holds
   that node itself: its effective permission for exactly that node is true. `*` and wildcards
   count: `a.b.*` is held through `a.b.*`, `a.*` or `*`. Holding `a.b` does not allow granting
   `a.*`. `clear` needs every permission node it removes.
2. **Only below your weight.** A player may edit a group, or a user, only when the target's
   weight is strictly below the player's own weight. A player's weight is the highest weight of
   the groups it is in (the default group counts), a user's weight is that of its highest group,
   including inherited groups and the primary group. A target at or above your weight, and
   yourself, cannot be edited (permissions, parents, meta, prefix, suffix, weight, display name,
   rename, delete, clear, promote, demote, primary group).
3. **Parents below your weight.** A group may be added or set as a parent, made the primary group
   or promoted into only when its weight is below the player's own.
4. **No weight above your own.** A player cannot set a group weight above its own weight.
5. **Editor.** `/perms applyedits` checks the whole batch first, on a copy of the data, for the
   player that runs it and for the player that opened the editor session. One change that breaks a
   rule refuses the whole batch: nothing is applied, the first violation is named, and the code
   stays usable. `/perms import` is refused for players.

A refusal is an ordinary command error (English and German), for example
`You cannot grant a permission you do not have: <node>` or
`You cannot edit <target>: its weight (<n>) is not below yours (<m>)`.

Recommended setup:

- Turn `limit_grants` on and give every staff rank a weight (`group <name> setweight <n>`), with
  a clear order such as helper 10, moderator 50, admin 100, owner 1000. Players with no staff
  group weigh as much as the default group and can edit nobody.
- Give lower ranks only the permission nodes you want them to be able to pass on. A rank that
  holds `*` can grant everything below its weight.
- Keep the weights honest: the check compares weights, not what the groups contain, so a group
  with a low weight that holds a lot is a group any higher rank may hand out.
- Keep `import`, `reload`, `backup` and `export` to the console or to the highest rank.

## Configuration

`plugins/soulshale-perms/config.toml`, written with these defaults on the first start:

```toml
[general]
# The name of this server as a permission context (`server=<name>` on a node).
server = "global"
# The group every player is in without being a member.
default_group = "default"
# Seconds between sweeps that remove expired temporary nodes (1 to 3600).
expiry_check_seconds = 10
# Keep this many backups written by `/perms backup` (0 keeps all).
backups = 10

[provider]
# Answer permission checks for every plugin and command of the server. When false the plugin
# only manages data and offers the API.
enabled = true

[chat]
# Show prefixes and suffixes in the chat line.
enabled = true

[display_name]
# Show the prefix and suffix in the player's display name too: death messages, kick messages and
# plugins that read the display name. Name tags and the tab list ignore it. Off by default.
enabled = false
# Placeholders: {prefix}, {name}, {suffix}. `&` codes and hex colours work like in the chat
# line. A format without {name} is replaced by the default.
format = "{prefix}{name}{suffix}"

[security]
# false (default): anyone who may run a /perms command can grant any node, including `*`.
# true: a PLAYER may only grant, change or remove a permission node (wildcards included) that
# the player holds itself, may only edit a group or user whose highest group weight is below the
# player's own, may only use a group below their own weight as a parent, and cannot set a group
# weight above their own. The console and command blocks are never limited. Players cannot
# `/perms import` while this is on. A change made with the LuckPerms editor is refused as a
# whole when one change breaks a rule.
limit_grants = false

[editor]
# `/perms editor` uploads the groups, tracks and the online players with their permissions
# (and the known permission nodes of the server for the autocomplete) to the host named in
# `luckperms_bytebin_url` and prints the link of the LuckPerms editor. Anyone with the link can
# read the data. When false the command only answers that the editor is disabled.
enabled = true
# The hosted editor; the code of the upload is appended.
luckperms_editor_url = "https://luckperms.net/editor/"
# The host the data is uploaded to and downloaded from (bytebin).
luckperms_bytebin_url = "https://usercontent.luckperms.net/"
```

`config.toml` is read when the server starts. `/perms reload` rereads groups and tracks from
disk; it does not reread the config.

`general.server` is the context name used for `server=` nodes. It is lower-cased. `general.backups`
limits how many backups `/perms backup` keeps; no backup is made automatically.

The `[editor]` keys are described in [The LuckPerms editor](#the-luckperms-editor).
`security.limit_grants` is described in [Security](#security-privilege-escalation); it is off by
default, so nothing changes until you turn it on.

## The LuckPerms editor

`/perms editor` (console or a player with `soulshale-perms.editor`) uploads the permission data
to the hosted LuckPerms editor and prints its link. Open the link, edit, and save in the editor.
Then run `/perms applyedits <code>` (with the code the editor shows), which needs
`soulshale-perms.applyedits`.

### What is uploaded

- All groups and all tracks.
- The online players only, each with its permission nodes, groups and meta.
- The name and UUID of the player who started the upload (the console has its own entry).
- The name of this server (`general.server`) and the plugin version.
- The permission nodes of the server, for the editor's autocomplete (see below).

**Privacy:** the data leaves the server. It is sent to the bytebin host named in
`luckperms_bytebin_url` (by default `usercontent.luckperms.net`), and anyone with the link can
read it. Do not use `/perms editor` if the data must stay on your server.

### What is applied

`/perms applyedits <code>` downloads the saved document and compares it with the current data.
For each group, user and track it changes only the difference: nodes that were added, changed or
removed. It also creates groups that are new in the editor, and deletes users, groups and tracks
that the editor removed. Every change goes through the plugin's own checks, so a cycle between
groups or an unknown user is refused.

With `security.limit_grants` on, a player's changes are checked first and one violation refuses
the whole batch (see [Security](#security-privilege-escalation)).

Whatever cannot be applied is reported as a warning and left out. A context other than
`server=` (such as `world` or `gamemode`, or a context with several values) is not applied and
produces a warning. The command prints a summary and at most seven warnings; the rest are counted.

### Sessions

- An upload is remembered in memory only, for 24 hours. The plugin keeps the last 20 uploads.
- A code is applied once. A second `applyedits` with the same code is refused.
- A code that this server run did not create (after a restart, or an upload made elsewhere) is
  refused. `--force` applies it anyway, and it also applies a code that was applied already.

### Autocomplete in the editor

The upload includes the permission nodes of the whole server, so the editor suggests them as you
type. They come from:

- Vanilla's commands, `minecraft.command.<name>`.
- The `soulshale.command.*` nodes of this server.
- The command nodes of other plugins, read from the server's command tree.
- This plugin's own nodes, and every node that a group holds.

Limitation: a permission that a plugin registers without a command is not visible to this plugin,
and sub-command nodes of other plugins appear only when a group uses them. The suggestions cover
the commands of the server, not every permission on it.

### Configuration

The `[editor]` keys in `config.toml` set whether the command is enabled, the editor address and
the upload (bytebin) address. When `enabled` is false, `/perms editor` only says that the editor
is disabled. `/perms applyedits` does not depend on that switch.

## Data layout

All files are under `plugins/soulshale-perms/`:

| Path | Content |
|---|---|
| `config.toml` | settings |
| `format.json` | `{"format": 1}`; a different number stops the plugin from loading the data |
| `groups/<name>.json` | one file per group |
| `tracks/<name>.json` | one file per track |
| `users/<uuid>.json` | one file per player that has joined, UUID as 32 lower-case hex digits |
| `exports/<file>.json` | written by `/perms export` and read by `/perms import` |
| `backups/backup-<unix seconds>.json` | written by `/perms backup` |

Writes go to a `.tmp` file that is synced and renamed over the target, so a crash leaves the old
file in place. A file that fails to parse, or whose content does not match its name, is renamed
to `<name>.corrupt-<unix seconds>.json`, reported in the log and skipped. It is never overwritten.
Export and import validate the whole bundle first (format, names, duplicates, existing parent
groups); an invalid import changes nothing. A valid import replaces all data.

LuckPerms editor uploads are remembered in memory only (see [Sessions](#sessions)).

## How it works

- One service owns all data. It changes one holder on a copy, saves the copy, and only then
  commits it in memory. A failed save changes nothing.
- The permission provider answers each check from a per-player set that is built when the player
  joins and rebuilt whenever something that affects the player changes. A check does no file I/O.
- Temporary entries carry an absolute expiry time. A sweep every `expiry_check_seconds` removes
  expired entries and rebuilds the affected players. Until the next sweep an expired entry can
  still apply.
- A small in-memory user index (name, primary group, parent groups, earliest expiry per user)
  keeps periodic work off the disk. It is built once from the user files, by the first sweep or
  the first `members`/name lookup, and then updated on every save, delete, import and rename.
  The sweep reads only users whose earliest expiry has passed, so with many offline users it
  reads no user file at all. The index costs roughly 100 to 200 bytes per user. Joining players
  never wait for the build. Group `members`, group delete and rename, and name lookups use it
  too. `/perms search` still reads every user file: it is a manual command.
- Chat and the placeholders read the same per-player data as the permission provider.

Modes for temporary entries, when the same key and context already exist:

- `replace` (default): the new entry replaces the old one only when its expiry is later.
- `accumulate`: the new duration is added to the remaining time of the old entry.
- `deny`: the change is refused when a temporary entry exists. A permanent entry is replaced only
  by `replace` or `accumulate`.

Tracks: `promote` removes the user's group of this track, adds the next group, and makes it the
primary group. A user on no group of the track starts at the first group. At the end of the track
the user stays where they are and the command says so. `demote` goes the other way; from the
first group the user leaves the track and the primary group becomes the default group.

Wildcards: `soulshale-perms.user.*` matches `soulshale-perms.user.info` and every deeper node.
An exact node beats a wildcard, and a more specific wildcard beats `*`.

### For other plugins

Groups provider (Soulshale SDK `GroupsProvider`, service `soulshale.services` 1.0): the primary
group and the groups of a player (primary first), all group names, and the prefix, suffix and meta
of a player or a group.

Placeholders: one namespace, `perms` (`%perms_<name>%`): the names of the LuckPerms placeholder
expansion (prefix, suffix, meta, context, groups, weights, permission checks, expiry times, tracks
and prefix elements) plus a few extensions, and the aliases `group` and `primary_group`
(= `primary_group_name`) and `has_<node>` (= `has_permission_<node>`). Everything is about a
player: for an offline player or a server-wide call they are unresolved, and a missing value (no
prefix, unset meta, unknown group or track, no expiry) is empty text, not unresolved. Prefixes and
suffixes are returned as raw `&` text, cleaned like in chat. `world` and `gamemode` contexts are
not applied yet (see Limitations).

Every form, with its parameters, return value, edge cases and an example, is in
[docs/PLACEHOLDERS.md](docs/PLACEHOLDERS.md).

Placeholders are resolved by the host's placeholder service. `soulshale-placeholders` is optional:
this plugin never depends on it, and the host resolves `%perms_...%` for
whoever asks, with or without that plugin installed. Nested `{}` placeholders and formatting need
that optional plugin.

## Limitations

- **Console and command blocks bypass the provider.** Commands from the console, RCON, command
  blocks, entity selectors such as `@a`, admin packets (for example the game mode of F3) and the
  operator status shown to clients are decided by operator level and `ops.json`. The provider
  does cover every command a player runs, and it overrides the operator level in both directions:
  an operator can be denied a node, and a non-operator can be allowed one.
- **One provider per server.** The host accepts one permission provider. If another plugin
  already holds it, this plugin cannot register its provider and its load fails with an error.
  This has not been tested on a server.
- **The host does no wildcard expansion.** This plugin does it itself, for `*` and `a.b.*`.
- **World and game mode contexts are not applied.** `world=` and `gamemode=` are stored, shown
  in listings and accepted by every command, but a player's context only contains the server
  name. Nodes with a world or game mode context do not apply yet. Only `server=` is applied.
- **Name tags and tab list do not show prefixes.** The host's own name tags and tab list ignore
  the groups provider and the display name. By default prefixes and suffixes show only in the
  chat line, when `chat.enabled` is true. With `display_name.enabled = true` they are also in
  the player's display name, which the server shows in death messages and kick messages and
  which plugins that read it (for example `%player_displayname%`) show; name tags and the tab
  list still ignore it (use a tab list plugin such as soulshale-simpletablist for the tab
  list). Other plugins can read prefixes and suffixes through the groups provider and the
  placeholders.
- **The display name follows changes about one tick later.** It is updated after a change of
  the groups, prefix, suffix, parents, weight or meta of an online player, and after join,
  `/perms reload`, import and editor changes. It is reset to the plain name when the player has
  neither a prefix nor a suffix. The config is read when the plugin loads: after changing
  `display_name.enabled` or `display_name.format`, restart the server (or reload the plugin
  with `soulshale plugin reload` on a development server); names this plugin set are taken
  back on the next change of the player. A display name set by another plugin is only replaced
  while this plugin has a prefix or suffix to show, and is not restored. Stopping the plugin
  does not reset the names; they return to normal when the player leaves.
- **Expired entries can apply until the next sweep.** The default sweep runs every 10 seconds.
- **The user index trusts this plugin to be the only writer.** A user file edited by hand, or
  by another server instance on the same folder, is not noticed until `/perms reload` (which
  rebuilds the index from the files) or a restart. Until then `members`, group delete and
  rename, name lookups and the expiry sweep work from the old data. A user file that cannot be
  read when the index is built (corrupt files are set aside) is left out and reported in the
  log; it joins the index when the plugin saves it or on the next reload. `/perms search`
  reads every user file and can be slow with very many users.
- **Backups are manual.** Nothing is backed up automatically. `general.backups` limits how many
  backups are kept, and the limit is applied after each manual backup.
- **The LuckPerms editor is hosted.** `/perms editor` sends the data to the bytebin host
  outside the server, and the editor's autocomplete covers only the commands of the server, not
  every permission (see [Autocomplete in the editor](#autocomplete-in-the-editor)).
- **Not built:** SQL storage, the audit log, a permission tree view, bulk editing, a migration
  command, network sync between servers, and automatic operator grants.

## How it differs from LuckPerms

- Same ideas, different commands. Commands are `/perms` (aliases `/sperms` and `/lp`) with their own
  syntax, not LuckPerms' `/lp`.
- Storage is JSON files per group, track and user. There is no database, so there is no shared
  storage between servers.
- Contexts: only `server=` applies today. LuckPerms applies world and game mode contexts too.
- The editor is the hosted LuckPerms editor. This plugin uploads the data to it and applies the
  saved result, so the data is shared with that service (see [The LuckPerms editor](#the-luckperms-editor)).
- Name tags and the tab list are not changed by this plugin.

## Build

Rust `1.99.0` is pinned by `rust-toolchain.toml`. The build fetches the Soulshale SDK from its
git tag, so git access is needed.

Dependencies: the Soulshale SDK, `serde` and `serde_json`, and for the LuckPerms editor `ureq`
(HTTPS client), `rustls` (with the `ring` provider and the bundled web roots) and `flate2`
(gzip). The built library is about 4 MB.

```sh
cargo build --release     # target/release/soulshale_perms.dll, or libsoulshale_perms.so / .dylib
cargo test --locked --release
cargo clippy --locked --release -- -D warnings
cargo fmt --check
```

Copy `plugin.toml` and the library into `plugins/soulshale-perms/` of a test server, or pack them
as the release workflow does.

The plugin-list entry (name, description, category, icon) is in `soulshale-plugin.toml`; the
icon is `assets/icon.png`.

## Release

1. Set the same `version` in `plugin.toml` and `Cargo.toml`, and add the release to `CHANGELOG.md`.
2. Push a tag `v<version>`. The tag must match the version in `plugin.toml`.

The release workflow (`.github/workflows/release.yml`) checks the tag, runs `cargo fmt --check`,
clippy and the tests, builds the library for Linux (x86_64 and aarch64, against glibc 2.28), Windows
(x86_64) and macOS (aarch64 and x86_64), and packs `soulshale-perms-<version>.soul` with
`plugin.toml`, `README.md`, `CHANGELOG.md`, `LICENSE` and the `native/<target>/` libraries. It
publishes the package with `SHA256SUMS` on the tag. Starting the workflow by hand is a dry run that
only uploads the package as an artifact.

## License

Apache-2.0, see `LICENSE`.

This is an independent project. It is not affiliated with or endorsed by the LuckPerms project.
LuckPerms (MIT licensed) is referred to only for its feature set and for the protocol of its web
editor. No code or text is copied from it.
