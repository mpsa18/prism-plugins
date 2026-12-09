//! WASM driver for the PAMAS S40 particle counter (ABI `prism:device@0.1`).
//!
//! The dialogue mirrors the device's working protocol: poll the record count
//! (`MPN`) periodically; when a new record appears, download it (`DL M<0253>` →
//! handshake → rows acknowledged with `!` → `!mea`), parse the measurement row
//! and publish values through tag updates. The 16 channels receive the
//! **arithmetic mean of the last three downloaded records** (runs of the last
//! sample), plus the cleanliness class (integer) and the measurement time
//! (Unix seconds). A download starts **only** when the record count changes:
//! while idle the device is not disturbed by the "download results…" window.
//! With `clear_after_download`, a successful download also clears the device
//! memory with the `ME` command (the vendor's "Delete data in memory").
//!
//! The host opens the port (`[device.serial]`); the plugin works on an
//! already-open channel. The pure protocol logic lives in [`protocol`].

pub mod protocol;

#[cfg(target_family = "wasm")]
mod pamas;

#[cfg(target_family = "wasm")]
pub use pamas::Pamas;
