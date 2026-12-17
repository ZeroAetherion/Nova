//! Linux twin of `tray.rs`, mounted as `crate::tray` (see `linux/mod.rs`).
//!
//! Only the message types so far. The icon becomes a StatusNotifierItem
//! (`ksni`, pure Rust over D-Bus — not tray-icon, which pulls GTK3 on Linux),
//! and nothing load-bearing may live behind it: vanilla GNOME shows no tray
//! without an extension.

pub use crate::tray_types::{TrayAction, TrayCmd};
