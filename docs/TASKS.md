# soulshale-perms: tasks

A LuckPerms-style permission plugin for Soulshale: groups, users, inheritance, temporary
nodes, prefixes and suffixes, commands, a LuckPerms editor bridge and an API for other plugins.

This file lists exactly what is built, in which order, and how each piece is accepted.
Facts about the Soulshale SDK come from `docs/research/` (sources cited there).

## 1. What the SDK allows (design constraints)

| Fact | Consequence |
|---|---|
| One permission provider per server: `slots::permission_provider(Fn(Uuid, &str) -> Allow/Deny/Undefined)`. It answers `has_permission` of every plugin and every command a player runs, and overrides op level both ways. | We register it. It must answer from memory and never block. |
| The host does no wildcard expansion and no inheritance. | We implement `*`, negation and inheritance ourselves. |
| Console, RCON, command blocks, selectors (`@a`), admin packets and the op status shown to clients ignore the provider. | Documented limits. Operators stay in `ops.json`. |
| The groups contract (`register_groups`) is only read by plugins that ask for it. The host's chat and name tags ignore it. | We provide it for other plugins and push prefixes into scoreboard teams and the chat renderer ourselves. |
| A player can be in one scoreboard team. | One team per distinct prefix/suffix pair, chosen from the highest-weight values. |
| `grant`/`revoke` have no SDK wrapper, and the provider already covers temporary nodes. | Temporary nodes are our own data with wall-clock expiry; we do not use host grants. |
| Plugins are trusted native code, `uses = [...]` is not enforced, plugin threads must call back with `scheduler::run_on`. | An embedded HTTP server on its own threads, joined on `disable`. |
| No SDK offline-player argument type. | Player arguments are words resolved with `OfflinePlayer::find`. |

## 2. Feature scope

P0 = must for 1.0, P1 = should, P2 = later. Syntax is our own: `/perms` (aliases `/sperms` and `/lp`).

| Area | Feature | Prio |
|---|---|---|
| Groups | create, delete, rename, clone, list, info, weight, display name, list members | P0 |
| Inheritance | `parent add/remove/set/clear/info`, weights, cycle detection, `default` group | P0 |
| Permissions | `permission set/unset/check/info/clear` with true/false, wildcards `a.b.*`, `*`, negation | P0 |
| Temporary | `settemp`, `unsettemp`, `parent addtemp`, durations like `1d12h`, modes accumulate/replace/deny | P0 |
| Users | info, permission and parent commands, promote/demote, clone, clear, delete | P0 |
| Meta | prefix, suffix with weights, key-value meta, `setprefix/addprefix/removeprefix`, temp meta | P0 |
| Contexts | `server`, `world`, `gamemode` on nodes and meta | P1 |
| Tracks | create, delete, append, insert, remove, promote, demote | P1 |
| Chat | prefix/suffix in chat and name tags (teams), tab list name | P0 |
| Commands | console and in-game, tab completion, messages in en/de | P0 |
| Web editor | ~~`/perms editor` one-time link, JSON API, browser UI~~ dropped: the LuckPerms editor bridge (`/perms editor`, `/perms applyedits`) replaced it | P0 |
| Storage | JSON files, atomic writes, backup, export, import | P0 |
| Storage | SQLite backend (optional feature `sql`) | P2 |
| Provider | permission provider, groups provider, placeholders (`%perms_prefix%`, ...) | P0 |
| API | stable service for other plugins (`soulshale-perms` v1) and a typed Rust client | P1 |
| Tools | `verbose` (live check log), `tree`, `search`, `info`, audit log | P1 |
| Tools | `bulkupdate`, `migration`, `networksync` | P2 |
| Ops | optional `autoop` for the group `admin`-like flag | P2 |

Not possible and not attempted: permission checks of the console, selectors and command
blocks, choosing an op level, cross-server sync (P2, needs a database).

## 3. Architecture

Single crate `soulshale-perms` (cdylib + tests). Modules:

```
src/
  lib.rs            Plugin impl, wiring, export
  settings.rs       config.toml access
  lang.rs           messages (en, de)
  model/            pure data and logic, fully unit tested
    node.rs           Node, NodeKey, Expiry, ContextSet
    duration.rs       parse and format durations ("1d12h30m")
    holder.rs         Group, User, Track
    wildcard.rs       node matching
  resolve/          pure
    inheritance.rs    ordered parent traversal, weights, cycle check
    effective.rs      EffectiveSet: exact + wildcard maps, check(node)
    meta.rs           prefix/suffix/meta resolution
  storage/
    mod.rs            Storage trait
    json.rs           per-file JSON, atomic write, corrupt-file quarantine
    backup.rs         backup, export, import
  service.rs        PermsService: state, caches, generation counter, mutation API
  provider.rs       permission provider + groups provider + placeholders
  chat.rs           chat renderer, scoreboard teams, tab list
  expiry.rs         scheduler task that removes expired nodes
  commands/         /perms tree: user.rs group.rs track.rs general.rs args.rs
  luckperms/        editor bridge: mod.rs, payload.rs, http.rs, apply.rs, known.rs
  api.rs            service table for other plugins
```

Rules: no I/O in `model` and `resolve`; `service` is the only owner of mutable state;
provider closures read an immutable `Arc<EffectiveSet>` per player (swapped on change), so a
check never locks the file system.

## 4. Tasks

Model column: the smallest model that fits. H = Haiku (precisely specified, small, isolated),
S = Sonnet (algorithmic or integration work). I = done by the lead (interfaces, glue,
review). Every task ends with `cargo fmt`, `cargo clippy -D warnings`, `cargo test` clean.

### Phase 0: foundation (lead)
| ID | Task | Who | Done when |
|---|---|---|---|
| T0.1 | Cargo project, `plugin.toml`, `config.toml`, `lib.rs` skeleton, release workflow, license | I | builds, loads in a test server |
| T0.2 | Core types and trait signatures (`model`, `Storage`, `PermsService` API) as the contract for all later tasks | I | compiles, reviewed |

### Phase 1: pure logic (parallel agents)
| ID | Task | Who | Done when |
|---|---|---|---|
| T1.1 | `model/duration.rs`: parse/format `1d12h30m5s`, `1w`, errors, saturating, tests | H | 15+ tests |
| T1.2 | `model/wildcard.rs` + `resolve/effective.rs`: build the exact and wildcard maps, `check(node)` with most-specific-wins, negation, `*`, tests incl. performance test | S | all rules in the spec pass |
| T1.3 | `resolve/inheritance.rs`: parent order (weight, then explicit), cycle detection, default group, temp parents, contexts, tests | S | cycle and weight tests |
| T1.4 | `resolve/meta.rs`: prefix/suffix by weight, stacking off, meta key resolution, temp meta, tests | H | tests |
| T1.5 | `storage/json.rs` + `backup.rs`: per-file JSON, atomic write, quarantine of corrupt files, export/import with validation, tests in a temp dir | H | tests incl. corrupt file |
| T1.6 | `lang.rs`: all messages in en and de with `{0}` templates, a test that both languages cover every message | H | test |

### Phase 2: integration
| ID | Task | Who | Done when |
|---|---|---|---|
| T2.1 | `service.rs`: state, load/save, mutation API, generation counter, `EffectiveSet` cache per player, change notification | S | unit tests with in-memory storage |
| T2.2 | `provider.rs`: permission provider, groups provider, placeholders | I | loads, answers checks |
| T2.3 | `chat.rs`: chat renderer, team prefix/suffix sync, tab list | I | verified in the test server |
| T2.4 | `expiry.rs`: scheduler sweep, expiry on join | S | tests with a fake clock |
| T2.5 | `commands/`: the `/perms` tree with argument helpers and tab completion | S (two agents: user+group, track+general) | all P0 commands |

### Phase 3: web and API
| ID | Task | Who | Done when |
|---|---|---|---|
| T3.1 | ~~`web/`: HTTP server, token + session auth, Host/Origin checks, JSON API~~ dropped: the LuckPerms editor bridge replaced the built-in web editor | S | - |
| T3.2 | ~~`web/assets/index.html`: single-file editor UI~~ dropped: the hosted LuckPerms editor is used instead | S | - |
| T3.3 | `api.rs` + typed Rust client docs | S | example in README |

### Phase 4: quality and release
| ID | Task | Who | Done when |
|---|---|---|---|
| T4.1 | README (English): install, commands, permissions, config, LuckPerms editor, storage, API, limits | H | reviewed |
| T4.2 | Test server run: load, create group, check provider, restart persistence | I | log verified |
| T4.3 | ~~Code review pass for correctness, security of the web part~~ dropped with the web editor | S | - |
| T4.4 | Release workflow, CHANGELOG, tag (only on request) | I | dry run green |

## 5. Rules for every task

- English code, comments, messages and docs. German message variants only in `lang.rs`.
- Conventions copy `lobby-plugin`: modules with `register(load)`, `Result` from the prelude,
  `lock()` that survives poison, no `unsafe`, errors become player messages.
- Commits are written as if the repository were public: no secrets, no local paths, no
  Co-Authored-By trailer, small and described in the imperative.
- No ViaVersion-style copying: LuckPerms is only a behaviour reference; no code or text is
  copied from it.
