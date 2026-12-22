# LuckPerms Feature Inventory (spec for a Rust clone on Soulshale)

Sources: LuckPerms repository (`api/`, `common/`, `bukkit/` config and `luckperms_en.properties`). The wiki pages returned only the page title when fetched, so command syntax is taken from the lang key set (`luckperms.usage.*`) and the permission enum (`command/access/CommandPermission.java`). Items marked **(verify)** were not confirmed in source.

Conventions: `<x>` required, `[x]` optional, `a|b` choice. Base command is `/lp` (alias `/luckperms`). Priorities: P0 must, P1 should, P2 nice.

## 1. Data model

| Feature | What it does | Commands | Priority |
|---|---|---|---|
| Users | Holder keyed by UUID (username is a lookup alias). Holds nodes, parents, meta, primary group. | `/lp user <user> info` | P0 |
| Groups | Named permission holder with a weight and optional display name. Groups are created explicitly. | `/lp creategroup <name> [weight] [display-name]`, `/lp deletegroup <name>`, `/lp listgroups [page]` | P0 |
| Default group | Special group `default` that every user inherits implicitly (cannot be deleted). | `/lp group default ...` | P0 |
| Tracks | Ordered list of groups used for promotion/demotion ladders. | `/lp createtrack <name>`, `/lp deletetrack <name>`, `/lp listtracks` | P0 |
| Track editing | Append, insert, remove, clear, rename and clone track contents. | `/lp track <t> info`, `/lp track <t> append <group>`, `/lp track <t> insert <pos> <group>`, `/lp track <t> remove <group>`, `/lp track <t> clear`, `/lp track <t> rename <name>`, `/lp track <t> clone <name>` | P0 |
| Primary group | Group used for display/prefix; computed from parents by weight or set explicitly. Config key `primary-group-calculation`. | `/lp user <user> switchprimarygroup <group>` | P0 |
| User clone | Copies all nodes/parents from one user to another. | `/lp user <user> clone <target-user>` | P2 |
| Group clone/rename | Copy or rename a group. | `/lp group <g> clone <name>`, `/lp group <g> rename <name>` | P1 |
| User/group delete | Users are not deleted; their data is removed with `clear`. Groups are deleted with `deletegroup`. | `/lp user <user> clear [context]` | P1 |

## 2. Permission nodes

| Feature | What it does | Commands | Priority |
|---|---|---|---|
| Set node (true/false) | Grants (`true`) or explicitly denies (`false`) a node. Denial overrides lower-priority grants. | `/lp user <user> permission set <node> [true\|false] [context...]`, `/lp group <g> permission set <node> [true\|false] [context...]` | P0 |
| Unset node | Removes a node entry. | `/lp user <user> permission unset <node> [context...]` | P0 |
| Check | Shows the effective value of a node for a holder, with the source. | `/lp user <user> permission check <node> [context...]` | P0 |
| Info | Lists nodes on a holder, paginated and sortable. | `/lp user <user> permission info [page] [sort-mode]` | P0 |
| Clear | Removes all nodes (optionally filtered by context). | `/lp user <user> permission clear [context...]` | P0 |
| Wildcards | `a.*` matches all nodes under `a.`. Config `apply-wildcards`. Negated wildcards (`-a.*`) supported. | (use in `permission set`) | P0 |
| Shorthand | Expands `a.b.c` style nodes such as `essentials.fly` into parent-style matches. Config `apply-shorthand`. | (config) | P1 |
| Regex nodes | Nodes prefixed `r=` are regex matched against the permission checked. Config `apply-regex`. | `/lp user <user> permission set r=<regex> true` (verify syntax) | P1 |
| Child permissions | Bukkit child-permission support. Config `apply-bukkit-child-permissions`. | (config) | P2 |
| Permission defaults | Plugin-declared default permissions (applied to everyone or negated). | (config `apply-bukkit-default-permissions`) | P2 |
| Node metadata/comments | Nodes may carry extra metadata. | (API) | P2 |

## 3. Temporary nodes and memberships

| Feature | What it does | Commands | Priority |
|---|---|---|---|
| Duration format | Compact durations such as `1d12h`, `30m`, `2w`. Components are combined. | (argument format) | P0 |
| Temp permission | Node that expires after duration. | `/lp user <user> permission settemp <node> <true\|false> <duration> [accumulate\|replace\|deny] [context...]`, `/lp user <user> permission unsettemp <node> <duration> [context...]` | P0 |
| Temp group membership | Parent group that expires. | `/lp user <user> parent addtemp <group> <duration> [accumulate\|replace\|deny] [context...]`, `/lp user <user> parent removetemp <group> <duration> [context...]` | P0 |
| Temp modes | `accumulate`: add new duration to existing expiry. `replace`: replace if longer. `deny`: fail if node already exists. Default from config `temporary-add-behaviour: deny`. | (modifier argument) | P0 |
| Temp meta | Temporary meta keys/prefixes/suffixes. | `/lp user <user> meta settemp <key> <value> <duration> [accumulate\|replace\|deny]` (verify) | P1 |
| Expiry sweep | Expired nodes are dropped on load/tick. | (internal) | P0 |

## 4. Inheritance

| Feature | What it does | Commands | Priority |
|---|---|---|---|
| Add parent | Holder inherits permissions and meta of another group. | `/lp user <user> parent add <group> [context...]`, `/lp group <g> parent add <group> [context...]` | P0 |
| Remove parent | Removes an inheritance link. | `/lp user <user> parent remove <group> [context...]`, `/lp group <g> parent remove <group> [context...]` | P0 |
| Set parent | Removes all other parents and sets one. | `/lp user <user> parent set <group> [context...]` | P0 |
| Parent info | Lists parents with context. | `/lp user <user> parent info [page] [sort-mode]`, `/lp group <g> parent info` | P0 |
| Clear parents | Removes all parents (optionally filtered). | `/lp user <user> parent clear [context...]` | P0 |
| Track-aware parent ops | Set or clear the parent that sits on a given track. | `/lp user <user> parent set-track <track> <group\|position> [context...]`, `/lp user <user> parent clear-track <track> [context...]` | P1 |
| Weights | Integer on group; higher weight wins for inheritance order and primary group. | `/lp group <g> setweight <weight>` | P0 |
| Resolution order | Traversal default `depth-first-pre-order` (config `inheritance-traversal-algorithm`). Later/higher-weight groups override earlier ones. | (config) | P0 |
| Post-traversal sort | Optional re-sort by weight after traversal (config `post-traversal-inheritance-sort`). | (config) | P2 |
| Negation | A `false` node in a higher-priority holder overrides an inherited `true`. | (use `permission set ... false`) | P0 |
| Cycle protection | Inheritance cycles are detected and must not hang. | (internal) | P0 |
| Global group application | Groups without context apply everywhere (config `apply-global-groups`). | (config) | P1 |
| List members | Shows holders that inherit from a group, paginated and filterable by context. | `/lp group <g> listmembers [page] [context...]` | P1 |
| Show tracks | Lists tracks a holder is on. | `/lp user <user> showtracks`, `/lp group <g> showtracks` | P1 |

## 5. Contexts

| Feature | What it does | Commands | Priority |
|---|---|---|---|
| Context key=value | Scope for nodes/parents/meta, e.g. `server=survival`, `world=nether`, `gamemode=creative`, `region=...`. Multiple pairs may be combined. | (appended to any command as trailing `key=value` pairs) | P0 |
| Server context | Built-in `server` key from config `server`. | (config `server: global`) | P0 |
| World context | Built-in `world` key. | (in-game context) | P0 |
| Gamemode context | Built-in `gamemode`. | (in-game context) | P1 |
| Custom contexts | Plugin-provided calculators (`ContextCalculator`). | (API) | P1 |
| Satisfy modes | `at-least-one-value-per-key` (config `context-satisfy-mode`) controls match rules. | (config) | P1 |
| Disabled contexts | Turns off named context calculators. | (config `disabled-contexts`) | P2 |
| Global include | Global (context-less) nodes also apply to contextual queries (`include-global`, `include-global-world`). | (config) | P0 |

## 6. Meta (prefix, suffix, meta key-value)

| Feature | What it does | Commands | Priority |
|---|---|---|---|
| Meta set/unset | Arbitrary key/value on a holder. Multiple values per key are allowed. | `/lp user <user> meta set <key> <value> [context...]`, `/lp user <user> meta unset <key> [context...]`, `/lp group <g> meta set <key> <value>` | P0 |
| Meta info | Shows all chat meta the holder has. | `/lp user <user> meta info` | P0 |
| Prefix | Chat prefix with weight. Highest weight wins. | `/lp group <g> meta setprefix <weight> <prefix>`, `/lp group <g> meta addprefix <weight> <prefix>`, `/lp group <g> meta removeprefix <weight> <prefix>` | P0 |
| Suffix | Chat suffix with weight. Same rules as prefix. | `/lp group <g> meta setsuffix <weight> <suffix>`, `/lp group <g> meta addsuffix <weight> <suffix>`, `/lp group <g> meta removesuffix <weight> <suffix>` | P0 |
| Temp prefix/suffix | Expiring prefix/suffix. | `/lp user <user> meta settemp-prefix <weight> <prefix> <duration>`, `/lp user <user> meta addtemp-suffix <weight> <suffix> <duration>` (exact pattern per lang keys) | P1 |
| Clear meta | Removes all meta. | `/lp user <user> meta clear [context...]` | P0 |
| Stacking | Multiple prefixes/suffixes are combined by weight (highest first); config `meta-formatting` controls rendering. Meta value selection: `inheritance` default, `meta-value-selection` per key. | (config) | P1 |
| Display name | Group display name, optionally per context. | `/lp group <g> setdisplayname <name> [context...]` | P1 |

## 7. Tracks (promote/demote)

| Feature | What it does | Commands | Priority |
|---|---|---|---|
| Promote | Moves user up one group on the track. If not on track, `dont-add-to-first` option governs behaviour. | `/lp user <user> promote <track> [context...]` | P0 |
| Demote | Moves user down one group. `dont-remove-from-first` stops removal from first group. | `/lp user <user> demote <track> [context...]` | P0 |
| Track info | Lists groups in order on a track. | `/lp track <t> info` | P0 |
| Track on user | Shows tracks the user is on. | `/lp user <user> showtracks` | P1 |

## 8. Commands (grouped, syntax from lang keys)

| Feature | What it does | Commands | Priority |
|---|---|---|---|
| Info | Plugin version/platform/storage info. | `/lp info`, `/lp sync` (reload from storage) | P0 |
| User info | Groups, nodes and meta summary. | `/lp user <user> info` | P0 |
| Group list/create/delete | Listing and lifecycle. | `/lp listgroups [page]`, `/lp creategroup <name> [weight] [display-name]`, `/lp deletegroup <name>` | P0 |
| Group info | Summary of group. | `/lp group <g> info` | P0 |
| Track list/create/delete | Lifecycle. | `/lp listtracks`, `/lp createtrack <name>`, `/lp deletetrack <name>` | P0 |
| Search | Finds holders having a node. | `/lp search <permission> [page]` | P1 |
| Tree | Ordered view of all known permissions. | `/lp tree [scope] [player]` (scope `.` = all) | P2 |
| Verbose | Logs permission checks for debugging; can paste output. | `/lp verbose <on\|off\|paste> [filter]` (verify exact actions) | P1 |
| Log | Action log: recent, search, notify, per-user/group/track history. | `/lp log recent [page]`, `/lp log search <query>`, `/lp log notify <on\|off>`, `/lp log user-history <user>`, `/lp log group-history <g>`, `/lp log track-history <t>` | P1 |
| Editor | Web editor session. | `/lp editor [all\|users\|groups] [filter]` | P2 |
| Export / import | Dump all data to file and reload. | `/lp export <file> [without-users] [without-groups]`, `/lp import <file> [replace]` | P1 |
| Bulk update | Mass edit by data type (all/users/groups), field (permission/server/world). | `/lp bulkupdate <all\|users\|groups> <update\|delete> [permission\|server\|world] [value] <constraints>` | P2 |
| Network sync | Sync with storage and ask other servers to sync. | `/lp networksync` | P1 |
| Sync | Reload from storage. | `/lp sync` | P0 |
| Apply edits | Apply changes from a web editor code. | `/lp applyedits <code> [target]` | P2 |
| Trust editor | Skip confirmation for editor sessions. | `/lp trustEditor <id>` (verify) | P2 |
| Reload config | Re-read selected config options. | `/lp reloadconfig` | P1 |
| Translations | Install translation packs. | `/lp translations install <lang>` | P2 |
| Migration | Import from other permission plugins. | `/lp migration <plugin>` (verify, not in lang keys) | P2 |
| Trace | Trace permission lookup (verify, not in lang keys). | `/lp trace ...` (verify) | P2 |
| Holder shortcut | Commands accept `user` or `group` selector before the name. | `/lp user <user> ...`, `/lp group <g> ...` | P0 |
| Rename/delete user | Not a LuckPerms command. Use `clear` and `clone`. | (n/a) | (n/a) |

## 9. Storage backends and sync

| Feature | What it does | Commands / config | Priority |
|---|---|---|---|
| H2 (default) | Embedded SQL. | `storage-method: h2` | P0 |
| SQLite | Embedded file SQL. | `storage-method: sqlite` | P0 |
| MySQL / MariaDB / PostgreSQL | Remote SQL, Hikari pool. | `storage-method: mysql\|mariadb\|postgresql` | P1 |
| MongoDB | Document store. | `storage-method: mongodb` | P2 |
| YAML / JSON / HOCON / TOML | Flat files; separated per user/group/track or `-combined`. | `storage-method: yaml\|json\|hocon\|toml`, suffix `-combined` | P1 |
| REST / custom | Remote HTTP storage and custom providers. | `storage-method: rest` | P2 |
| Split storage | Route user/group/track data to different backends. | config `split-storage` | P2 |
| Messaging | Pub/sub on change. Options: `pluginmsg`, `custom`, `auto`, Redis, NATS, RabbitMQ. | config `messaging-service: auto` | P1 |
| Auto push | Push changes to other servers. | config `auto-push-updates`, `push-log-entries` | P1 |
| Periodic sync | Poll storage every N minutes; `-1` disables. | config `sync-minutes: -1` | P1 |
| File watch | Reload when flat files change. | config `watch-files: true` | P2 |
| Action logger | Writes logs to storage. | (internal) | P1 |

Clone recommendation: start with one SQL backend (SQLite) plus YAML/JSON. Add messaging later.

## 10. LuckPerms' own permissions (luckperms.*)

| Feature | What it does | Node pattern | Priority |
|---|---|---|---|
| Command gates | One node per command, e.g. `luckperms.user.permission.set`, `luckperms.group.parent.add`, `luckperms.track.append`. | `luckperms.<holder>.<area>.<action>` | P0 |
| Umbrella nodes | `luckperms.*` (all), `luckperms.user.*`, `luckperms.group.*`, `luckperms.track.*`. | `luckperms.*` | P0 |
| Argument-based | Restrict by argument (config `argument-based-command-permissions`). | (config) | P2 |
| Group membership gate | Restrict modifying groups you're not in (`require-sender-group-membership-to-modify`). | (config) | P2 |
| Op bypass | Ops may run commands (config `commands-allow-op: true`, `enable-ops`). | (config) | P0 |
| Auto-op | Players with `luckperms.autoop` are treated as op for permission checks. | `luckperms.autoop` | P1 |

## 11. Public API

| Feature | What it does | Surface | Priority |
|---|---|---|---|
| PermissionHolder | Common base of User and Group. | `net.luckperms.api.model.PermissionHolder` | P0 |
| User / Group / Track | Model objects with data, nodes and manager access. | `UserManager`, `GroupManager`, `TrackManager` | P0 |
| NodeBuilder | Fluent builder for nodes (perms, parents, meta, temp, context). | `NodeBuilder`, `NodeBuilderRegistry` | P0 |
| Node types | Typed nodes: permission, regex, inheritance, meta, prefix, suffix, weight, display name. | `api/node/types/*` | P0 |
| NodeMatcher | Matches nodes by filter. | `NodeMatcher` | P1 |
| ContextManager / ContextSet | Context calculation and immutable/mutable context sets. | `ContextManager`, `ImmutableContextSet` | P0 |
| ContextCalculator | Plugin hook to add custom context keys. | `ContextCalculator` | P1 |
| QueryOptions | Mode and option flags for queries (e.g. context, mode). | `QueryOptions`, `QueryMode` | P1 |
| CachedData / MetaCache | Per-user cached permission and meta lookups, invalidated on change. | `CachedData`, `MetaCache` | P0 |
| Events | `UserDataRecalculateEvent` (cache rebuilt), node mutate and user/group events. | event bus | P1 |
| PlayerAdapter / getPlayerAdapter | Platform adapter that maps players to users. | `getPlayerAdapter(...)` | P0 |
| Temporary merge strategy | `TemporaryNodeMergeStrategy`: add to existing, or replace if longer. | enum | P0 |

## 12. Platform integration

| Feature | What it does | Commands / config | Priority |
|---|---|---|---|
| Permission check hook | All plugins query the platform's permission system through LuckPerms. | Platform API hook | P0 |
| Vault-like providers | Permission and Chat providers for legacy plugins. Config `vault-group-use-displaynames`, `vault-npc-group`, `vault-unsafe-lookups`. | config | P1 |
| Op handling | Ops get all permissions unless configured. Config `enable-ops`. | config | P0 |
| Auto-op | Grants op status to `luckperms.autoop` holders. | `luckperms.autoop` | P1 |
| Startup defaults | Loads default group and config on first start. | config | P0 |

## 13. Most complex to clone (expensive)

1. Inheritance resolution with contexts, weights, negation and cached traversal (`CachedData`, `inheritance-traversal-algorithm`).
2. Temporary nodes and memberships with accumulate/replace/deny modes and expiry handling across storage and cache.
3. Multi-backend storage with change messaging and cross-server sync (SQL pool, flat files, Redis/NATS/RabbitMQ, `networksync`).

Output: docs\research\04-luckperms-features.md
Most complex: 1) inheritance resolution with contexts/weights/negation, 2) temporary nodes and memberships, 3) multi-backend storage with messaging sync.
