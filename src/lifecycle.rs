//! Joining, leaving, world changes and the sweep of expired nodes.

use soulshale_plugin::prelude::*;
use soulshale_plugin::{Owner, scheduler};

use crate::model::ContextSet;
use crate::state::{Perms, uuid_to_u128};

/// The context a player is in right now.
///
/// Only the server is known: the SDK offers no safe way to read a world's name from its
/// handle, so `world=` contexts are stored and shown but do not apply yet.
fn context_of(perms: &Perms) -> ContextSet {
    ContextSet {
        server: Some(perms.service.settings().server),
        world: None,
        gamemode: None,
    }
}

pub fn register(load: &mut Load<Perms>) -> Result<()> {
    load.on::<event::PlayerJoin>().handle(|perms, _, e| {
        let context = context_of(perms);
        if let Err(error) = perms
            .service
            .player_joined(uuid_to_u128(e.player()), e.name(), context)
        {
            soulshale_plugin::error!("could not load the permissions of {}: {error}", e.name());
        }
        Ok(())
    })?;
    load.on::<event::PlayerLeave>().handle(|perms, _, e| {
        perms.service.player_left(uuid_to_u128(e.player()));
        Ok(())
    })?;
    Ok(())
}

/// Removes expired nodes every few seconds.
pub fn schedule_expiry(perms: &Perms) -> Result<()> {
    let service = perms.service.clone();
    scheduler::every(
        Owner::Background,
        200,
        perms.settings.expiry_period_ticks(),
        move |_| {
            match service.sweep_expired() {
                Ok(0) => {}
                Ok(count) => soulshale_plugin::info!("removed {count} expired permission node(s)"),
                Err(error) => soulshale_plugin::warn!("the expiry sweep failed: {error}"),
            }
            Ok(())
        },
    )?;
    Ok(())
}
