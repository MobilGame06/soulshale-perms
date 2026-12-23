//! Joining, leaving, world changes and the sweep of expired nodes.

use std::sync::Arc;

use soulshale_plugin::Concurrent;
use soulshale_plugin::prelude::*;
use soulshale_plugin::{ErrorCode, Owner, scheduler, update};

use crate::model::ContextSet;
use crate::service::{Change, PermsService};
use crate::state::{Perms, u128_to_uuid, uuid_to_u128};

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

pub fn register(load: &mut Load<Perms, Concurrent>) -> Result<()> {
    load.on::<event::PlayerJoin>().handle(|perms, _, e| {
        let context = context_of(perms);
        if let Err(error) = perms
            .service
            .player_joined(uuid_to_u128(e.player()), e.name(), context)
        {
            soulshale_plugin::error!("could not load the permissions of {}: {error}", e.name());
        }
        // The client's command tree was built before the player's view existed: send it again
        // one tick later, when the player already has its tree.
        refresh_trees(vec![uuid_to_u128(e.player())], 1);
        Ok(())
    })?;
    load.on::<event::PlayerLeave>().handle(|perms, _, e| {
        perms.service.player_left(uuid_to_u128(e.player()));
        crate::displayname::left(uuid_to_u128(e.player()));
        Ok(())
    })?;
    Ok(())
}

/// The players whose command tree a change makes stale: the changed user if it is online, or
/// everybody online for a group or global change.
pub fn players_to_refresh(change: &Change, online: &[u128]) -> Vec<u128> {
    match change {
        Change::User(uuid) => online.iter().copied().filter(|u| u == uuid).collect(),
        Change::Group(_) | Change::Everyone => online.to_vec(),
    }
}

/// Sends the players their command tree again on the global owner (the host call is
/// `[global]`), after `delay` ticks. A player that is already gone is not an error.
pub fn refresh_trees(players: Vec<u128>, delay: u64) {
    if players.is_empty() {
        return;
    }
    let scheduled = scheduler::run_on(Owner::Global, delay, move |_| {
        for player in players {
            match update(u128_to_uuid(player)) {
                Ok(()) => {}
                Err(error) if error.code() == ErrorCode::NotFound => {}
                Err(error) => {
                    soulshale_plugin::debug!("could not refresh a command tree: {error}");
                }
            }
        }
        Ok(())
    });
    if let Err(error) = scheduled {
        soulshale_plugin::debug!("could not schedule a command tree refresh: {error}");
    }
}

/// Refreshes the command trees whenever permissions change (groups, nodes, `reload`,
/// `import`, editor edits). The listener may run on any thread, so it only schedules.
pub fn register_refresh(service: Arc<PermsService>) {
    let for_listener = service.clone();
    service.on_change(Box::new(move |change| {
        let players = players_to_refresh(change, &for_listener.online_uuids());
        refresh_trees(players, 0);
    }));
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
            for warning in service.take_index_warnings() {
                soulshale_plugin::warn!("{warning}");
            }
            // Failed deferred user writes and other storage warnings.
            for warning in service.take_warnings() {
                soulshale_plugin::warn!("{warning}");
            }
            Ok(())
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_change_refreshes_that_user_only() {
        assert_eq!(players_to_refresh(&Change::User(2), &[1, 2, 3]), [2]);
    }

    #[test]
    fn a_user_change_of_an_offline_user_refreshes_nobody() {
        assert!(players_to_refresh(&Change::User(9), &[1, 2, 3]).is_empty());
    }

    #[test]
    fn a_group_change_refreshes_everybody() {
        let group = Change::Group("admin".into());
        assert_eq!(players_to_refresh(&group, &[1, 2, 3]), [1, 2, 3]);
    }

    #[test]
    fn a_global_change_refreshes_everybody() {
        assert_eq!(players_to_refresh(&Change::Everyone, &[4, 5]), [4, 5]);
    }

    #[test]
    fn nobody_online_means_nothing_to_refresh() {
        assert!(players_to_refresh(&Change::Everyone, &[]).is_empty());
        assert!(players_to_refresh(&Change::Group("x".into()), &[]).is_empty());
    }
}
