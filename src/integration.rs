//! Integration with other plugins: the groups provider (prefix, suffix, meta, groups) and the
//! placeholders `perms_prefix`, `perms_suffix`, `perms_group`, `perms_groups`,
//! `perms_meta_<key>` and `perms_has_<node>`, and the `luckperms` placeholder namespace
//! (see [`crate::placeholders`]).

use std::sync::Arc;

use soulshale_plugin::prelude::*;
use soulshale_plugin::services::{
    GroupValue, GroupsProvider, Holder, ServicePriority, groups_changed, register_groups,
    register_placeholders,
};

use crate::model::ContextSet;
use crate::resolve::meta;
use crate::service::{Change, HolderRef, PermsService};
use crate::state::{Perms, u128_to_uuid, uuid_to_u128};
use crate::text::clean_decoration;

/// Longest placeholder parameter string that is looked at; longer ones are unknown.
const MAX_PARAMS_BYTES: usize = 256;

/// What other plugins see of the permission data.
struct Groups {
    service: Arc<PermsService>,
}

impl Groups {
    /// A group's own value, resolved through its parents. The name is trimmed and compared
    /// ignoring case; an empty or invalid name has no value.
    fn group_value(&self, name: &str, value: GroupValue<'_>) -> Option<String> {
        let context = ContextSet {
            server: Some(self.service.settings().server),
            ..ContextSet::default()
        };
        let nodes = self
            .service
            .resolved_nodes(
                &HolderRef::Group(name.trim().to_ascii_lowercase()),
                &context,
            )
            .ok()?;
        match value {
            GroupValue::PrimaryGroup => None,
            GroupValue::Prefix => meta::prefix(&nodes).map(|p| clean_decoration(&p)),
            GroupValue::Suffix => meta::suffix(&nodes).map(|p| clean_decoration(&p)),
            GroupValue::Meta(key) => meta::meta_value(&nodes, key),
        }
    }
}

impl GroupsProvider for Groups {
    fn groups(&self, player: Uuid, _world: &str) -> Vec<String> {
        self.service
            .view(uuid_to_u128(player))
            .map(|view| view.groups.clone())
            .unwrap_or_default()
    }

    fn all_groups(&self) -> Vec<String> {
        self.service.group_names()
    }

    fn value(&self, holder: Holder<'_>, _world: &str, value: GroupValue<'_>) -> Option<String> {
        match holder {
            Holder::Group(name) => self.group_value(name, value),
            Holder::Player(player) => {
                let view = self.service.view(uuid_to_u128(player))?;
                match value {
                    GroupValue::PrimaryGroup => Some(view.primary_group.clone()),
                    GroupValue::Prefix => view.prefix.as_deref().map(clean_decoration),
                    GroupValue::Suffix => view.suffix.as_deref().map(clean_decoration),
                    GroupValue::Meta(key) => view
                        .meta
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(key))
                        .map(|(_, v)| v.clone()),
                }
            }
        }
    }
}

/// The value of a placeholder for a player, `None` for one that does not exist.
///
/// Names are case-insensitive. `prefix` and `suffix` return the raw `&` text (cleaned and
/// capped like in chat, see [`crate::text`]); the consumer translates the codes. Server-wide
/// calls (`player` is `None`) and offline players have no value: every placeholder here is
/// about a player. Parameters longer than 256 bytes, `meta_` with an empty key and `has_`
/// with an empty node are unknown. `meta_<key>` takes everything after the first `meta_`
/// as the key (`meta_my_key` is the key `my_key`); a missing key gives an empty string.
/// `has_<node>` is `true` only when the permission check grants the node (a wildcard
/// query like `has_a.*` is a literal node, so it is `true` only when `a.*` itself is
/// granted).
pub(crate) fn placeholder(
    service: &PermsService,
    player: Option<u128>,
    params: &str,
) -> Option<String> {
    if params.len() > MAX_PARAMS_BYTES {
        return None;
    }
    let view = service.view(player?)?;
    let params = params.trim().to_lowercase();
    match params.as_str() {
        "prefix" => Some(
            view.prefix
                .as_deref()
                .map(clean_decoration)
                .unwrap_or_default(),
        ),
        "suffix" => Some(
            view.suffix
                .as_deref()
                .map(clean_decoration)
                .unwrap_or_default(),
        ),
        "group" | "primary_group" => Some(view.primary_group.clone()),
        "groups" => Some(view.groups.join(", ")),
        _ => {
            if let Some(key) = params.strip_prefix("meta_") {
                if key.is_empty() {
                    return None;
                }
                Some(
                    view.meta
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(key))
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default(),
                )
            } else {
                let node = params.strip_prefix("has_")?;
                if node.is_empty() {
                    return None;
                }
                Some((view.set.check(node) == Some(true)).to_string())
            }
        }
    }
}

/// Registers the groups provider and the placeholders, and reports changes to listeners.
///
/// The `luckperms` namespace is registered only when `luckperms_placeholders` is true; when
/// it is false nothing of it exists on the host, which is the disabled state.
pub fn register(
    _load: &mut Load<Perms>,
    service: Arc<PermsService>,
    luckperms_placeholders: bool,
) -> Result<()> {
    register_groups(
        ServicePriority::Normal,
        Groups {
            service: service.clone(),
        },
    )?;
    let for_placeholders = service.clone();
    register_placeholders("perms", ServicePriority::Normal, move |player, params| {
        placeholder(&for_placeholders, player.map(uuid_to_u128), params)
    })?;
    if luckperms_placeholders {
        let for_luckperms = service.clone();
        register_placeholders(
            "luckperms",
            ServicePriority::Normal,
            move |player, params| {
                crate::placeholders::luckperms_placeholder(
                    &for_luckperms,
                    player.map(uuid_to_u128),
                    params,
                )
            },
        )?;
    }
    service.on_change(Box::new(|change| {
        let result = match change {
            Change::User(uuid) => groups_changed(Holder::Player(u128_to_uuid(*uuid))),
            Change::Group(name) => groups_changed(Holder::Group(name)),
            Change::Everyone => groups_changed(Holder::Group("")),
        };
        if let Err(error) = result {
            soulshale_plugin::debug!("could not report a permission change: {error}");
        }
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicI64;

    use super::*;
    use crate::model::Node;
    use crate::service::{ServiceSettings, TempMode};
    use crate::storage::memory::MemoryStorage;

    fn service() -> PermsService {
        let clock = Arc::new(AtomicI64::new(0));
        PermsService::new(
            Arc::new(MemoryStorage::new()),
            ServiceSettings {
                server: "global".into(),
                default_group: "default".into(),
            },
            Arc::new(move || clock.load(std::sync::atomic::Ordering::SeqCst)),
        )
        .unwrap()
    }

    #[test]
    fn placeholders_answer_from_the_view() {
        let service = service();
        service.create_group("admin").unwrap();
        service
            .set_node(
                &HolderRef::Group("admin".into()),
                Node::prefix(10, "&c[Admin] "),
                TempMode::Replace,
            )
            .unwrap();
        service
            .set_node(
                &HolderRef::Group("admin".into()),
                Node::meta("rank", "5"),
                TempMode::Replace,
            )
            .unwrap();
        service
            .set_node(
                &HolderRef::Group("admin".into()),
                Node::permission("a.b", true),
                TempMode::Replace,
            )
            .unwrap();
        service
            .player_joined(7, "Steve", ContextSet::global())
            .unwrap();
        service
            .add_parent(
                &HolderRef::User(7),
                "admin",
                ContextSet::default(),
                None,
                TempMode::Replace,
            )
            .unwrap();
        assert_eq!(
            placeholder(&service, Some(7), "prefix").as_deref(),
            Some("&c[Admin] ")
        );
        assert_eq!(
            placeholder(&service, Some(7), "meta_RANK").as_deref(),
            Some("5")
        );
        assert_eq!(
            placeholder(&service, Some(7), "has_a.b").as_deref(),
            Some("true")
        );
        assert_eq!(
            placeholder(&service, Some(7), "has_x.y").as_deref(),
            Some("false")
        );
        assert_eq!(placeholder(&service, Some(7), "nope"), None);
        assert_eq!(placeholder(&service, None, "prefix"), None);
        assert_eq!(placeholder(&service, Some(99), "prefix"), None);
    }

    fn admin_service() -> PermsService {
        let service = service();
        service.create_group("admin").unwrap();
        service.create_group("mod").unwrap();
        let admin = HolderRef::Group("admin".into());
        let moderator = HolderRef::Group("mod".into());
        service
            .set_node(&moderator, Node::prefix(5, "&a[Mod] "), TempMode::Replace)
            .unwrap();
        service
            .set_node(&admin, Node::prefix(1, "&c[Admin] "), TempMode::Replace)
            .unwrap();
        service
            .add_parent(
                &admin,
                "mod",
                ContextSet::default(),
                None,
                TempMode::Replace,
            )
            .unwrap();
        service
            .set_node(&admin, Node::meta("my_key", "v"), TempMode::Replace)
            .unwrap();
        service
            .set_node(&admin, Node::permission("a.*", true), TempMode::Replace)
            .unwrap();
        service
            .player_joined(7, "Steve", ContextSet::global())
            .unwrap();
        service
            .add_parent(
                &HolderRef::User(7),
                "admin",
                ContextSet::default(),
                None,
                TempMode::Replace,
            )
            .unwrap();
        service
    }

    #[test]
    fn placeholder_edge_cases() {
        let service = admin_service();
        let p = |params: &str| placeholder(&service, Some(7), params);
        assert_eq!(p("PREFIX").as_deref(), Some("&a[Mod] "));
        assert_eq!(p("Meta_My_Key").as_deref(), Some("v"));
        assert_eq!(p("meta_missing").as_deref(), Some(""));
        assert_eq!(p("meta_"), None);
        assert_eq!(p("has_"), None);
        assert_eq!(p("has_a.*").as_deref(), Some("true"));
        assert_eq!(p("has_a.b").as_deref(), Some("true"));
        assert_eq!(p("has_*").as_deref(), Some("false"));
        assert_eq!(p("has_\u{e4}\u{1F600}").as_deref(), Some("false"));
        assert_eq!(p(""), None);
        assert_eq!(p("prefixx"), None);
        assert_eq!(p(&"x".repeat(1_000_000)), None);
        assert_eq!(p(&format!("meta_{}", "k".repeat(1_000_000))), None);
        assert_eq!(placeholder(&service, None, "groups"), None);
        assert_eq!(placeholder(&service, Some(8), "groups"), None);
    }

    #[test]
    fn placeholder_prefix_converts_section_signs() {
        let service = service();
        service
            .set_node(
                &HolderRef::Group("default".into()),
                Node::prefix(1, "\u{a7}c[A]"),
                TempMode::Replace,
            )
            .unwrap();
        service
            .player_joined(1, "Alex", ContextSet::global())
            .unwrap();
        assert_eq!(
            placeholder(&service, Some(1), "prefix").as_deref(),
            Some("&c[A]")
        );
    }

    #[test]
    fn group_provider_edge_cases() {
        let groups = Groups {
            service: Arc::new(admin_service()),
        };
        let uuid = u128_to_uuid(7);
        assert_eq!(groups.groups(u128_to_uuid(99), ""), Vec::<String>::new());
        assert!(groups.groups(uuid, "").contains(&"admin".to_string()));
        let value = |name: &str, v: GroupValue<'_>| groups.value(Holder::Group(name), "", v);
        // Admin has its own prefix of weight 1, the parent's weight 5 wins.
        assert_eq!(
            value("admin", GroupValue::Prefix).as_deref(),
            Some("&a[Mod] ")
        );
        assert_eq!(
            value("ADMIN", GroupValue::Prefix).as_deref(),
            Some("&a[Mod] ")
        );
        assert_eq!(
            value(" admin ", GroupValue::Prefix).as_deref(),
            Some("&a[Mod] ")
        );
        assert_eq!(
            value("admin", GroupValue::Meta("MY_KEY")).as_deref(),
            Some("v")
        );
        assert_eq!(value("admin", GroupValue::PrimaryGroup), None);
        for bad in ["", "   ", "nope", "\u{e4}dmin", "a b", "\0"] {
            assert_eq!(value(bad, GroupValue::Prefix), None, "{bad:?}");
            assert_eq!(value(bad, GroupValue::Meta("x")), None, "{bad:?}");
        }
        let player = |v: GroupValue<'_>| groups.value(Holder::Player(uuid), "", v);
        assert_eq!(player(GroupValue::Meta("My_Key")).as_deref(), Some("v"));
        assert_eq!(player(GroupValue::Meta("")), None);
        assert!(
            groups
                .value(Holder::Player(u128_to_uuid(99)), "", GroupValue::Prefix)
                .is_none()
        );
    }
}
