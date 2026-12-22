//! The plugin's `config.toml`.

use soulshale_plugin::Config;

use crate::service::ServiceSettings;

/// The defaults written on the first start.
pub const DEFAULTS: &str = include_str!("../config.toml");

#[derive(Clone, Copy, Debug)]
pub struct Settings(Config);

impl Settings {
    pub fn new(config: Config) -> Self {
        Self(config)
    }

    /// What the permission service needs.
    pub fn service(&self) -> ServiceSettings {
        let server = self
            .0
            .string_or("general.server", "global")
            .to_ascii_lowercase();
        let default_group = self
            .0
            .string_or("general.default_group", "default")
            .to_ascii_lowercase();
        ServiceSettings {
            server: if server.is_empty() {
                "global".into()
            } else {
                server
            },
            default_group: if default_group.is_empty() {
                "default".into()
            } else {
                default_group
            },
        }
    }

    /// Ticks between sweeps of expired nodes.
    pub fn expiry_period_ticks(&self) -> u64 {
        let seconds = self.0.int("general.expiry_check_seconds").unwrap_or(10);
        u64::try_from(seconds.clamp(1, 3600)).unwrap_or(10) * 20
    }

    /// How many automatic backups to keep; 0 is off.
    pub fn backups(&self) -> usize {
        let keep = self.0.int("general.backups").unwrap_or(10);
        usize::try_from(keep.clamp(0, 1000)).unwrap_or(10)
    }

    /// Whether this plugin answers the server's permission checks.
    pub fn provider_enabled(&self) -> bool {
        self.0.bool_or("provider.enabled", true)
    }

    /// Whether the web editor runs.
    pub fn web_enabled(&self) -> bool {
        self.0.bool_or("web.enabled", true)
    }

    /// The address the web editor binds to.
    pub fn web_bind(&self) -> String {
        self.0.string_or("web.bind", "127.0.0.1")
    }

    /// The port of the web editor.
    pub fn web_port(&self) -> u16 {
        let port = self.0.int("web.port").unwrap_or(8765);
        u16::try_from(port).ok().filter(|p| *p != 0).unwrap_or(8765)
    }

    /// Minutes a web login stays valid without activity.
    pub fn web_session_minutes(&self) -> u64 {
        let minutes = self.0.int("web.session_minutes").unwrap_or(60);
        u64::try_from(minutes.clamp(1, 1440)).unwrap_or(60)
    }

    /// What `/perms editor` opens without an argument: `builtin` or `luckperms`.
    pub fn editor_default(&self) -> String {
        self.0
            .string_or("editor.default", "builtin")
            .trim()
            .to_ascii_lowercase()
    }

    /// Whether `/perms editor luckperms` may upload to the hosted editor.
    pub fn luckperms_enabled(&self) -> bool {
        self.0.bool_or("editor.luckperms", true)
    }

    /// The URL of the hosted LuckPerms editor.
    pub fn luckperms_editor_url(&self) -> String {
        self.0.string_or(
            "editor.luckperms_editor_url",
            "https://luckperms.net/editor/",
        )
    }

    /// The bytebin server the editor data goes to.
    pub fn luckperms_bytebin_url(&self) -> String {
        self.0.string_or(
            "editor.luckperms_bytebin_url",
            "https://usercontent.luckperms.net/",
        )
    }

    /// Whether the chat line shows prefixes and suffixes.
    pub fn chat_enabled(&self) -> bool {
        self.0.bool_or("chat.enabled", true)
    }
}
