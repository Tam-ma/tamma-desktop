//! Which computer or phone an action came from.
//!
//! A command from a paired device reaches the domain crates under the principal
//! `device:<device id>`, set from the authenticated session, never from a field the sender
//! supplies. Every other principal is someone on this computer, which is named by its own
//! `dev-…` id. Answers and approvals record that id next to who answered.

use std::sync::Arc;

/// The prefix of a paired device's principal.
pub const REMOTE_DEVICE_PREFIX: &str = "device:";

/// This computer's device id, read when needed (it changes if the device is re-registered).
/// `None` while it is not known yet.
pub type LocalDeviceId = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The paired device behind `principal`, if it is one.
pub fn remote_device(principal: &str) -> Option<&str> {
    principal
        .strip_prefix(REMOTE_DEVICE_PREFIX)
        .filter(|id| !id.is_empty())
}

/// The device an action by `principal` came from: the paired device for a remote principal,
/// otherwise this computer.
pub fn device_of(principal: &str, local: Option<&LocalDeviceId>) -> Option<String> {
    match remote_device(principal) {
        Some(id) => Some(id.to_owned()),
        None => local.and_then(|f| f()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_principals_name_their_device_and_local_ones_this_computer() {
        let here: LocalDeviceId = Arc::new(|| Some("dev-here".to_owned()));
        assert_eq!(
            device_of("device:phone-1", Some(&here)).as_deref(),
            Some("phone-1")
        );
        assert_eq!(
            device_of("local-uid:501", Some(&here)).as_deref(),
            Some("dev-here")
        );
        assert_eq!(
            device_of("desktop", Some(&here)).as_deref(),
            Some("dev-here")
        );
        assert_eq!(device_of("local-uid:501", None), None);
        // An empty remote id is not a device.
        assert_eq!(
            device_of("device:", Some(&here)).as_deref(),
            Some("dev-here")
        );
        assert_eq!(remote_device("device:"), None);
    }
}
