//! Linux twin of `wol.rs`, mounted as `crate::wol` (see `linux/mod.rs`).
//!
//! Phase 0: the MAC is not resolved yet, so `/serverinfo` carries the same
//! historical placeholder Windows publishes until its adapter lookup succeeds,
//! and Echo's `mac=` TXT key is omitted (absent rather than fake — see
//! `echo::discovery`). The Linux lookup is `getifaddrs` for the adapter carrying
//! the advertised address, then `/sys/class/net/<if>/address`.

/// Published until the real MAC is known — the same value as Windows.
const PLACEHOLDER_MAC: &str = "00:11:22:33:44:55";

/// The MAC to publish in `/serverinfo`.
pub fn host_mac() -> String {
    PLACEHOLDER_MAC.to_string()
}

/// The adapter that carries an address.
#[derive(Debug, Clone)]
pub struct LanAdapter {
    /// `AA:BB:CC:DD:EE:FF`, upper case.
    pub mac: String,
}

/// Find the adapter carrying `ip`. Phase 0: never found.
pub fn resolve_for_ip(_ip: &str) -> Option<LanAdapter> {
    None
}
