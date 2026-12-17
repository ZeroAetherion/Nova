//! The tray's message types, independent of what draws the icon.
//!
//! Split out of `tray.rs` (Linux Phase 0, 2026-12-16). Pairing asks for the PIN
//! dialog with a `TrayCmd` and the host loops act on `TrayAction`s on every
//! platform; only the icon itself is platform code (`tray.rs`: tray-icon on
//! Windows; `linux/tray.rs`: a StatusNotifierItem, later). Moved verbatim,
//! except that one doc link now names `tray.rs` explicitly.

/// Commands the rest of the process can send to the tray thread.
pub enum TrayCmd {
    /// Update the tray tooltip to show a status string (e.g., "Pairing…").
    Notify(String, String),
    /// Immediately open the PIN + device-name dialog (triggered by getservercert
    /// so the dialog is already showing before clientchallenge arrives — avoids
    /// any client-side HTTP response timeout).  No-op if a PIN is already waiting.
    OpenPairDialog,
    /// Force the tray thread to exit.
    Quit,
}

/// A user-initiated action from the tray menu, for the owning process to carry
/// out — see `tray.rs`'s module header for why the tray never performs these
/// itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// "End Stream": end the live session — whichever kind it is — and put the
    /// desktop back on the physical monitor. One press, the whole way down.
    /// Already confirmed with the user by the time this is sent.
    EndStream,
    /// "Release Display" — the same menu item, relabelled for the state where
    /// there is no session left but the virtual display is still held.
    ///
    /// That state is not reached by ending a stream deliberately (which now
    /// tears down in one press); it is what a client that vanishes leaves
    /// behind. A client that disconnects without a `/cancel` — the ordinary
    /// "just close the app" flow — suspends the display rather than releasing
    /// it, so a fast reconnect stays fast. Without this entry the only ways
    /// back were to wait out `[stream] idle_teardown_secs` or connect another
    /// client.
    ReleaseDisplay,
    /// "Clear Paired Devices": drop every entry from the trust store, on disk
    /// and in memory. Already confirmed with the user by the time this is sent.
    ClearPairedDevices,
}
