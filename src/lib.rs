//! Soulshale Perms: groups, users, inheritance, temporary nodes, prefixes and suffixes for a
//! Soulshale server, with commands, the LuckPerms editor and an API for other plugins.
//!
//! The pure logic lives in [`model`], [`resolve`], [`storage`] and [`service`] and is unit
//! tested without a server. The rest of the crate wires it to the plugin SDK:
//!
//! * [`provider`]: answers the server's permission checks;
//! * [`lifecycle`]: loads players on join, rebuilds on world change, sweeps expired nodes.

#![forbid(unsafe_code)]

mod chat;
mod commands;
mod displayname;
pub mod error;
mod integration;
mod lang;
mod lifecycle;
mod luckperms;
pub mod model;
mod placeholders;
mod provider;
pub mod resolve;
pub mod service;
mod settings;
mod state;
pub mod storage;
mod text;

use std::sync::Arc;

use soulshale_plugin::prelude::*;
use soulshale_plugin::{Concurrent, ConcurrentPlugin};

use crate::service::PermsService;
use crate::settings::Settings;
use crate::state::Perms;
use crate::storage::json::JsonStorage;

impl ConcurrentPlugin for Perms {
    fn load(load: &mut Load<Self, Concurrent>) -> Result<Self> {
        let settings = Settings::new(load.config(settings::DEFAULTS)?);
        let root = soulshale_plugin::data_dir()?;
        let storage = JsonStorage::open(&root).map_err(|e| Error::msg(e.to_string()))?;
        for warning in storage.take_warnings() {
            soulshale_plugin::warn!("{warning}");
        }
        let clock: service::Clock = Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        });
        let service = Arc::new(
            PermsService::new(Arc::new(storage), settings.service(), clock)
                .map_err(|e| Error::msg(e.to_string()))?,
        );
        // Warnings from reading storage (including the ones met inside `new`).
        for warning in service.take_warnings() {
            soulshale_plugin::warn!("{warning}");
        }
        let perms = Perms {
            service,
            settings,
            languages: std::sync::Mutex::default(),
            luckperms: Arc::default(),
        };

        lifecycle::register(load)?;
        lifecycle::register_refresh(perms.service.clone());
        lifecycle::schedule_expiry(&perms)?;
        if settings.provider_enabled() {
            provider::register(load, perms.service.clone())?;
        }
        integration::register(load, perms.service.clone())?;
        chat::register(load, perms.service.clone())?;
        displayname::register(settings, perms.service.clone());
        lang::register(load)?;
        commands::register(load)?;
        Ok(perms)
    }
}

soulshale_plugin::export_plugin!(concurrent Perms);
