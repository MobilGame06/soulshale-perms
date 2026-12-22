# Placeholders

Soulshale Perms answers placeholders in one namespace, `perms`: `%perms_<name>%`. The names are
those of the LuckPerms placeholder expansion plus a few extensions, and three aliases
(`group`, `primary_group`, `has_<node>`). Paper scripts written for `%perms_...%` must be
renamed to `%perms_...%`; there is deliberately no `luckperms` namespace.

This page lists every form. The source is `src/placeholders.rs` with its tests.

## How placeholders are resolved

The host resolves `%namespace_params%`: it finds the provider registered for `namespace` and
passes it the player and the rest (`params`). This plugin registers the namespace with the host
and **never needs `soulshale-placeholders`**. `%perms_...%` is answered for
whoever asks, with or without that plugin installed.

The optional `soulshale-placeholders` plugin adds what this plugin does not do itself: the `/papi`
commands, nested placeholders in `{}` (for example `%parseother_Alex_perms_prefix%`), and
formatting expansions such as math, number formatting or colour translation. Those features need
that plugin; the values documented here do not.

## Rules

| Rule | Behaviour |
|---|---|
| Case | The whole parameter string is trimmed and lower-cased before it is matched, so `%perms_PREFIX%` and `%perms_Meta_Rank%` work. Group, track and node names are therefore matched in lower case (groups and tracks are always lower case). Meta keys are matched ignoring case. Returned values keep their stored case. |
| Offline players and console | Every placeholder is about a player. For an offline player, for a player the plugin has no data for, and for a server-wide call without a player (for example from the console), the result is **unresolved**: the host leaves the placeholder text as it is written. |
| Unknown names | A name that does not exist (`%perms_nope%`) is unresolved. |
| Empty argument | A form that needs an argument (`meta_`, `has_`, `in_group_`, ...) with nothing after the underscore is unresolved. |
| Length limit | A parameter string longer than 256 bytes (measured before trimming) is unresolved. |
| Missing value | A form that exists but has no value for this player (no prefix, unset meta, a group or track that does not exist, no expiry) returns **empty text**, not unresolved. Boolean forms return `false`. |
| Booleans | The text `true` or `false`. |
| Lists | Joined with `, ` (comma and space). |
| Durations | Two largest non-zero units at most, separated by a space, truncated and not rounded: `2h`, `1d 1h`, `5m 30s`, `1w 1d`. Units are `w`, `d`, `h`, `m`, `s`. |
| Prefixes and suffixes | Returned as raw `&` text; the consumer translates the colour codes. Before they leave the plugin they are cleaned: control characters (newlines, NUL, tabs, ...) and the bidirectional override characters (U+202A to U+202E, U+2066 to U+2069) are removed, `§` becomes `&`, and the text is cut at 256 characters. Spaces inside are kept (`&c[Admin] ` keeps its trailing space). |
| Contexts | Only `server` is applied. `world` and `gamemode` are not applied to permissions (see the README, Limitations). |

## Placeholders

Form: `%perms_<params>%`. Rows marked "alias" or "extension" are not names of the LuckPerms
expansion. The value rules of the original resolver could not be verified (see the research notes
of the placeholders project), so the rules in this table are the ones this plugin implements.
`<g>` is a group name, `<t>` a track name and `<node>` a permission node.

| Syntax | Parameters | Returns | When missing or unknown | Example | LuckPerms name |
|---|---|---|---|---|---|
| `%perms_prefix%` | none | text: winning prefix, raw `&` text, cleaned | empty text when none | gives `&c[Admin] ` | same name |
| `%perms_suffix%` | none | text: winning suffix, raw `&` text, cleaned | empty text when none | gives `&7-m` | same name |
| `%perms_prefix_element_<e>%` | `<e>`: one of `highest`, `lowest`, `highest_own`, `lowest_own`, `highest_inherited`, `lowest_inherited`, `highest_on_track_<t>`, `lowest_on_track_<t>`, `highest_not_on_track_<t>`, `lowest_not_on_track_<t>` | text: that element of the prefix stacking, cleaned. `own` means set on the player itself, `inherited` means from a group; the `track` forms count only prefixes of groups that are (or are not) on the track. Only prefixes that are granted count; the first one wins a tie | empty text when no prefix qualifies or the track does not exist; unresolved for an unknown element, an empty `<e>` or an empty track name | `%perms_prefix_element_highest_on_track_staff%` gives `&c[Admin] ` | same name; the element list is the plugin's own reading of the LuckPerms stacking elements |
| `%perms_suffix_element_<e>%` | the same elements | the same for suffixes | as above | `%perms_suffix_element_lowest%` gives `&7-m` | same name |
| `%perms_meta_<key>%` | `<key>`: meta key, matched ignoring case | text: the meta value (highest weight wins) | empty text when unset; unresolved when `<key>` is empty | `%perms_meta_rank%` gives `5` | same name |
| `%perms_context_<key>%` | `<key>`: `server`, `world` or `gamemode` | text: that context of the player. `server` falls back to the configured `general.server` and is always set | empty text for `world` and `gamemode` when unset (normally, since only `server` is applied), and for any other key | `%perms_context_server%` gives `global` | same name; `world` and `gamemode` differ (not applied here) |
| `%perms_primary_group_name%` | none | text: the primary group | never empty for a known player | gives `default` | same name |
| `%perms_group%` | none | alias of `primary_group_name` | as `primary_group_name` | `%perms_group%` gives `default` | alias, no LuckPerms equivalent |
| `%perms_primary_group%` | none | alias of `primary_group_name` | as `primary_group_name` | `%perms_primary_group%` gives `default` | alias, no LuckPerms equivalent |
| `%perms_groups%` | none | list joined by `, `: every group the player is in, direct and inherited; primary first, then by descending weight | never empty for a known player | gives `admin, mod, default` for a player whose primary group is `admin` | same name (separator spacing unverified in LuckPerms) |
| `%perms_inherited_groups%` | none | list joined by `, `: the groups the player is in only through other groups, not directly (extension) | empty text when none | gives `mod` | extension, no LuckPerms equivalent |
| `%perms_highest_group_by_weight%` | none | text: the player's group with the highest weight; ties go to the alphabetically first name | empty text only if the player has no group | gives `admin` | same name |
| `%perms_lowest_group_by_weight%` | none | text: the player's group with the lowest weight; ties as above | as above | gives `default` | same name |
| `%perms_has_permission_<node>%` | `<node>`: exact node | true/false: the node is set to true on the player itself and has not expired. No wildcards, no inheritance | `false` when not set or set to false; unresolved when `<node>` is empty | `%perms_has_permission_own.perm%` gives `true`; for `kick`, which only a group has, `false` | same name |
| `%perms_has_<node>%` | `<node>`: exact node (anything that is not one of the longer `has_...` names below) | alias of `has_permission_<node>`: true/false, the node is set to true on the player itself and has not expired; no wildcards, no inheritance (use `check_permission_<node>` for the full check) | as `has_permission_<node>`; unresolved when `<node>` is empty | `%perms_has_own.perm%` gives `true` | alias, no LuckPerms equivalent |
| `%perms_inherits_permission_<node>%` | `<node>`: exact node | true/false: the exact node is true on the player or on an inherited group. No wildcards | `false` when not set or false; unresolved when `<node>` is empty | `%perms_inherits_permission_kick%` gives `true`; for `ban.x` (only covered by the wildcard `ban.*`), `false` | same name |
| `%perms_check_permission_<node>%` | `<node>` | true/false: the permission check grants the node, wildcards included | `false` when not granted; unresolved when `<node>` is empty | `%perms_check_permission_ban.x%` gives `true` | same name |
| `%perms_expiry_time_<node>%` | `<node>`: exact node | duration: time left of a granted temporary node set on the player itself | empty text when the node is permanent, not set, set to false or expired; unresolved when `<node>` is empty | `%perms_expiry_time_fly%` gives `2h` | same name |
| `%perms_inherited_expiry_time_<node>%` | `<node>` | duration: the same, looking at the player's own and inherited nodes (the winning entry) | as above | `%perms_inherited_expiry_time_fly%` gives `2h` | same name |
| `%perms_in_group_<g>%` | `<g>`: group name | true/false: direct membership only (a `group.<g>` node of the player that applies now). The default group always counts | `false` for a group the player is not directly in or that does not exist; unresolved when `<g>` is empty | `%perms_in_group_admin%` gives `true`; `in_group_mod` gives `false` | same name |
| `%perms_inherits_group_<g>%` | `<g>` | true/false: direct or inherited membership | `false` when not a member or the group does not exist; unresolved when `<g>` is empty | `%perms_inherits_group_mod%` gives `true` | same name |
| `%perms_group_expiry_time_<g>%` | `<g>` | duration: time left of the player's temporary membership of the group. A permanent membership wins over a temporary one; with several temporary ones the longest counts | empty text when the membership is permanent, absent or the group does not exist; unresolved when `<g>` is empty | `%perms_group_expiry_time_vip%` gives `1d 1h` | same name |
| `%perms_group_prefix_<g>%` | `<g>` | text: the prefix of that group, resolved through its parents (`server` context only), cleaned (extension) | empty text when none or the group does not exist; unresolved when `<g>` is empty | `%perms_group_prefix_mod%` gives `&a[Mod] ` | extension, no LuckPerms equivalent |
| `%perms_group_suffix_<g>%` | `<g>` | text: the suffix of that group, the same way (extension) | as above | `%perms_group_suffix_admin%` gives `&7-m` | extension, no LuckPerms equivalent |
| `%perms_on_track_<t>%` | `<t>`: track name | true/false: the player's primary group is on the track | `false` when not, or the track does not exist; unresolved when `<t>` is empty | `%perms_on_track_staff%` gives `false` when the primary group is `default` | same name |
| `%perms_has_groups_on_track_<t>%` | `<t>` | true/false: the player is in any group of the track | `false` for no group, an empty track or an unknown track; unresolved when `<t>` is empty | `%perms_has_groups_on_track_staff%` gives `true` | same name |
| `%perms_current_group_on_track_<t>%` | `<t>` | text: the player's highest group on the track (extension) | empty text when the player is in none of its groups | `%perms_current_group_on_track_staff%` gives `admin` | extension, no LuckPerms equivalent |
| `%perms_next_group_on_track_<t>%` | `<t>` | text: the group one place above the current group on the track (extension) | empty text at the top of the track, or when the player has no group on it | `%perms_next_group_on_track_staff%` gives empty text when the player is already `admin` | extension, no LuckPerms equivalent |
| `%perms_previous_group_on_track_<t>%` | `<t>` | text: the group one place below the current group (extension) | empty text at the bottom, or when none | `%perms_previous_group_on_track_staff%` gives `mod` | extension, no LuckPerms equivalent |
| `%perms_first_group_on_tracks_<a,b>%` | comma-separated track names (whitespace around names and empty names are ignored) | text: the lowest group the player has on the first listed track that has one, tracks searched in the given order | empty text when none of the tracks gives a group; unresolved when the list argument is empty | `%perms_first_group_on_tracks_empty,staff%` gives `mod` | same name |
| `%perms_last_group_on_tracks_<a,b>%` | comma-separated track names | text: the highest group the player has on the last listed track that has one, tracks searched in reverse order | as above | `%perms_last_group_on_tracks_staff,empty%` gives `admin` | same name |

The examples in this section are checked against the plugin's tests, which use this data:
`mod` (weight 5, prefix `&a[Mod] `, suffix `&7-m`, meta `rank=5`, permissions `kick` and `ban.*`)
and `admin` (weight 10, prefix `&c[Admin] `, parent `mod`) are on the track `staff`; `empty` is a
track without groups; the player is in `admin`, has a temporary membership of `vip` with 25 hours
left, owns `own.perm` and has a temporary `fly` with 2 hours left. The primary group in that data
is still `default`, so `primary_group_name` gives `default` there. The example for `groups` shows
a player whose primary group is `admin` and is illustrative (the order rule is primary group
first, then by descending weight).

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
/papi parse me %perms_prefix%%player_name% is in %perms_primary_group_name% (%perms_groups%)
/papi parse me Can fly: %perms_has_permission_essentials.fly%
/papi parse me Rank meta: %perms_meta_rank%
/papi parse me Staff prefix: %perms_prefix_element_highest_on_track_staff%
/papi parse me VIP ends in: %perms_group_expiry_time_vip%, next rank: %perms_next_group_on_track_staff%
/papi parse me Alex has %parseother_Alex_perms_primary_group_name% as primary group
```

The placeholders `%player_name%` and `%parseother_<player>_...%` come from `soulshale-placeholders`,
not from this plugin. If a `%perms_...%` or `%perms_...%` part of the output is left as typed,
the player is offline, the name does not exist, the argument is empty or longer than 256 bytes.
