//! Integration with other plugins: the groups provider (prefix, suffix, meta, groups) and the
//! `perms` placeholder namespace (see [`crate::placeholders`]).

use std::sync::Arc;

use soulshale_plugin::Concurrent;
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

/// Registers the groups provider and the `perms` placeholders, and reports changes to
/// listeners.
pub fn register(_load: &mut Load<Perms, Concurrent>, service: Arc<PermsService>) -> Result<()> {
    register_groups(
        ServicePriority::Normal,
        Groups {
            service: service.clone(),
        },
    )?;
    let for_placeholders = service.clone();
    register_placeholders("perms", ServicePriority::Normal, move |player, params| {
        crate::placeholders::placeholder(&for_placeholders, player.map(uuid_to_u128), params)
    })?;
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
                limit_grants: false,
            },
            Arc::new(move || clock.load(std::sync::atomic::Ordering::SeqCst)),
        )
        .unwrap()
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
