//! Soulshale Perms: groups, users, inheritance, temporary nodes, prefixes and suffixes for a
//! Soulshale server, with commands, a web editor and an API for other plugins.
//!
//! The pure logic lives in [`model`], [`resolve`], [`storage`] and [`service`] and is unit
//! tested without a server. The rest of the crate wires it to the plugin SDK:
//!
//! * [`provider`]: answers the server's permission checks;
//! * [`lifecycle`]: loads players on join, rebuilds on world change, sweeps expired nodes.

#![forbid(unsafe_code)]

mod chat;
mod commands;
pub mod error;
mod integration;
mod lang;
mod lifecycle;
mod luckperms;
pub mod model;
mod provider;
pub mod resolve;
pub mod service;
mod settings;
mod state;
pub mod storage;
mod web;

use std::sync::Arc;

use soulshale_plugin::prelude::*;

use crate::service::PermsService;
use crate::settings::Settings;
use crate::state::Perms;
use crate::storage::json::JsonStorage;

impl Plugin for Perms {
    fn load(load: &mut Load<Self>) -> Result<Self> {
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
        let perms = Perms {
            service,
            settings,
            web: std::sync::Mutex::new(None),
            languages: std::sync::Mutex::default(),
            luckperms: Arc::default(),
        };

        lifecycle::register(load)?;
        lifecycle::schedule_expiry(&perms)?;
        if settings.provider_enabled() {
            provider::register(load, perms.service.clone())?;
        }
        integration::register(load, perms.service.clone())?;
        chat::register(load, perms.service.clone())?;
        lang::register(load)?;
        commands::register(load)?;
        Ok(perms)
    }

    fn enable(&mut self, _ctx: &Ctx<'_>) -> Result<()> {
        if self.settings.web_enabled() {
            match web::start(self) {
                Ok(server) => *state::lock(&self.web) = Some(server),
                Err(error) => soulshale_plugin::error!("the web editor did not start: {error}"),
            }
        }
        Ok(())
    }

    fn disable(&mut self, _ctx: &Ctx<'_>) -> Result<()> {
        if let Some(server) = state::lock(&self.web).take() {
            server.stop();
        }
        Ok(())
    }
}

soulshale_plugin::export_plugin!(Perms);
