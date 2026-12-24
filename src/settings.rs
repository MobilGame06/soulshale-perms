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
            limit_grants: self.limit_grants(),
        }
    }

    /// Whether players may only grant what they hold and only edit below their own weight.
    /// Anything but a boolean (or a missing key) means off.
    pub fn limit_grants(&self) -> bool {
        self.0.bool_or("security.limit_grants", false)
    }

    /// Ticks between sweeps of expired nodes.
    pub fn expiry_period_ticks(&self) -> u64 {
        let seconds = self.0.int("general.expiry_check_seconds").unwrap_or(10);
        u64::try_from(seconds.clamp(1, 3600)).unwrap_or(10) * 20
    }

    /// How many backups to keep when one is written; 0 is off.
    pub fn backups(&self) -> usize {
        let keep = self.0.int("general.backups").unwrap_or(10);
        usize::try_from(keep.clamp(0, 1000)).unwrap_or(10)
    }

    /// Whether this plugin answers the server's permission checks.
    pub fn provider_enabled(&self) -> bool {
        self.0.bool_or("provider.enabled", true)
    }

    /// Whether `/perms editor` may upload to the hosted LuckPerms editor.
    pub fn editor_enabled(&self) -> bool {
        self.0.bool_or("editor.enabled", true)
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

    /// Whether the display name carries the prefix and suffix. Off unless a boolean `true`.
    pub fn display_name_enabled(&self) -> bool {
        self.0.bool_or("display_name.enabled", false)
    }

    /// The format of the display name (`{prefix}`, `{name}`, `{suffix}`); see
    /// [`crate::displayname::effective_format`] for what is done with an unusable value.
    pub fn display_name_format(&self) -> String {
        self.0
            .string_or("display_name.format", crate::displayname::DEFAULT_FORMAT)
    }
}
