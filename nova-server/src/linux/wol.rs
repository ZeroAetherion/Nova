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
    /// The interface name (`eth0`, `enp5s0`), for log lines.
    pub alias: String,
}

/// Find the adapter carrying `ip`. Phase 0: never found.
pub fn resolve_for_ip(_ip: &str) -> Option<LanAdapter> {
    None
}

/// Arm the adapter to wake on a magic packet. Linux: `ethtool -s <if> wol g`
/// needs `CAP_NET_ADMIN` and is a distro/NetworkManager setting, so Nova will
/// report it rather than change it. Never reached yet: `resolve_for_ip` finds
/// no adapter.
pub fn ensure_wake_armed(_adapter: &LanAdapter) {}
