//! The plugin's shared state.

use std::sync::Arc;

use crate::service::PermsService;
use crate::settings::Settings;

/// Everything the handlers share. Cheap to clone pieces are behind `Arc`.
pub struct Perms {
    pub service: Arc<PermsService>,
    pub settings: Settings,
    /// The running web editor, if any.
    pub web: std::sync::Mutex<Option<crate::web::WebServer>>,
    /// The client language of every online player, for command messages.
    pub languages: std::sync::Mutex<crate::lang::Languages>,
    /// The uploads to the hosted LuckPerms editor made by this process.
    pub luckperms: Arc<crate::luckperms::Sessions>,
}

/// Locks a mutex and keeps going if another thread panicked while holding it.
pub fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Converts the SDK's UUID to the single number the model uses.
pub fn uuid_to_u128(uuid: soulshale_plugin::Uuid) -> u128 {
    (u128::from(uuid.hi) << 64) | u128::from(uuid.lo)
}

/// The reverse of [`uuid_to_u128`].
pub fn u128_to_uuid(value: u128) -> soulshale_plugin::Uuid {
    soulshale_plugin::Uuid {
        hi: (value >> 64) as u64,
        lo: value as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_conversion_round_trips() {
        let value = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210u128;
        assert_eq!(uuid_to_u128(u128_to_uuid(value)), value);
        assert_eq!(u128_to_uuid(1).lo, 1);
        assert_eq!(u128_to_uuid(1).hi, 0);
    }
}
