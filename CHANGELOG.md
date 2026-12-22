# Changelog

All notable changes to this project are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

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
- `/perms` (alias `/sperms`) with help, search, check, verbose checks, reload, export, import,
  backup and editor commands, in English and German.
- Web editor on loopback, with one-time login links, session cookies, and a JSON API.
- JSON storage with atomic writes, quarantine of corrupt files, manual backups, export and import.
- Expiry sweep for temporary entries.
- Permission nodes `soulshale-perms.*` for every command, all defaulting to operators.
