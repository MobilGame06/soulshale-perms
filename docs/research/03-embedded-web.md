# 03 - Embedded web interface in a Soulshale native plugin

Research for `soulshale-perms`: how a Rust cdylib plugin can host a small HTTP web UI safely.
Sources are the third-party plugin `LuHnd/soulshale-ui` (fetched via `gh api`, commit HEAD),
the SDK checkout `...\aacfa73` (`crates\soulshale-plugin`, `docs\`), and `LuHnd/soulshale-twitch`
and `LuHnd/soulshale-auth` manifests. Paths are relative to the SDK checkout root
`<soulshale-checkout>/` unless marked `gh:`.

## 1. What soulshale-ui does (the only plugin here with an HTTP server)

- No HTTP crate. The server is hand-written on `std::net` (`gh:LuHnd/soulshale-ui/src/pack/http.rs:9`
  `use std::net::{TcpListener, TcpStream}`). `Cargo.toml` deps: `soulshale-plugin` (git tag
  `v0.1.0-beta.34+mc26.4`), `serde_json`, `crc32fast`, `sha1_smol`, `png`. Lock file versions:
  serde_json 1.0.157, crc32fast 1.5.6, sha1_smol 1.0.1, png 0.17.16.
- `soulshale-twitch` uses `ureq = "3"` (lock: 3.6.0) for outbound HTTPS only, not a server.
- `soulshale-auth` uses `argon2 = "0.5"` and `password-hash = "0.5"` for password hashing. No web auth.
- `plugin.toml`: `threading = "concurrent"`, `sleep-safe = true`, `uses = ["network"]`, `api = "1.0"`,
  `library = "soulshale_ui"`. The `[lib] crate-type = ["cdylib"]`.
- `config.toml`: `port = 0` (off by default), `bind = "0.0.0.0"` (default is all interfaces),
  `threads = 4` (range 1..16), `max-pack-mb = 64`, `public-url` for proxies/TLS.
  The server serves only `GET|HEAD /pack-<8hex>.zip`; everything else is 404, other methods 405.
  There is no login, no token and no state-changing endpoint, so auth is not needed for it.

### Structure of the server thread (`src/pack/http.rs`)

| Part | Location | What it does |
|---|---|---|
| Constants | http.rs:17-23 | `QUEUE = 64`, `MAX_HEAD = 8192`, `READ_DEADLINE = 5 s`, `WRITE_DEADLINE = 30 s`, `SLICE = 200 ms`, `CHUNK = 16 KiB` |
| Bind | http.rs:42-47 | `TcpListener::bind("{bind}:{port}")`, then `set_nonblocking(true)` |
| Start | http.rs:50-79 | one accept thread (`hud-accept`) plus `threads` workers (`hud-http-N`), named with `thread::Builder`; they share a `sync_channel::<TcpStream>(QUEUE)` behind `Arc<Mutex<Receiver>>` |
| Accept loop | http.rs:88-111 | polls `accept()`; on `WouldBlock` it sleeps 20 ms; `try_send` to the queue, and drops the connection if the queue is full (the client retries) |
| Worker loop | http.rs:121-140 | `recv()` a stream, check the stop flag, `handle_conn` |
| Connection | http.rs:182+ | reads the head in 200 ms slices until `READ_DEADLINE`, checks `stop` between reads, refuses heads over 8 KiB |
| Join | http.rs:33-38 | `HttpHandles::join()` joins every thread |

### Lifecycle and shutdown (`src/lib.rs`)

- `load()` (lib.rs ~l.152-236) registers events, commands and permissions only; no threads.
- `enable()` (lib.rs:241) sets `stop = false`, provides services, then calls `pack::http::bind()` and
  `start()`. Thread handles go into `Threads { task, build, http }` (lib.rs, struct near l.79-84, behind a `Mutex`).
- The build runs on its own `std::thread::Builder` spawn (lib.rs:338-340), not on the game.
- A tick task `scheduler::every(Owner::Global, 0, 1, ...)` (lib.rs:376) checks the stop flag and
  shuts down by itself on error (lib.rs:382).
- `disable()` (lib.rs:410-440): `shared.stop.store(true)` (lib.rs:423), `serving = false`, cancel the
  task, then `handle.join()` for build and `http.join()` (lib.rs:436-439).
  Because every blocking call uses a short slice and checks `stop`, `join()` returns quickly.
- Services are withdrawn in the same `disable`; a rollback path (lib.rs ~l.296-300) does the same on
  partial failure.

## 2. SDK facts that constrain the design

Plugin trait (`crates/soulshale-plugin/src/lib.rs`):
- `trait Plugin` (lib.rs:142) for `threading = "serialized"`: `fn enable(&mut self, &Ctx)` (l.157),
  `fn disable(&mut self, &Ctx)` (l.162). Defaults return `Ok(())`.
- `trait ConcurrentPlugin: Send + Sync` (lib.rs:177) for `threading = "concurrent"`:
  `fn enable(&self, &Ctx)` (l.188), `fn disable(&self, &Ctx)` (l.193). State must use atomics, locks or `OwnerLocal`.
- Export: `export_plugin!(concurrent MyPlugin)` (lib.rs:207-214).
- `enable` and `disable` run on the Global owner (`docs/plugins-concepts.md`, Owners section).

Threads and game access:
- There is no main thread. A background thread may not touch the game (`docs/plugins-scheduler.md`,
  "A background task may not touch the game").
- `scheduler::run_async(f)` (scheduler.rs, after `run_on` at l.84) runs `f` on `Owner::Background`.
- `scheduler::run_on(owner, delay_ticks, f)` (scheduler.rs:84) runs `f` on an owner; choose the owner
  that owns the state (`Owner::Global` for server-wide data like the permission store; `Owner::Entity(uuid)`
  for a player; `Owner::World(handle)` for a world). `Owner` is defined in `ctx.rs:66`.
- `scheduler::every(owner, delay, period, f)` (scheduler.rs:114) returns a `TaskId`; `TaskId::cancel()` stops it.
- Rule for a web thread: never call game APIs directly. Put the change in a `Mutex`/`RwLock` store,
  then `run_on(Owner::Global, 0, ...)` to apply game-side effects (e.g. update LuckPerms-style caches,
  send messages to players through `Owner::of_entity`).
- Handler and task errors are logged; a panic disables the plugin (`docs/plugins-concepts.md`, Errors).

Limits and restrictions:
- `Cargo.toml` of the plugin must keep `[lib] crate-type = ["cdylib"]` and `panic = "unwind"`
  (the server refuses `panic = "abort"`; see all three `Cargo.toml` files).
- No `no_std`, no `forbid(unsafe_code)` is required by the SDK. The SDK's own workspace lints are
  `unsafe_op_in_unsafe_fn = "deny"`, `unwrap_used = "warn"`, `expect_used = "warn"`, `panic = "warn"`
  (`Cargo.toml` workspace `[workspace.lints]`, l.127-139). Use `Result` and avoid `unwrap` in server code.
- Adding crates is allowed. The SDK itself only depends on `soulshale-abi` and `soulshale-keys`
  (`crates/soulshale-plugin/Cargo.toml`) so plugins do not share deps with the server.
  Neither soulshale-ui nor soulshale-twitch has a restriction on crates. Keep the dependency
  tree small because the heap counts against the server's memory limit.
- Memory: "The heap counts against your process; the layer sizes it from the process's memory limit"
  (`docs/plugins-host.md:245-246`). There is no published per-plugin memory cap; there is `max-pack-mb` in soulshale-ui only.
- Threads: soulshale-ui spawns 1 accept + 4 workers + 1 build thread. Host threads get a 16 MiB stack
  (`docs/plugins-host.md:237`). No per-plugin thread cap was found in the docs.
- `uses = [...]` is shown to the admin only and not enforced (`docs/plugins.md:110`). It is documentation.
- `sleep-safe = true` (`docs/plugins.md:112`): the server may sleep with no players, which stops the plugin
  and its timers; the listener is gone while asleep. Hold the server awake with
  `soulshale_plugin::keep_awake(true)` (`crates/soulshale-plugin/src/data.rs:146`) while a session is open,
  and `keep_awake(false)` afterwards. Choose one: `sleep-safe = false` if the editor must always answer,
  or keep it `true` and accept that the editor is down while the server sleeps.
- `PluginEnable`/`PluginDisable` events exist (`event/kinds_world.rs:1345`, `1356`) if needed.

## 3. How a browser UI is served in this ecosystem

- soulshale-ui serves binary zip files and no HTML. Its response writer uses fixed status lines and headers
  (`http.rs`, `write_response`, ETag + `Cache-Control: public, max-age=31536000, immutable`, constant at http.rs:23).
- No plugin in the set embeds HTML. The standard way in Rust is `include_str!("../web/index.html")`
  (the same pattern as `load.config(include_str!("../config.toml"))` in soulshale-ui `lib.rs` load()).
  Ship `index.html`, `app.js` and `style.css` as `include_str!` / `include_bytes!` constants and serve
  them with the right `Content-Type`. Without an HTML engine, one hand-written route table is enough.
- The Soulshale browser docs (`docs/browser.md`) are about the WASM web client, not a plugin web UI. Do not reuse that.

## 4. Auth approach

- None of the three plugins has a web login. `soulshale-auth` is in-game `/register` and `/login` with argon2
  (lib.rs / store.rs) and no HTTP. Reuse the idea (hash only, no plaintext) but not the code path.
- `docs/configuration.md` line 256/260 shows the house style: admin ports (RCON, Query) bind to
  `127.0.0.1` by default and the operator must opt in to `0.0.0.0`. Use the same default.

## 5. Proposed minimal secure design for the permissions web editor (10 lines)

1. Config `[web] enabled = false`, `bind = "127.0.0.1"`, `port = 8765`; refuse `0.0.0.0` unless `allow-public = true` is also set and warn in the log.
2. Start the server only on `enable()` when enabled. Use a `std::net::TcpListener` with an accept thread and a fixed worker pool (copy soulshale-ui `http.rs`), `AtomicBool stop`, and join both in `disable()` (`stop.store(true)` then `join`).
3. `/perms editor` (console and in-game, permission `soulshale-perms.web`) creates a random 256-bit token from `getrandom`, stores only its SHA-256 hash, sets a 10-minute expiry and single use, and prints `http://127.0.0.1:8765/#<token>` to the sender only.
4. The first GET with the token creates a session cookie: `HttpOnly; SameSite=Strict; Path=/`, random 128-bit id, 30-minute idle timeout, and the token is discarded.
5. Reject any request whose `Host` header is not `127.0.0.1:<port>` or `localhost:<port>` (DNS rebinding), and any `Origin`/`Referer` that does not match on POST/PUT/DELETE (CSRF).
6. Require a custom header `X-Requested-With: perms` on every mutating request; a cross-site form cannot set it without a CORS preflight, which the server never answers.
7. JSON API under `/api/v1/`: `GET groups`, `GET users/<uuid>`, `PUT groups/<name>/perms`, `POST groups/<name>/inherit`, with a 64 KiB body limit, `Content-Type: application/json` required, and `serde_json` strict parsing.
8. Every write goes to a `Mutex<PermStore>`, then to the game thread via `scheduler::run_on(Owner::Global, 0, ...)`; never touch players from the HTTP thread (SDK rule: background may not touch the game).
9. Log every change with the session's user and the action; never log the token or the cookie.
10. Serve `index.html`, `app.js`, `style.css` as `include_str!` constants; send `Content-Security-Policy: default-src 'self'; frame-ancestors 'none'`, `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`; use `sleep-safe = false` or `keep_awake(true)` while sessions are open.

## 6. Open points / not verified

- The SDK checkout is `aacfa73`; the version the server actually runs may differ (soulshale-ui targets tag `v0.1.0-beta.34+mc26.4`).
- No per-plugin memory or thread limit documented; check `docs/plugins-host.md` and `docs/configuration.md` before shipping.
- Whether `enable()` runs on Global owner and `run_on` from HTTP worker threads is safe for a `ConcurrentPlugin` was not tested.
