# Changelog

All notable changes to this project are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [1.0.2] - unreleased

### Added

- Optional display name (`[display_name]`, `enabled = false` by default, `format =
  "{prefix}{name}{suffix}"`): the prefix and suffix, cleaned and coloured like in the chat line,
  are set as the player's display name with `Player::set_display_name` (death messages, kick
  messages, plugins that read it). It follows every change that affects an online player and is
  reset to the plain name when the feature is disabled or the prefix and suffix are gone.

### Fixed

- Display name: a burst of changes (a group edit with many players online, loops of parent
  changes) now schedules one update per player instead of one per change; no update is
  scheduled at all while the feature is off and no name is set. A pending update is dropped when
  the player leaves, so a rejoin is never blocked. Control characters in the format are removed
  and `\u00a7` is read as `&`.

### Changed

- Plugin-list metadata: `soulshale-plugin.toml` and the icon `assets/icon.png`.
- Built against Soulshale `0.1.0-beta.38` (was beta.35); needs beta.38 or newer.
- README: version line, display name and the Limitations about name tags and the tab list.

## [1.0.1] - 2026-12-22

### Added

- #4: `security.limit_grants` (off by default). When on, a player may only grant, change or
  remove a permission node it holds itself (wildcards included), only edit a group or user whose
  weight is below its own, only use a group below its own weight as a parent, and cannot set a
  group weight above its own. The console, command blocks and the plugin itself are never
  limited. The LuckPerms editor batch is checked as a whole, for the sender and for the player
  that opened the session, and refused atomically on the first violation; players cannot
  `/perms import`. New `Actor` (`Console`, `Player`, `System`), `PermsService::*_as` methods and
  `PermsService::acting`; the existing methods keep their behaviour (`Actor::System`).

### Fixed

- #3: the plugin declared `threading = "concurrent"` but was exported as serialized. It now
  implements `ConcurrentPlugin` and is exported with `export_plugin!(concurrent Perms)`; the
  handlers, command tree, scheduler tasks and listeners work on `&self`, and no lock is held
  across a call into the host.
- #1: corrupt group and track files are reported after startup and after `/perms reload`
  (`PermsService::take_warnings`). A reload keeps the previous in-memory version of a corrupt
  group or track and writes it back; a corrupt `default` group at first load raises a loud
  warning instead of silently becoming empty. The set-aside `.corrupt-<seconds>` file is never
  deleted.
- #2: a joining player's user file is no longer written while the permission lock is held, so a
  slow disk can no longer stall permission checks. Writes stay ordered per user; a failed write
  is reported as a warning and retried on the next change or join.
- #1 (plugin side): warnings from reading storage, including the ones met while loading and
  reloading, are logged at load. `/perms reload` no longer reports plain success when storage
  warned: it lists the counts and up to 5 warnings (escaped, "... and N more") and logs all of
  them.
- README: a security note that the nodes for setting permissions, parents, promote, import and
  editor apply allow self-granting `*` and belong to fully trusted staff only.

## [1.0.0] - 2026-12-22

### Changed

- Performance: the expiry sweep no longer reads every user file each time. An in-memory index of
  small per-user records (earliest expiry, parent groups) is built once and kept current on every
  change; the sweep loads only users that are due. Group members, group delete and rename, and
  name lookups use the index too. `/perms reload` rebuilds it, which is how hand edits of user
  files are picked up. The files on disk are unchanged.

### Added

- Groups: create, delete, rename, clone, list and show groups, with weights, display names,
  members and clearing.
- Users: show, clear, primary group, and every entry command (permissions, parents, meta,
  prefixes and suffixes) for users and groups alike.
- Inheritance by weight, cycle detection, and an implicit default group that every user inherits.
- Permissions with `true` and `false`, wildcards `a.b.*` and `*`, and negation.
- Temporary permissions, parents and meta with durations such as `1d12h`, and the modes
  `accumulate`, `replace` and `deny`.
- Contexts: `server=` applies; `world=` and `gamemode=` are stored and accepted, not applied yet.
- Tracks with `promote` and `demote`, and the commands to create, edit and list them.
- Prefixes and suffixes with weights, rendered in the chat line.
- Permission provider for every plugin and command a player runs, and a groups provider and
  placeholders (`perms` namespace) for other plugins.
- Placeholders in one namespace, `%perms_...%`: prefix, suffix, meta, context, groups, weights,
  permission checks, expiry times, tracks and prefix elements, with the names of the LuckPerms
  placeholder expansion plus a few extensions. `group` and `primary_group` (= `primary_group_name`)
  and `has_<node>` (= `has_permission_<node>`) are documented aliases. Where the two names ever
  differed, the LuckPerms semantics apply: `has_<node>` is true only for a node the player itself
  holds, with no wildcards and no inheritance (`check_permission_<node>` is the full check). There
  is no `luckperms` namespace and no `integration.luckperms_placeholders` setting; Paper scripts
  written for `%luckperms_...%` need to be renamed to `%perms_...%`.
- `/perms` (aliases `/sperms` and `/lp`) with help, search, check, verbose checks, reload, export, import,
  backup and editor commands, in English and German.
- LuckPerms editor bridge: `/perms editor` uploads the groups, tracks, online players and the
  permission nodes of the server to the hosted LuckPerms editor and prints its link.
- `/perms applyedits <code> [--force]` applies the changes saved in the LuckPerms editor as a
  per-holder diff, with warnings for anything that cannot be applied.
- Autocomplete for the LuckPerms editor from the server's command tree, Vanilla's and this
  plugin's command nodes, and the nodes that groups hold.
- JSON storage with atomic writes, quarantine of corrupt files, manual backups, export and import.
- Expiry sweep for temporary entries.
- `docs/PLACEHOLDERS.md`: every placeholder of the `perms` namespace, with
  parameters, return values, edge cases and examples; the README links to it.
- Permission nodes `soulshale-perms.*` for every command, all defaulting to operators.
