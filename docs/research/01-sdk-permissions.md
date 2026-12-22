# Soulshale permission system as seen by native plugins

Source: `<soulshale-checkout>/` (ROOT).
All paths below are relative to ROOT. Line numbers were read directly from the source.

## 1. Server core

### 1.1 Nodes and where checks happen
- A node is a dotted string, 1 to 256 bytes (`crates/soulshale-plugin-host/src/api/commands.rs:31-41`).
- Every Vanilla command root gets the node `minecraft.command.<name>` (an alias uses the target's name) and `node_decides: true` when the dispatcher is built (`crates/soulshale-command-exec/src/syntax/mod.rs:1159-1179`).
- Gate: `Source::meets` (`crates/soulshale-command/src/source.rs:27-42`):
```rust
if requirement.node_decides && let Some(answer) = requirement.permission.and_then(|p| self.permission_node_answer(p)) { return answer; }
if requirement.node_decides { return self.permission_level() >= requirement.level; }
```
- Levels: `requires(level::GAMEMASTERS)` = 2, `ADMINS` = 3, `OWNERS` = 4 (`crates/soulshale-command-exec/src/syntax/mod.rs:35-45`).
- Player sources ask the provider (`crates/soulshale-command-exec/src/source.rs:297-323`). Console, RCON, server and command blocks never ask it: `permission_node_answer` returns `None` and `has_permission_node` returns `true`. Run levels: console 4, command block 2 (`crates/soulshale-abi/src/commands.rs:368-371`).
- Resolution order for one player and node (`crates/soulshale-plugin-host/src/permissions.rs:36-49, 116-127`):
  1. Grants (`commands.grant`), newest grant of the node wins.
  2. The permission provider's answer for the exact node.
  3. Legacy fallback: `soulshale.command.<sub>` falls back to `vanillite.command.<sub>`.
  4. The default registered for the node (`PermissionDefault`).
  5. Otherwise the level (commands) or operator status (`has_permission`). `DEFAULT_TRUE` = `bukkit.command.plugins`, `bukkit.command.version` (`permissions.rs:108-113`).
- Provider error = deny (`permissions.rs:98-102`).

### 1.2 Defaults, wildcards, negation
- `PermissionDefault`: `False`, `True`, `Op`, `NotOp` (`crates/soulshale-plugin/src/load.rs:211-220`). Raw values: `FALSE=0, TRUE=1, OP=2, NOT_OP=3` (`crates/soulshale-abi/src/commands.rs:187-196`). Unregistered nodes default to operator (`has_permission`) or the level (commands).
- Wildcards are NOT expanded by the host: `node.*` is not expanded (`crates/soulshale-abi/src/commands.rs:363`). The provider receives the exact node string and must implement `*` itself.
- Negation: the provider answers `Permission::Deny`. A grant with `value = false` is an explicit deny (`crates/soulshale-abi/src/commands.rs:393`).

### 1.3 Operators (ops.json)
- Stored in `ops.json` (`crates/soulshale-server-state/src/access.rs:14`). Each entry has `level` 0..4; a missing level reads as 0 (`access.rs:726-743`).
- `op_level(uuid) -> Option<u8>` (`access.rs:261`). A player's command level is `op_level.unwrap_or(0)` (`crates/soulshale-command-exec/src/lib.rs:575-577`).
- The `operator` flag given to the provider and to registered defaults is `op_level.is_some()`, regardless of level (`source.rs:300`).
- New ops get the config value `op-permission-level` (default 4): `access.rs:301-310`, `docs/configuration.md:66`.
- Proxy admins are operators while playing, not written to `ops.json` (`crates/soulshale-server/src/server/pre_login.rs:146`).

## 2. Plugin API

### 2.1 Registering nodes
```rust
pub fn permission(&mut self, node: &str, default: crate::PermissionDefault) -> Result<()>
```
`crates/soulshale-plugin/src/load.rs:62-64`, host `register_permission` in `crates/soulshale-plugin-host/src/api/commands.rs:36-48` (no phase check, callable at any time).

### 2.2 Checks
```rust
pub fn has_permission(&self, node: &str) -> Result<bool>   // Player
```
`crates/soulshale-plugin/src/player.rs:183-185` -> ABI `has_permission(plugin, player: Uuid, node: Str) -> Bool` (`crates/soulshale-abi/src/commands.rs:367`) -> `api/commands.rs:64-70` (`operator = server.is_operator(player)`).
- There is no `PermissionAttachment` type in the SDK. Per-player overrides are `raw::commands::grant(player, node, value, ticks) -> u64` and `revoke(grant)` (`crates/soulshale-abi/src/commands.rs:393-396`). Grants end when the plugin is disabled.
- Changes fire `PermissionsChanged` (`crates/soulshale-plugin/src/event/kinds.rs:1159`; payload `crates/soulshale-abi/src/events/player.rs:728-738`, change kinds GRANTED/REVOKED/EXPIRED at `player.rs:36-43`).
- Clients get their command tree again after `soulshale_plugin::update(player)` (`crates/soulshale-plugin/src/command.rs:716`).
- There is no SDK function to read a player's permission value other than `has_permission`.

### 2.3 The permission provider (the hook)
```rust
pub fn permission_provider(f: impl Fn(Uuid, &str) -> Permission + Send + Sync + 'static) -> Result<()>
pub enum Permission { Allow, Deny, Undefined }   // Undefined = node default decides
```
`crates/soulshale-plugin/src/slots.rs:943-959`.
- ABI: `pub type PermissionFn = unsafe extern "C" fn(user: *mut c_void, player: Uuid, node: Str, out: *mut u32) -> Status;` (`crates/soulshale-abi/src/slots.rs:70-71`), slot `fn permissions(plugin, provider: PermissionFn, user: Ptr)`, load only, one per server (`crates/soulshale-abi/src/slots.rs:490-491`).
- A second provider is refused with ERROR "another plugin is the permission provider" (`crates/soulshale-plugin-host/src/api/slots.rs:225-238`). Only one plugin can be the source of truth.
- ABI-only location variant `permissions_with_location` (`slots.rs:497-498`, `PermissionWithLocationFn` at 72-80): I found no SDK wrapper for it.
- The provider is called on the calling thread as a pure query (`permissions.rs:72-74`), so keep it fast and answer from memory.
- The provider receives the exact node and no level or op info. Overrides work both ways: `Allow` grants a node to a non-op, `Deny` removes it from an op (`permissions.rs:98-102`).

### 2.4 Can a plugin hook every check?
| Check | Asks the provider? | Where |
|---|---|---|
| Player runs a Brigadier command root (`/gamemode`, `/tp`, ...) | YES | `source.rs:297-323`, `syntax/mod.rs:1159-1179` |
| Plugin command with `.requires("node")` (player sender) | YES | `plugin/src/command.rs:290` |
| Any plugin calling `Player::has_permission` | YES (single provider) | `permissions.rs:11-20` |
| Console, RCON, command block (`run_command`, `run_console`) | NO, level only | `source.rs:304-321`, `abi/commands.rs:368-371` |
| Entity selectors `@a`, `@e` | NO, level >= 2 | `soulshale-command/src/source.rs:45-47`, `command-exec/src/select.rs:1087` |
| Admin packets (difficulty, game mode F3) | NO, level >= 2 | `soulshale-server/src/commands/operator.rs:46` |
| Chat spam limit / rate exemption | NO, op_level only | `soulshale-server/src/chat.rs:187`, `command-exec/src/lib.rs:1002` |
| Op status shown to clients | NO, derived from ops.json | `command-exec/src/lib.rs:599, 647` |

### 2.5 Setting and reading operators
- SDK: `OfflinePlayer::is_op()`, `set_op(op: bool)`, `OfflinePlayer::operators()` (`crates/soulshale-plugin/src/offline.rs:176-184, 211-214`).
- `set_op` goes through the host `access_set` (`crates/soulshale-plugin-bridge/src/server.rs:46-55`), which writes ops.json and resends the player's permission level when online.
- The SDK cannot choose an op level. The new level is always the `op-permission-level` config (`access.rs:301-310`). The doc comment at `offline.rs:181` says "level 4", which is only true with the default config.
- No SDK call changes an op's level in place. Writing ops.json directly would bypass the live update.

## 3. Service contracts

### 3.1 `soulshale.services` 1.0 (`crates/soulshale-abi/src/services.rs:317-376`)
- Contract ids: PLACEHOLDERS=1, ECONOMY=2, GROUPS=3, PROTECTION=4 (`services.rs:110-119`). Priorities LOWEST=0 .. HIGHEST=4 (`services.rs:97-108`).
- There is NO permission, chat or prefix contract. Prefix, suffix and meta live inside GROUPS (`GroupValue::Prefix`, `Suffix`, `Meta`).
- Permission checks are a separate slot (`soulshale.slots` 1.12), see 2.3.

### 3.2 Groups (what a LuckPerms clone should provide)
ABI: `groups_register(plugin, spec: In<GroupsSpec>)`, `groups_unregister`, `groups_list(plugin, player: Opt<Uuid>, world: Str) -> Each<Str>`, `groups_value(plugin, player: Opt<Uuid>, group: Str, world: Str, kind: u32, key: Str) -> Str`, `groups_listen`, `groups_changed(plugin, player: Opt<Uuid>, group: Str)` (`services.rs:351-364`).
SDK provide:
```rust
pub trait GroupsProvider: Send + Sync + 'static {
    fn groups(&self, player: Uuid, world: &str) -> Vec<String>;   // primary first
    fn all_groups(&self) -> Vec<String>;
    fn value(&self, holder: Holder<'_>, world: &str, value: GroupValue<'_>) -> Option<String>;
}
pub fn register_groups(priority: ServicePriority, provider: impl GroupsProvider) -> Result<()>
pub fn groups_changed(holder: Holder<'_>) -> Result<()>
pub fn on_groups_changed(f: impl Fn(Holder<'_>) + Send + Sync + 'static) -> Result<()>
```
(`crates/soulshale-plugin/src/services.rs:499-548, 638-649`). `GroupValue` = `PrimaryGroup | Prefix | Suffix | Meta(&str)`; `Holder` = `Player(Uuid) | Group(&str)` (`services.rs:499-529`).
Consume: `Groups::of(player, world) -> Result<Vec<String>>`, `all()`, `value(holder, world, value) -> Result<Option<String>>`, `primary(player)`, `prefix(player)`, `suffix(player)`, `meta(player, key)` (`services.rs:681-738`).
The docs say groups ADD to the permission provider and do not answer checks (`crates/soulshale-abi/src/services.rs:243-245`, `docs/plugins-providers.md:211-214`). A LuckPerms clone needs both slots.

### 3.3 Other contracts (for completeness)
- Placeholders: `register_placeholders(namespace: &str, priority: ServicePriority, f: impl Fn(Option<Uuid>, &str) -> Option<String> + Send + Sync + 'static)`, `resolve_placeholders(player: Option<Uuid>, text: &str) -> Result<String>`, `placeholder(namespace, params, player) -> Result<Option<String>>` (`services.rs:104-164`).
- Economy: trait `EconomyProvider` (`services.rs:253-283`: `has_account`, `create_account`, `balance`, `deposit`, `withdraw`, `transfer`, `format`, `currency_name`), `register_economy(priority, impl EconomyProvider)` (`services.rs:296`); consumer `Economy::balance/deposit/withdraw/transfer/format/...` (`services.rs:421-480`).
- Protection: `trait ProtectionProvider { fn check(&self, player: Option<Uuid>, action: Action, world: World, pos: BlockPos) -> Protection }`, `Protection = Abstain | Allow | Deny` (`services.rs:741-776`), `register_protection` (`services.rs:781`), consumer `may(player, action, world, pos) -> Result<bool>` (`services.rs:842`).

### 3.4 Generic service tables
```rust
pub fn provide_service(name: &str, version: u32, table: &'static impl Sync) -> Result<()>   // data.rs:131
pub unsafe fn find_service<T>(name: &str) -> Result<Option<(&'static T, u32)>>               // data.rs:155
```
Declare `depends` or `soft-depends` in `plugin.toml` so the provider loads first (`docs/plugins-providers.md:240-241`).

## 4. Docs
- `docs/plugins-commands.md:40` `requires_level` / `requires`; `:46-61` Permissions section (defaults, `has_permission`, grant/revoke, `PermissionsChanged`).
- `docs/plugins-providers.md:143-146` Permission provider; `:166-224` standard contracts; `:211-214` groups add to the provider.
- `docs/commands.md:12-13`: `/soulshale` subcommands use `soulshale.command.<sub>`; a permission plugin (LuckPerms via the Paper layer or a native provider) can grant them.
- `docs/plugins-paper.md:17, 38, 51`: Bukkit `Permission`/`hasPermission`, Vault groups, `PermissionAttachment` mapped to `raw::commands::grant`.
- `docs/configuration.md:47` `function-permission-level` 2; `:66` `op-permission-level` 4.
- `docs/schedule.md:100`: schedule commands need level 4 by default.
- `docs/plugins-events.md:56`: `PermissionsChanged`.
- Not found: a documented ops.json file format in the docs (I searched only the permission term, not `ops.json`).

## 5. Verdict on "one plugin decides all checks"
Answer: YES, with exceptions. One plugin can be the permission source of truth for every plugin's `has_permission` and for every command a PLAYER runs (including `/gamemode`), because `slots::permission_provider` is a single global hook. It is NOT the source of truth for console, RCON and command-block commands, for entity selectors (`@a`), for admin packets, for chat/rate exemptions, or for the op status clients see (all level/ops.json based, see 2.4).

## 6. Three most important facts
1. Exactly one permission provider per server (`slots::permission_provider`, `crates/soulshale-plugin-host/src/api/slots.rs:225-238`). It answers Allow/Deny/Undefined per player UUID and exact node, and overrides op level in both directions. Grants (`commands::grant`) are checked before it.
2. Groups, prefixes and meta are a different contract (`register_groups`, `soulshale.services` 1.0). It does not answer permission checks, so a LuckPerms clone must implement both the provider and the groups provider. Wildcards and inheritance are the plugin's job: the host does no `*` expansion.
3. Selectors, admin packets, chat exemptions and console/command-block runs bypass the provider and use op level or ops.json. The SDK sets ops only via `OfflinePlayer::set_op`, always at the `op-permission-level` config value, never a chosen level.

**YES (qualified): a plugin can become the permission source of truth for all other plugins and for player-run server commands such as /gamemode. NO for console, command blocks, selectors (@a), admin packets, and client-visible op status.**
