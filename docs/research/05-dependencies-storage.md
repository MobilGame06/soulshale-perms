# 05 - Dependencies and storage

Research for soulshale-perms (LuckPerms-like permission plugin, cdylib, SDK `soulshale-plugin`
tag `v0.1.0-beta.35+mc26.4.1`, toolchain 1.99.0, edition 2024).

## 1. Conventions of lobby-plugin (copy these)

- Layout: `Cargo.toml` (cdylib, one git dep on the SDK tag), `src/lib.rs` (module list,
  `#![forbid(unsafe_code)]`, `impl Plugin` with `load()`, `export_plugin!`), one module per feature
  with `register(load)`. Shared state in `state.rs` (`Mutex` fields, `lock()` that recovers poison).
- Config: `config.toml` embedded via `include_str!`; `Config` with dotted keys (`bool_or`, `float`,
  `set`, `save`); typed accessors and clamping in `settings.rs`.
- Messages: `lang.rs` with `enum Lang`, `enum Msg`, MiniMessage templates with `{0}` placeholders.
- Errors: `prelude::Result`; command failures are player messages, never panics; console gets English.
- Commands: `Command::<X>::literal(..).requires(PERM).executes(..)`, one permission node each.
- Tests: `#[cfg(test)]` modules with `#[test]`. CI gates: `cargo fmt --check`,
  `cargo clippy --locked --release -- -D warnings`, `cargo test --locked --release`.
- Release: tag `vX.Y.Z` must match `plugin.toml` version; build matrix (linux via zigbuild with
  glibc 2.28, windows msvc `+crt-static`, macOS arm64 and x86_64); zip `plugin.toml`, README,
  CHANGELOG, LICENSE and `native/<target>/` into `<name>-<ver>.soul` with `SHA256SUMS`.
- Docs: English README (Features, Requirements, Install, Commands table, Edge cases), CHANGELOG.md.

## 2. Crate check (crates.io, latest stable on 2026-12-22)

| crate | latest | build check |
|---|---|---|
| serde | 1.0.230 | ok (derive feature) |
| serde_json | 1.0.157 | ok |
| toml | 1.2.3 | ok (`toml::from_str`) |
| rusqlite (bundled) | 0.44.0 | ok on windows-msvc; linux cross needs a C cross compiler (zig in CI) |
| tiny_http | 0.12.0 | ok (windows-msvc, linux, macOS aarch64 `cargo check`) |
| sha2 | 0.11.3 | ok |
| rand | 0.10.5 | ok (not needed if getrandom is used directly) |
| getrandom | 0.4.4 | ok (`getrandom::fill`) |
| humantime | 2.4.0 | ok (`parse_duration("1h")` only tested) |

Real builds were run with the pinned toolchain (`rust-toolchain.toml` copied, rustc 1.99.0), in a
scratch crate under `%TEMP%` (deleted afterwards):

- Crate A: serde, serde_json, toml, tiny_http, sha2, rand, getrandom, humantime, with a
  `#[unsafe(no_mangle)]` export so the linker keeps the code. `cargo build --release` on
  `x86_64-pc-windows-msvc`: success, `scratch_a.dll` = **674,304 bytes** (about 0.66 MiB).
- Crate B: rusqlite 0.44 with `bundled`. `cargo build --release` on windows-msvc: success,
  `scratch_b.dll` = **1,878,528 bytes** (about 1.8 MiB), so bundled SQLite adds about 1.2 MB.
- Cross checks (`cargo check`, not linked): crate A for `x86_64-unknown-linux-gnu` and
  `aarch64-apple-darwin`: ok. Crate B for linux fails locally with
  "failed to find tool x86_64-linux-gnu-gcc" (libsqlite3-sys needs a C cross compiler). CI's
  zigbuild provides one, so this is a local-environment limit, not a crate limit. macOS for B not tried.
- Not verified: linking or loading into a real Soulshale server; whether the SDK allows spawning
  threads (needed for a tiny_http web server); the SDK's data-directory API (`uses = ["files"]`).

Recommendation for dependencies (all pure Rust except rusqlite):
- Required: `serde`, `serde_json`, `toml`, `getrandom` (tokens), `sha2` (store only token hashes).
- Web interface: `tiny_http` (blocking, fits a plugin thread), bound to `127.0.0.1` by default; keep
  it in one module (it is slow-moving). Durations: `humantime` (check `d` in a unit test) or an own
  `[0-9]+[smhdw]` parser. Skip `rand`; use `getrandom` directly.
- `rusqlite`: optional, behind a `sql` feature so the default build stays small.

## 3. Storage layout (default: JSON files)

```
plugins/soulshale-perms/
  config.toml            settings (storage mode, web bind address, default group, cache limits)
  format.json            {"format": 1}  schema version, checked on load
  groups/<name>.json     one file per group
  users/<uuid>.json      one file per player that has any data (no empty files)
  sessions.json          web-interface sessions: token SHA-256 hash, user, expiry
  audit.log              append-only, one JSON line per change (who, what, when)
  backups/<stamp>/       copies made by `/perms backup`
```

Group file:
```json
{ "name": "admin", "weight": 100, "prefix": "<red>[Admin] ",
  "suffix": "", "permissions": { "soulshale-lobby.*": true, "essentials.fly": false },
  "parents": [ { "name": "default", "expires": null } ] }
```

User file: `{ "uuid": "...", "name": "last-known name", "groups": [{"name":"vip","expires":1798000000}],
"permissions": {"..."}, "prefix": null, "suffix": null }`. Times are unix seconds. Expired entries
are dropped on load and on a periodic sweep (every 60 s), and the sweep marks the user dirty.

## 4. Storage options compared

- Per-file JSON (recommended v1): no extra dep, human-editable, a corrupt file hurts one group or user.
- One JSON file: simplest, but every change rewrites all data and one corrupt file loses everything.
- SQLite (bundled): transactions and indexes, but +1.2 MB dll and a C build step.

Plan: a `Storage` trait (`load_all`, `save_group`, `save_user`, `delete_user`, `export`, `import`);
`JsonStorage` now, `SqlStorage` behind the `sql` feature later.

### Atomic write (temp file + rename)

1. Serialize to a `Vec<u8>` first. 2. Write `<target>.tmp-<pid>-<n>` in the same directory.
3. `write_all` + `sync_all`. 4. `std::fs::rename(tmp, target)` (std replaces the target on Windows).
   On failure delete the tmp file; the old file stays. 5. Delete leftover `*.tmp-*` at startup.
6. Corrupt file on load: rename it to `<name>.corrupt-<unix>.json`, log, never overwrite it with empty data.

## 5. Caching and invalidation

- Groups: small, always in memory (`RwLock<HashMap<String, Arc<Group>>>`), loaded at start and on
  `/perms reload`. Users: loaded on join, dropped on quit when clean.
- Writes: mutate memory, set `dirty`, flush after about 1 s debounce and on unload; grant/remove
  commands may flush at once.
- Invalidation: an `AtomicU64` generation bumps on any group, parent or weight change; a player's
  resolution stores its generation and rebuilds when stale. Simplest: rebuild all online players
  on a group change (fine up to a few hundred players).

## 6. Fast per-player permission resolution

- Per online player an `Arc<EffectiveSet>`: `exact: HashMap<String, bool>` (fully resolved nodes)
  and `wildcards: HashMap<String, bool>` keyed by prefix (`soulshale-lobby.*` stored as `soulshale-lobby.`).
- Build (once per change): walk parents with BFS and a visited set (cycle guard), apply groups from
  lowest to highest weight, user's own nodes last; `false` overrides `true` at the same level.
  Cost O(G + E + N) (groups, parent edges, entries); well under a millisecond for typical servers.
- Check: one exact lookup, then for `a.b.c.d` probe `a.b.c.*`, `a.b.*`, `a.*`, `*`: d+1 hash
  lookups, about 3-5 for real nodes. The naive alternative walks every group per call, O(G * N).
- Readers clone the `Arc` under a short `RwLock` read; rebuilds build a new set and swap it in,
  so checks never wait for a rebuild and never do I/O.

## 7. Backup, export, import

- Backup (`/perms backup`): flush, then copy `groups/`, `users/`, `format.json` to
  `backups/<YYYYMMDD-HHMMSS>/` with the atomic rule; keep `backup.keep` (default 10) newest.
- Export (`/perms export`): one JSON `{"format":1,"groups":[...],"users":[...]}`, written atomically.
- Import (`/perms import <file> [--check]`): validate everything first (format, unique names, parents
  exist, no cycles, valid UUIDs), then write atomically and reload. `--check` writes nothing.

## 8. Open items

- SDK: data-dir API, whether plugins may spawn threads (tiny_http), the permission hook.
- Benchmark resolution with 500 nodes on Windows before committing.
