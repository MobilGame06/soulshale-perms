# Placeholders

Soulshale Perms answers placeholders in two namespaces:

- `perms`: the plugin's own short names, `%perms_<name>%` (7 forms).
- `luckperms`: the names of the LuckPerms placeholder expansion, `%luckperms_<name>%` (28 forms).
  Registered only when `integration.luckperms_placeholders` is `true` (the default; read when the
  server starts). When it is `false`, nothing of this namespace exists on the host.

This page lists every form either namespace answers. The sources are `src/integration.rs`
(`perms`) and `src/placeholders.rs` (`luckperms`) with their tests.

## How placeholders are resolved

The host resolves `%namespace_params%`: it finds the provider registered for `namespace` and
passes it the player and the rest (`params`). This plugin registers both namespaces with the host
and **never needs `soulshale-placeholders`**. `%perms_...%` and `%luckperms_...%` are answered for
whoever asks, with or without that plugin installed.

The optional `soulshale-placeholders` plugin adds what this plugin does not do itself: the `/papi`
commands, nested placeholders in `{}` (for example `%parseother_Alex_perms_prefix%`), and
formatting expansions such as math, number formatting or colour translation. Those features need
that plugin; the values documented here do not.

## Rules for both namespaces

| Rule | Behaviour |
|---|---|
| Case | The whole parameter string is trimmed and lower-cased before it is matched, so `%perms_PREFIX%` and `%luckperms_Meta_Rank%` work. Group, track and node names are therefore matched in lower case (groups and tracks are always lower case). Meta keys are matched ignoring case. Returned values keep their stored case. |
| Offline players and console | Every placeholder is about a player. For an offline player, for a player the plugin has no data for, and for a server-wide call without a player (for example from the console), the result is **unresolved**: the host leaves the placeholder text as it is written. |
| Unknown names | A name that does not exist (`%perms_nope%`, `%luckperms_nope%`) is unresolved. |
| Empty argument | A form that needs an argument (`meta_`, `has_`, `in_group_`, ...) with nothing after the underscore is unresolved. |
| Length limit | A parameter string longer than 256 bytes (measured before trimming) is unresolved. |
| Missing value | A form that exists but has no value for this player (no prefix, unset meta, a group or track that does not exist, no expiry) returns **empty text**, not unresolved. Boolean forms return `false`. |
| Booleans | The text `true` or `false`. |
| Lists | Joined with `, ` (comma and space). |
| Durations | Two largest non-zero units at most, separated by a space, truncated and not rounded: `2h`, `1d 1h`, `5m 30s`, `1w 1d`. Units are `w`, `d`, `h`, `m`, `s`. |
| Prefixes and suffixes | Returned as raw `&` text; the consumer translates the colour codes. Before they leave the plugin they are cleaned: control characters (newlines, NUL, tabs, ...) and the bidirectional override characters (U+202A to U+202E, U+2066 to U+2069) are removed, `§` becomes `&`, and the text is cut at 256 characters. Spaces inside are kept (`&c[Admin] ` keeps its trailing space). |
| Contexts | Only `server` is applied. `world` and `gamemode` are not applied to permissions (see the README, Limitations). |

## Namespace `perms`

Form: `%perms_<params>%`. Source: `src/integration.rs`.

| Syntax | Parameters | Returns | When missing or unknown | Example | LuckPerms equivalent |
|---|---|---|---|---|---|
| `%perms_prefix%` | none | text: the winning prefix (highest weight), raw `&` text, cleaned | empty text when the player has no prefix | `%perms_prefix%` gives `&c[Admin] ` | `%luckperms_prefix%` (same value) |
| `%perms_suffix%` | none | text: the winning suffix, raw `&` text, cleaned | empty text when none | `%perms_suffix%` gives `&7-m` | `%luckperms_suffix%` (same value) |
| `%perms_group%` | none | text: the primary group | never empty for a known player | `%perms_group%` gives `admin` | `%luckperms_primary_group_name%` |
| `%perms_primary_group%` | none | text: the primary group (alias of `group`) | as `group` | `%perms_primary_group%` gives `admin` | `%luckperms_primary_group_name%` |
| `%perms_groups%` | none | list joined by `, `: every group of the player, primary first, then by descending weight | never empty for a known player (the default group is always in) | `%perms_groups%` gives `admin, mod, default` for a player whose primary group is `admin` | `%luckperms_groups%` (same value; LuckPerms' own separator spacing is unverified) |
| `%perms_meta_<key>%` | `<key>`: everything after the first `meta_`, so `meta_my_key` is the key `my_key`; matched ignoring case | text: the meta value of the player (highest weight wins) | empty text when the key is not set; unresolved when `<key>` is empty | `%perms_meta_rank%` gives `5` | `%luckperms_meta_<key>%` (same value) |
| `%perms_has_<node>%` | `<node>`: a permission node, taken literally | true/false: whether the permission check of the player grants the node (wildcards the player holds are honoured, as in a real check) | `false` when not granted or not set; unresolved when `<node>` is empty | `%perms_has_essentials.fly%` gives `true` | `%luckperms_check_permission_<node>%` |

Notes:

- `has_<node>` queries the node literally: `%perms_has_a.*%` is `true` only when `a.*` itself is
  granted, and `%perms_has_*%` only when the check for `*` itself is granted. It is not a wildcard
  search.
- Because the parameters are lower-cased, `%perms_has_Essentials.Fly%` asks for
  `essentials.fly`.

## Namespace `luckperms`

Form: `%luckperms_<params>%`. Source: `src/placeholders.rs`. The names follow the LuckPerms
PlaceholderAPI expansion, so text written for LuckPerms keeps working. The value rules of the
original resolver could not be verified (see the research notes of the placeholders project), so
the rules in this table are the ones this plugin implements. Rows marked "extension" are names
that are not in the verified list of 22 LuckPerms placeholders.

In this table `<g>` is a group name, `<t>` a track name and `<node>` a permission node.

### Player info

| Syntax | Parameters | Returns | When missing or unknown | Example | LuckPerms equivalent |
|---|---|---|---|---|---|
| `%luckperms_prefix%` | none | text: winning prefix, raw `&` text, cleaned | empty text when none | gives `&c[Admin] ` | same name |
| `%luckperms_suffix%` | none | text: winning suffix, raw `&` text, cleaned | empty text when none | gives `&7-m` | same name |
| `%luckperms_prefix_element_<e>%` | `<e>`: one of `highest`, `lowest`, `highest_own`, `lowest_own`, `highest_inherited`, `lowest_inherited`, `highest_on_track_<t>`, `lowest_on_track_<t>`, `highest_not_on_track_<t>`, `lowest_not_on_track_<t>` | text: that element of the prefix stacking, cleaned. `own` means set on the player itself, `inherited` means from a group; the `track` forms count only prefixes of groups that are (or are not) on the track. Only prefixes that are granted count; the first one wins a tie | empty text when no prefix qualifies or the track does not exist; unresolved for an unknown element, an empty `<e>` or an empty track name | `%luckperms_prefix_element_highest_on_track_staff%` gives `&c[Admin] ` | same name; the element list is the plugin's own reading of the LuckPerms stacking elements |
| `%luckperms_suffix_element_<e>%` | the same elements | the same for suffixes | as above | `%luckperms_suffix_element_lowest%` gives `&7-m` | same name |
| `%luckperms_meta_<key>%` | `<key>`: meta key, matched ignoring case | text: the meta value (highest weight wins) | empty text when unset; unresolved when `<key>` is empty | `%luckperms_meta_rank%` gives `5` | same name |
| `%luckperms_context_<key>%` | `<key>`: `server`, `world` or `gamemode` | text: that context of the player. `server` falls back to the configured `general.server` and is always set | empty text for `world` and `gamemode` when unset (normally, since only `server` is applied), and for any other key | `%luckperms_context_server%` gives `global` | same name; `world` and `gamemode` differ (not applied here) |
| `%luckperms_primary_group_name%` | none | text: the primary group | never empty for a known player | gives `default` | same name |
| `%luckperms_groups%` | none | list joined by `, `: every group the player is in, direct and inherited; primary first, then by descending weight | never empty for a known player | gives `admin, mod, default` for a player whose primary group is `admin` | same name (separator spacing unverified in LuckPerms) |
| `%luckperms_inherited_groups%` | none | list joined by `, `: the groups the player is in only through other groups, not directly (extension) | empty text when none | gives `mod` | extension, no LuckPerms equivalent |
| `%luckperms_highest_group_by_weight%` | none | text: the player's group with the highest weight; ties go to the alphabetically first name | empty text only if the player has no group | gives `admin` | same name |
| `%luckperms_lowest_group_by_weight%` | none | text: the player's group with the lowest weight; ties as above | as above | gives `default` | same name |

### Permissions

| Syntax | Parameters | Returns | When missing or unknown | Example | LuckPerms equivalent |
|---|---|---|---|---|---|
| `%luckperms_has_permission_<node>%` | `<node>`: exact node | true/false: the node is set to true on the player itself and has not expired. No wildcards, no inheritance | `false` when not set or set to false; unresolved when `<node>` is empty | `%luckperms_has_permission_own.perm%` gives `true`; for `kick`, which only a group has, `false` | same name |
| `%luckperms_inherits_permission_<node>%` | `<node>`: exact node | true/false: the exact node is true on the player or on an inherited group. No wildcards | `false` when not set or false; unresolved when `<node>` is empty | `%luckperms_inherits_permission_kick%` gives `true`; for `ban.x` (only covered by the wildcard `ban.*`), `false` | same name |
| `%luckperms_check_permission_<node>%` | `<node>` | true/false: the permission check grants the node, wildcards included | `false` when not granted; unresolved when `<node>` is empty | `%luckperms_check_permission_ban.x%` gives `true` | same name |
| `%luckperms_expiry_time_<node>%` | `<node>`: exact node | duration: time left of a granted temporary node set on the player itself | empty text when the node is permanent, not set, set to false or expired; unresolved when `<node>` is empty | `%luckperms_expiry_time_fly%` gives `2h` | same name |
| `%luckperms_inherited_expiry_time_<node>%` | `<node>` | duration: the same, looking at the player's own and inherited nodes (the winning entry) | as above | `%luckperms_inherited_expiry_time_fly%` gives `2h` | same name |

### Groups

| Syntax | Parameters | Returns | When missing or unknown | Example | LuckPerms equivalent |
|---|---|---|---|---|---|
| `%luckperms_in_group_<g>%` | `<g>`: group name | true/false: direct membership only (a `group.<g>` node of the player that applies now). The default group always counts | `false` for a group the player is not directly in or that does not exist; unresolved when `<g>` is empty | `%luckperms_in_group_admin%` gives `true`; `in_group_mod` gives `false` | same name |
| `%luckperms_inherits_group_<g>%` | `<g>` | true/false: direct or inherited membership | `false` when not a member or the group does not exist; unresolved when `<g>` is empty | `%luckperms_inherits_group_mod%` gives `true` | same name |
| `%luckperms_group_expiry_time_<g>%` | `<g>` | duration: time left of the player's temporary membership of the group. A permanent membership wins over a temporary one; with several temporary ones the longest counts | empty text when the membership is permanent, absent or the group does not exist; unresolved when `<g>` is empty | `%luckperms_group_expiry_time_vip%` gives `1d 1h` | same name |
| `%luckperms_group_prefix_<g>%` | `<g>` | text: the prefix of that group, resolved through its parents (`server` context only), cleaned (extension) | empty text when none or the group does not exist; unresolved when `<g>` is empty | `%luckperms_group_prefix_mod%` gives `&a[Mod] ` | extension, no LuckPerms equivalent |
| `%luckperms_group_suffix_<g>%` | `<g>` | text: the suffix of that group, the same way (extension) | as above | `%luckperms_group_suffix_admin%` gives `&7-m` | extension, no LuckPerms equivalent |

### Tracks

Tracks list their groups from the lowest rank to the highest. A track that does not exist behaves
like an empty one.

| Syntax | Parameters | Returns | When missing or unknown | Example | LuckPerms equivalent |
|---|---|---|---|---|---|
| `%luckperms_on_track_<t>%` | `<t>`: track name | true/false: the player's primary group is on the track | `false` when not, or the track does not exist; unresolved when `<t>` is empty | `%luckperms_on_track_staff%` gives `false` when the primary group is `default` | same name |
| `%luckperms_has_groups_on_track_<t>%` | `<t>` | true/false: the player is in any group of the track | `false` for no group, an empty track or an unknown track; unresolved when `<t>` is empty | `%luckperms_has_groups_on_track_staff%` gives `true` | same name |
| `%luckperms_current_group_on_track_<t>%` | `<t>` | text: the player's highest group on the track (extension) | empty text when the player is in none of its groups | `%luckperms_current_group_on_track_staff%` gives `admin` | extension, no LuckPerms equivalent |
| `%luckperms_next_group_on_track_<t>%` | `<t>` | text: the group one place above the current group on the track (extension) | empty text at the top of the track, or when the player has no group on it | `%luckperms_next_group_on_track_staff%` gives empty text when the player is already `admin` | extension, no LuckPerms equivalent |
| `%luckperms_previous_group_on_track_<t>%` | `<t>` | text: the group one place below the current group (extension) | empty text at the bottom, or when none | `%luckperms_previous_group_on_track_staff%` gives `mod` | extension, no LuckPerms equivalent |
| `%luckperms_first_group_on_tracks_<a,b>%` | comma-separated track names (whitespace around names and empty names are ignored) | text: the lowest group the player has on the first listed track that has one, tracks searched in the given order | empty text when none of the tracks gives a group; unresolved when the list argument is empty | `%luckperms_first_group_on_tracks_empty,staff%` gives `mod` | same name |
| `%luckperms_last_group_on_tracks_<a,b>%` | comma-separated track names | text: the highest group the player has on the last listed track that has one, tracks searched in reverse order | as above | `%luckperms_last_group_on_tracks_staff,empty%` gives `admin` | same name |

The examples in this section are checked against the plugin's tests, which use this data:
`mod` (weight 5, prefix `&a[Mod] `, suffix `&7-m`, meta `rank=5`, permissions `kick` and `ban.*`)
and `admin` (weight 10, prefix `&c[Admin] `, parent `mod`) are on the track `staff`; `empty` is a
track without groups; the player is in `admin`, has a temporary membership of `vip` with 25 hours
left, owns `own.perm` and has a temporary `fly` with 2 hours left. The primary group in that data
is still `default`, so `primary_group_name` gives `default` there. The examples for `groups`,
`group` and `primary_group` show a player whose primary group is `admin` and are illustrative (the
order rule is primary group first, then by descending weight); the other `perms` examples use the
same data.

## Not available

These LuckPerms or research-list placeholders are **not** answered. Asking for them gives an
unresolved placeholder.

| Placeholder | Why |
|---|---|
| `group_meta_<g>_<key>` | Ambiguous: a group name may contain `_`, so the split between group and key cannot be told. Use `meta_<key>` for the player, or the groups provider API for a group. |
| `meta_all`, `full_display_name`, `primary_group_name_with_...` | Not in the verified list of LuckPerms placeholders; not implemented. |
| World and game mode contexts | `world=` and `gamemode=` are stored but not applied to checks, so values that depend on them (`context_world`, `context_gamemode`, world-specific prefixes, permissions or meta) are normally empty or follow the `server` context only. |
| Several flavours of a placeholder for a context | LuckPerms has none; the plugin does not offer any. |
| Any LuckPerms placeholder outside the 22 verified names that is not listed above | Not verified, so not implemented. |
| Other namespaces (`%vault_...%` and similar) | Not this plugin's. Install the plugin that owns them. |

## Examples

These need the optional `soulshale-placeholders` plugin for `/papi`. Run them as an operator or on
the console (`me` needs a player; use a player name instead of `me` from the console).

```
/papi parse me %perms_prefix%%player_name% is in %perms_group% (%perms_groups%)
/papi parse me Can fly: %perms_has_essentials.fly%
/papi parse me Rank meta: %perms_meta_rank% / %luckperms_meta_rank%
/papi parse me Staff prefix: %luckperms_prefix_element_highest_on_track_staff%
/papi parse me VIP ends in: %luckperms_group_expiry_time_vip%, next rank: %luckperms_next_group_on_track_staff%
/papi parse me Alex has %parseother_Alex_luckperms_primary_group_name% as primary group
```

The placeholders `%player_name%` and `%parseother_<player>_...%` come from `soulshale-placeholders`,
not from this plugin. If a `%perms_...%` or `%luckperms_...%` part of the output is left as typed,
the player is offline, the name does not exist, the argument is empty or longer than 256 bytes, or
(for `luckperms`) `integration.luckperms_placeholders` is `false`.
