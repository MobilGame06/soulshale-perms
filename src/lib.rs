//! Soulshale Perms: groups, users, inheritance, temporary nodes, prefixes and suffixes for a
//! Soulshale server, with commands, a web editor and an API for other plugins.
//!
//! The pure logic lives in [`model`], [`resolve`] and [`storage`] and is unit tested without
//! a server. The rest of the crate wires it to the plugin SDK.

#![forbid(unsafe_code)]

pub mod error;
pub mod model;
pub mod resolve;
pub mod service;
pub mod storage;

use soulshale_plugin::prelude::*;

/// The plugin: its state grows with the tasks in `docs/TASKS.md`.
pub struct Perms;

impl Plugin for Perms {
    fn load(_load: &mut Load<Self>) -> Result<Self> {
        Ok(Perms)
    }
}

soulshale_plugin::export_plugin!(Perms);
