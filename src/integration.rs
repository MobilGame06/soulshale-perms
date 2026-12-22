//! Integration with other plugins: the groups provider (prefix, suffix, meta, groups) and the
//! placeholders `perms_prefix`, `perms_suffix`, `perms_group`, `perms_groups`,
//! `perms_meta_<key>` and `perms_has_<node>`.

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

/// What other plugins see of the permission data.
struct Groups {
    service: Arc<PermsService>,
}

impl Groups {
    /// A group's own value, resolved through its parents.
    fn group_value(&self, name: &str, value: GroupValue<'_>) -> Option<String> {
        let context = ContextSet {
            server: Some(self.service.settings().server),
            ..ContextSet::default()
        };
        let nodes = self
            .service
            .resolved_nodes(&HolderRef::Group(name.to_ascii_lowercase()), &context)
            .ok()?;
        match value {
            GroupValue::PrimaryGroup => None,
            GroupValue::Prefix => meta::prefix(&nodes),
            GroupValue::Suffix => meta::suffix(&nodes),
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
                    GroupValue::Prefix => view.prefix.clone(),
                    GroupValue::Suffix => view.suffix.clone(),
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
pub(crate) fn placeholder(
    service: &PermsService,
    player: Option<u128>,
    params: &str,
) -> Option<String> {
    let view = service.view(player?)?;
    let params = params.to_ascii_lowercase();
    match params.as_str() {
        "prefix" => Some(view.prefix.clone().unwrap_or_default()),
        "suffix" => Some(view.suffix.clone().unwrap_or_default()),
        "group" | "primary_group" => Some(view.primary_group.clone()),
        "groups" => Some(view.groups.join(", ")),
        _ => {
            if let Some(key) = params.strip_prefix("meta_") {
                Some(
                    view.meta
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(key))
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default(),
                )
            } else if let Some(node) = params.strip_prefix("has_") {
                Some((view.set.check(node) == Some(true)).to_string())
            } else {
                None
            }
        }
    }
}

/// Registers the groups provider and the placeholders, and reports changes to listeners.
pub fn register(_load: &mut Load<Perms>, service: Arc<PermsService>) -> Result<()> {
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
}
