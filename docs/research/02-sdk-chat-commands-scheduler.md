# Soulshale plugin SDK: chat, prefixes/suffixes, commands, scheduler, offline players, data, logging

Read-only research for soulshale-perms (LuckPerms-style permission plugin).

Citation base (soulshale checkout `aacfa73`): `<soulshale-checkout>/`
- `abi/` = `crates\soulshale-abi\src\` (C ABI definitions)
- `sdk/` = `crates\soulshale-plugin\src\` (Rust SDK)
- `host/` = other crates (plugin-host, plugin-bridge, server, game, command-exec, bedrock)
- `docs/` = `docs\`

"grep-verified" = repo-wide search found no other consumer. "not verified" = not confirmed in code.

## 0. Key conclusions

- Chat format is changeable: `event::PlayerChat` can cancel, hide per recipient, replace the text, and set a per-viewer renderer that replaces the whole line.
- Chat sender name is changeable per player with `set_display_name` (also binds `/me`, `/say`, `/msg`).
- Name tag and team prefix/suffix are changeable only through scoreboard teams. A player is in at most one team.
- The groups provider (`register_groups`, `Groups::prefix`) is NOT read by the host's chat or name tags (grep-verified). Only other plugins see it. The perms plugin must push prefixes into teams and/or its chat renderer.
- Temporary grants exist in the ABI (`commands.grant(.., ticks)`) but have no SDK wrapper.
- Plugins are in-process native code with server rights. No file-system sandbox; `uses` in `plugin.toml` is not enforced.

## 1. Chat

- Event `PLAYER_CHAT = 0x104`, cancellable (`abi/events/kinds.rs:22-23`). SDK marker `event::PlayerChat`, record `PlayerTextEvent` (`sdk/event/kinds.rs:40-47`). `PLAYER_COMMAND` uses the same record (`sdk/event/kinds.rs:49-56`).
- Subscribe: `load.on::<event::PlayerChat>().priority(p).handle(|plugin, ctx, e| Ok(()))` (`sdk/load.rs:30`, `:127-166`). `Priority::{LOWEST..HIGHEST, MONITOR}` (`sdk/load.rs:101-114`).
- Cancel: `Event::cancel(&mut self)`, `set_cancelled(bool)`, `is_cancelled()` (`sdk/event/mod.rs:80-87`).
- `PlayerTextEvent` getters/setters (`sdk/event/records/player.rs:152-217`):
  - `player() -> Uuid`, `name() -> &str`, `text() -> &str` (message without `/` for commands)
  - `set_text(&mut self, &Text)` (line 201): what players see; the message stays signed
  - `recipients() -> &[Uuid]` (line 207), `receives() -> &mut [Bool]` (line 214): clear a flag to hide the message from that player
  - `set_renderer(&mut self, ctx: &Ctx, render: ChatRenderFn)` (`sdk/event/chat.rs:55`), `ChatRenderFn = fn(&Ctx, &ChatRender) -> Option<Text>` (`sdk/event/chat.rs:14`)
- `ChatRender` (`sdk/event/chat.rs:16-48`): `viewer() -> Option<Uuid>` (None = console), `player()`, `name()`, `display_name()` (JSON, team format), `message()` (JSON).
- Renderer semantics (`abi/events/player.rs:196-213`, `host/server/src/chat.rs:369-423`): runs after handlers, skipped if cancelled; called once per viewer plus once for the console; returned `Text` replaces the whole line (`chat_format::CHAT_LINE`, `abi/events/player.rs:132-136`); `None` = default line; last renderer wins; message stays signed.
- Chat sender name = `chat_name` (`host/server/src/chat.rs:427-433`): display-name override if set, else team format `prefix + name + suffix` (`host/game/src/scoreboard.rs:403-410`, `host/game/src/player/join.rs:352-360`).
- Not wrapped in the SDK (raw only): `players.chat(player, text)` (`abi/players.rs:492-495`), `players.send_chat(player, ChatSpec)` (`abi/players.rs:614-618`), `players.delete_chat` (`abi/players.rs:619-622`).
- Chat handler owner: not stated in docs (not verified).

## 2. Display name, tab list, name tag, prefix/suffix

- Chat display name: `players.set_display_name(plugin, player, name: Text) [global]` (`abi/players.rs:564-569`). Affects chat, `/me`, `/say`, `/msg`; not death/join messages. Empty text resets. Host: `host/plugin-bridge/src/player_views.rs:214`. No SDK wrapper; use `soulshale_plugin::raw::players::set_display_name` (`sdk/lib.rs:75` is `pub mod raw`).
- Tab list: `Player::set_list_name(&self, &Text) -> Result<()>` (`sdk/view.rs:321`, ABI `abi/players.rs:513-515`); `Player::set_list_order(&self, i32)` (`sdk/view.rs:327`); packet-level `TabEntry::new(uuid, name)` (`sdk/view.rs:743`) with `.display_name(Text)` (`:807`).
- Name tag and team prefix/suffix (`abi/scoreboard.rs:38-58`, `team_option`: `PREFIX=2`, `SUFFIX=3`, `NAMETAG_VISIBILITY=6`, ...):
  - ABI: `team_add` (145), `team_remove` (147), `team_join(team, holder)` (149), `team_leave` (151), `team_set(team, option, value)` (154), `team_of` (156), `team` (160)
  - SDK `sdk/scoreboard.rs`: `Team::add(name) -> Result<Team>` (492), `Team::of(name)` (498), `Team::of_holder(holder) -> Result<Option<Team>>` (513), `team.join(holder)` (537), `team.leave`/`Team::leave(holder)` (522), `team.members()` (553), `team.options()` (564), `set_display(&Text)` (589), `set_prefix(&Text)` (594), `set_suffix(&Text)` (599), `set_color(Option<TeamColor>)` (604), `set_nametag_visibility(Visibility)` (623)
  - Holder = player name or entity UUID text. `team_join` moves the holder out of its old team (`abi/scoreboard.rs:148`), so only one team prefix per player. For several groups: one team per display group, or one team with a composed prefix.
  - Bedrock clients get the same prefix/suffix (`host/bedrock/src/session/scoreboard.rs:70-96`).
- Groups provider (`soulshale.services`): `services::register_groups(priority, impl GroupsProvider)` (`sdk/services.rs:548`). Trait (`sdk/services.rs:531-542`): `groups(player, world) -> Vec<String>`, `all_groups() -> Vec<String>`, `value(Holder, world, GroupValue) -> Option<String>`. `GroupValue { PrimaryGroup, Prefix, Suffix, Meta(&str) }` (`sdk/services.rs:498-509`; ABI `abi/services.rs:161-167`).
  - Consumers: `Groups::of/all/primary/prefix/suffix/meta/value` (`sdk/services.rs:683-735`, `prefix` at 722), `groups_changed(holder)` (`:638`), `on_groups_changed(f)` (`:649`).
  - Providers answer from memory, any thread, never read the world (`sdk/services.rs:531-532`, `docs/plugins-providers.md:177-179`). Adds to the permission provider (`docs/plugins-providers.md:211-213`).
  - grep-verified: host chat and name tags never call `groups_value`; the only host code is `host/plugin-host/src/api/services.rs:321-397`. Visible to other plugins and Paper/Vault users via the Open Bukkit Layer (`docs/plugins-providers.md:221-224`).
- Placeholders (optional): `services::register_placeholders(namespace, priority, |player, params| ...)` (`sdk/services.rs:104`), resolved via `resolve_placeholders` (`docs/plugins-providers.md:191-199`).

## 3. Command API

- Builder (`sdk/command.rs`): `Command::literal(name)` (265), `Command::argument(name, ArgType)` (270), `.then(child)` (276), `.requires_level(u8)` (283, 0-4), `.requires(node: &str)` (290), `.executes(F)` (298) with `F: Fn(M::This, &Ctx, &Invocation) -> Result<i32>`, `.suggests(F)` (308) with `F: Fn(M::This, &Ctx, &SuggestRequest) -> Result<Vec<String>>`.
- Register: `load.command(Command)` (`sdk/load.rs:57`); `load.permission(node, PermissionDefault)` (`sdk/load.rs:62`).
- `ArgType` (`sdk/command.rs:43-160`, `#[non_exhaustive]`): Bool; Integer{min,max: Option<i32>}; Long; Float; Double; Word; String (word or quoted); GreedyString; Player (name or selector); Players; BlockPos; Entity; Entities; Vec3; Rotation; Identifier; BlockState; ItemStack; Component; NbtCompound; GameMode; Time (duration, ticks); Uuid; World; FinePosition; Resource(&str); ResourceKey(&str); NamedColor; HexColor; ItemPredicate; BlockPredicate; IntegerRange; DoubleRange; SignedMessage; ScoreboardDisplaySlot; ObjectiveCriteria; Angle; Axes; ColumnBlockPos; ColumnFinePosition; PlayerProfiles (online or known player name, `abi/commands.rs:138`); TemplateMirror; TemplateRotation; Heightmap; EntityAnchor; Style.
- No offline-player arg type: use Word/String and `OfflinePlayer::find`.
- Reading args (`sdk/command.rs:543-631`, same on `Invocation` and `SuggestRequest`): `bool(name)` (547), `int(name) -> Option<i64>` (552, also Time), `float` (557), `string(name) -> Option<&str>` (563), `players(name) -> Vec<Uuid>` (569), `entities` (574), `block_pos` (582), `vec3` (588), `world_arg` (593), `range` (604), `sender()` (609), `world()` (620), `position()` (626).
- `Invocation::line()` (653), `player() -> Result<Player>` (659, errors for non-players), `reply(&Text)` (667; console gets an INFO log line).
- `Sender` (`sdk/command.rs:481-490`): `Console`, `Player(Uuid)`, `CommandBlock(WorldHandle, Vec3)`, `Entity(Uuid)`.
- Run as console: `command::run_console(line)` (`sdk/command.rs:711`, ABI `abi/commands.rs:358`, next global phase).
- Run as player/entity now: `world.run_command(sender, line) -> Result<CommandResult>` (`sdk/world.rs:263-267`, ABI `abi/commands.rs:381`, needs the world's owner, sender must be in that world).
- After permission changes: `command::update(player)` (`sdk/command.rs:716`, ABI `abi/commands.rs:361`).
- Permissions: `commands.has_permission` (`abi/commands.rs:367`), SDK `Player::has_permission(node) -> Result<bool>` (`sdk/player.rs:183`). `register_permission` (`abi/commands.rs:364`).
- Temporary grants: `commands.grant(plugin, player, node, value, ticks: u32) -> u64` (`abi/commands.rs:386-393`; 0 ticks = until revoked or logout), `commands.revoke(plugin, grant)` (`abi/commands.rs:396`). Checked before the permission provider. NO SDK wrapper; use `raw::commands::grant`/`revoke`. Event: `PERMISSIONS_CHANGED` with `permission_change` GRANTED/REVOKED/EXPIRED (`abi/events/player.rs:35-43`, `abi/events/kinds.rs:739`).

## 4. Scheduler (`sdk/scheduler.rs`)

- `TaskId(pub u64)`, `cancel(self)` (24-31).
- `scheduler::run_on(owner, delay_ticks: u64, f: FnOnce(&Ctx) -> Result<()>) -> Result<TaskId>` (84-91): one shot.
- `scheduler::every(owner, delay_ticks, period_ticks, f: Fn(&Ctx) -> Result<()>) -> Result<TaskId>` (114-122): repeating until cancelled; period at least 1.
- `scheduler::run_async(f: FnOnce()) -> Result<TaskId>` (126-131): background thread, no game access; hop back with `run_on`.
- `scheduler::owner_of_entity(uuid)` (134-136).
- `Owner` (`sdk/ctx.rs:66-80`): `Global` (server-wide, no world, line 68), `Exclusive`, `World(WorldHandle)`, `Region(WorldHandle, BlockPos)`, `Entity(Uuid)`, `Background`.
- Expiry checks: `scheduler::every(Owner::Global, 20*N, 20*N, ...)` (20 ticks per second in Minecraft; the SDK does not convert). Store expiry as wall-clock millis, not ticks, so restarts keep it. Also check on `PlayerJoin`.
- Not verified: whether a disabled plugin's tasks are cancelled automatically.

## 5. Join, quit, login, UUID and name lookups

- `event::PlayerPreLogin` (`sdk/event/kinds.rs:517-527`): login thread, no owner, no world; cancel refuses the player for good. Record `LoginEvent`.
- `event::PlayerLogin` (`sdk/event/kinds.rs:29-38`): global owner; cancel = refuse. `LoginEvent` (`sdk/event/records/player.rs:71`): `player()`, `name()`, `address()`, `reason()`, `set_message`, `set_profile`.
- `event::PlayerJoin` / `PlayerLeave` (`sdk/event/kinds.rs:11-27`): `PlayerJoinEvent` (`sdk/event/records/player.rs:14-60`): `player()`, `name`, `world`, `message()`, `set_message`. Not cancellable (`abi/events/player.rs:140-142`).
- Online only: `Player::online()` (`sdk/player.rs:43`), `Player::find(name)` (51).
- Offline (`sdk/offline.rs`, `OfflinePlayer { uuid, last_seen }`, 32-39):
  - `of(uuid)` (51), `all() -> Vec<(OfflinePlayer, String)>` (79; saved players)
  - `find(name) -> Result<(OfflinePlayer, String)>` (85): online, user cache, ops, whitelist, bans; no services call
  - `profile(flags)` (97): by UUID, waits for services, use from `run_async`
  - `lookup(name, flags)` (103): Mojang name lookup in online mode; offline mode gives offline UUID. Cached 6 h (10 min unknown), rate-limited (`abi/players.rs:644-658`)
  - `online()` (108), `name()` (117), `play_times()` (130), `has_played()` (143), `saved_data()` (150), `save_data(nbt)` (156)
  - Ops: `is_op()`, `set_op(bool)` (177, 182; op = level 4). Whitelist: `is_whitelisted()`, `set_whitelisted()` (187, 192). Bans: `is_banned()`, `ban(reason)`, `pardon()` (197, 202, 207)
  - Lists: `operators()` (212), `whitelisted()` (217), `banned()` (222)
- ABI: `players.find_known` (`abi/players.rs:639-643`), `lookup_profile` (`:644-659`), `known` (`:608-612`).

## 6. Config, data folder, files, sandbox

- `data::data_dir() -> Result<PathBuf>` (`sdk/data.rs:73-75`): `plugins/<id>/`, created by the host (`host/plugin-host/src/lib.rs:906-913`). `id` is `[a-z0-9_-]`, 1-64 chars (`docs/plugins.md:82`).
- `load.config(defaults: &str) -> Result<Config>` (`sdk/load.rs:67`): `config.toml` in the data folder. `Config` (`sdk/data.rs:13-70`): `string`, `int`, `float`, `bool`, `text` (Text::mini), `toml`, `set(key, toml)`, `save()`, dotted keys.
- File IO: no SDK API. Native plugins are in-process; plain `std::fs` works (no FS hook in the host; `host/plugin-host/src/api/data.rs` only handles config.toml).
- Sandbox: the optional WASM layer has memory/time limits and operator-granted permissions (`docs/plugins.md:10-14`). Native plugins are "trusted code with the server's rights" (`docs/plugins.md:141`).
- `uses` in `plugin.toml` (`files`, `network`, `admin`): "shown to the admin, not enforced" (`docs/plugins.md:110`).

## 7. Logging

- Macros `info!`, `warn!`, `error!`, `debug!` (`sdk/lib.rs:226-248`), `format!`-style, each `raw::log(level, &msg)` (`sdk/raw/mod.rs:188`).
- Levels: `abi::log_level::{INFO, WARN, ERROR, DEBUG}` (`abi/lib.rs:373`). Lines carry the plugin name.
- Handler errors log at ERROR under the plugin name; a panic disables the plugin (`sdk/load.rs:148-149`, `sdk/entry.rs:325-329`).

## 8. Open items

- Chat handler owner for PLAYER_CHAT: not in docs.
- Whether the tab list shows team prefixes: not verified.
- Auto-cancel of a disabled plugin's tasks: not verified.
- Team persistence across restarts: not verified (`host/game/src/scoreboard/save.rs` not read).
- Missing SDK wrappers (reachable via `soulshale_plugin::raw`): `set_display_name`, `players.chat`, `send_chat`, `grant`, `revoke`.
