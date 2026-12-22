//! The web editor (stub, filled by the web task).

use soulshale_plugin::prelude::*;

use crate::state::Perms;

/// A running web editor.
pub struct WebServer;

impl WebServer {
    /// Stops the server and waits for its threads.
    pub fn stop(self) {}
}

/// Starts the web editor.
pub fn start(_perms: &Perms) -> Result<WebServer> {
    Ok(WebServer)
}

/// A one-time login URL for the running web editor, or an error when it is not running.
pub fn login_url(_perms: &Perms) -> Result<String> {
    Err(Error::msg("the web editor is not running"))
}
