//! The server's permission provider: answers every plugin's and command's permission check
//! from the in-memory sets of the service.

use soulshale_plugin::Concurrent;
use soulshale_plugin::prelude::*;
use soulshale_plugin::slots::{Permission, permission_provider};

use crate::state::{Perms, uuid_to_u128};

/// Installs the provider. A second provider on the server is refused by the host; that error
/// is returned so the plugin can say so.
pub fn register(
    _load: &mut Load<Perms, Concurrent>,
    service: std::sync::Arc<crate::service::PermsService>,
) -> Result<()> {
    permission_provider(
        move |uuid, node| match service.check(uuid_to_u128(uuid), node) {
            Some(true) => Permission::Allow,
            Some(false) => Permission::Deny,
            None => Permission::Undefined,
        },
    )
}
