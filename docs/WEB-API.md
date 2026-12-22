# Web editor API

The web editor is a small HTML page (`src/web/assets/index.html`) that talks to a JSON API served by
the plugin itself. Everything the page can do is available to scripts too.

## Security model

* The server binds to `web.bind` (default `127.0.0.1`) and never to anything else.
* `/perms editor` (console or an operator) prints a **one-time login link**
  `http://<bind>:<port>/login?token=<token>`. The token is random (32 bytes, hex), valid for
  5 minutes, usable once, and only its SHA-256 hash is kept in memory.
* A valid token is exchanged for a **session cookie** `perms_session` (random, `HttpOnly`,
  `SameSite=Strict`, `Path=/`); sessions expire after `web.session_minutes` of inactivity and die
  when the plugin restarts.
* Every request must carry a `Host` header that matches the bind address and port.
* Every request that is not `GET` must carry the header `X-Perms: 1` (a browser cannot add a custom
  header cross-origin without a CORS preflight, which the server never answers) and, if present,
  an `Origin` equal to the server's own origin.
* Bodies are limited to 1 MiB, headers to 16 KiB, a request has to arrive within 10 seconds.
* No CORS headers are ever sent. Responses carry `Cache-Control: no-store`,
  `X-Content-Type-Options: nosniff` and a `Content-Security-Policy` that only allows the page's own
  inline script and style.
* The API runs on a background thread. Every call into the service is cheap and thread safe, but
  changes that need the game (none today) must go through the scheduler.

## Conventions

* Requests with bodies use `Content-Type: application/json`. Responses are JSON with
  `{"error": "<message>"}` and an HTTP status 400 (invalid), 401 (no session), 403 (bad header),
  404 (not found), 409 (already exists or cycle), 413, 500 on failure.
* Group and track names are lower-case `[a-z0-9_-]{1,64}`. Users are addressed by UUID
  (32 hex digits, dashes allowed).
* A node is `{"key": "...", "value": true, "expiry_ms": 1700000000000, "context": {"server": "..",
  "world": "..", "gamemode": ".."}}`; `expiry_ms` and the context fields are optional.
* Times are Unix milliseconds.

## Routes

| Method and path | Body | Result |
|---|---|---|
| `GET /` | | the page (no session needed to load it; it shows a login hint) |
| `GET /login?token=` | | sets the session cookie, redirects to `/` |
| `POST /api/logout` | | ends the session |
| `GET /api/state` | | `{server, default_group, version, groups: [{name, display_name, weight, parents: [..], node_count, member_count}], tracks: [{name, groups: [..]}], online: [{uuid, name, primary_group}]}` |
| `POST /api/groups` | `{name}` | `{ok: true}` |
| `GET /api/groups/<name>` | | `{name, display_name, weight, nodes: [Node..], parents: [..]}` |
| `DELETE /api/groups/<name>` | | `{ok: true}` |
| `POST /api/groups/<name>/rename` | `{to}` | `{ok: true}` |
| `POST /api/groups/<name>/clone` | `{to}` | `{ok: true}` |
| `POST /api/groups/<name>/weight` | `{weight}` | `{ok: true}` |
| `POST /api/groups/<name>/displayname` | `{name}` (`null` clears) | `{ok: true}` |
| `GET /api/users?query=<text>&limit=<n>` | | `[{uuid, name, primary_group}]` (name prefix or UUID, default limit 50, max 200) |
| `GET /api/users/<uuid>` | | `{uuid, name, primary_group, online, nodes: [Node..], groups: [..], prefix, suffix, meta: [[k, v]..]}` |
| `POST /api/users/<uuid>/primary` | `{group}` | `{ok: true}` |
| `POST /api/users/<uuid>/promote` | `{track}` | `{moved: "to"\|"end", from, to}` |
| `POST /api/users/<uuid>/demote` | `{track}` | same |
| `POST /api/users/<uuid>/clear` | | `{ok: true}` |
| `DELETE /api/users/<uuid>` | | `{ok: true}` |
| `POST /api/holders/<kind>/<id>/nodes` | `{node: Node, mode?: "accumulate"\|"replace"\|"deny"}` (`kind` = `group` or `user`) | `{outcome: "added"\|"replaced"\|"extended"\|"unchanged"\|"denied", expiry_ms?}` |
| `POST /api/holders/<kind>/<id>/unset` | `{key, context?, temporary_only?}` | `{removed: bool}` |
| `POST /api/holders/<kind>/<id>/clear` | `{context?, keep_parents?}` | `{removed: n}` |
| `POST /api/holders/<kind>/<id>/parents` | `{group, context?, expiry_ms?, mode?}` | `{outcome: ..}` |
| `POST /api/holders/<kind>/<id>/unparent` | `{group, context?, temporary_only?}` | `{removed: bool}` |
| `GET /api/holders/<kind>/<id>/effective` | | `[{key, value, source, depth, expiry_ms?, context}]` (inheritance flattened, highest priority first) |
| `GET /api/check?kind=<k>&id=<id>&node=<node>` | | `{node, result: true\|false\|null, matched_key, source}` |
| `GET /api/tracks` | | `[{name, groups}]` |
| `POST /api/tracks` | `{name}` | `{ok: true}` |
| `DELETE /api/tracks/<name>` | | `{ok: true}` |
| `POST /api/tracks/<name>/add` | `{group, index?}` | `{ok: true}` |
| `POST /api/tracks/<name>/remove` | `{group}` | `{ok: true}` |
| `GET /api/export` | | the whole data as one JSON bundle (a download) |
| `POST /api/import` | a bundle | `{ok: true}` (replaces everything) |
| `POST /api/backup` | | `{file: "backup-<secs>.json"}` |
| `GET /api/verbose` | | `{enabled, entries: [{at_ms, uuid, node, result}]}` (does not drain) |
| `POST /api/verbose` | `{enabled, uuid?}` | `{ok: true}` |
| `POST /api/reload` | | `{ok: true}` |
