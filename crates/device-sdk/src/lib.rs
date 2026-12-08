//! Rust SDK for Prism device WASM plugins (ABI `prism:device@0.1`).
//!
//! A device plugin is a driver of a low-level instrument with a textual
//! protocol: the host owns the serial port (opened from the device config) and
//! exposes it to the plugin as a raw byte channel. The plugin runs the
//! protocol dialog in [`DevicePlugin::poll`] and returns tag updates; the host
//! validates and publishes them (registry, MQTT, OPC UA, alarm engine). The
//! sandbox is the same as for compute plugins: no filesystem, no network; the
//! only side channel is the diagnostic log.
//!
//! A plugin describes a single type implementing [`DevicePlugin`]. One WASM
//! instance serves one device; entry points are exported by [`export_plugin!`].
//!
//! The crate is built for WASM only: on native platforms it is empty so that
//! `cargo check` across the workspace does not require a wasm environment.

#![cfg(target_family = "wasm")]

pub mod __bindings {
    wit_bindgen::generate!({
        world: "device-plugin",
        path: "../device-wit/wit",
        // The `export!` macro is invoked from the plugin crate (via `export_plugin!`),
        // so it must be visible outside device-sdk.
        pub_export_macro: true,
    });
}

use std::cell::RefCell;

pub use __bindings::prism::device::host::Level;
pub use __bindings::prism::device::types::{PluginInfo, Quality, TagUpdate};

/// ABI version implemented by plugins built with this SDK.
pub const ABI: &str = "0.1";

/// One object per device (one WASM instance per device).
pub trait DevicePlugin: Default + 'static {
    /// Plugin identity.
    ///
    /// The default implementation lives in the SDK crate, so `env!` here
    /// resolves to `device-sdk`; override this method so the identity
    /// reflects your crate (see `crates/device-plugin-pamas`).
    fn info() -> PluginInfo {
        PluginInfo {
            name: env!("CARGO_PKG_NAME").into(),
            version: env!("CARGO_PKG_VERSION").into(),
            abi: ABI.into(),
        }
    }

    /// Initial configuration: free-form text from `[device.wasm].options`
    /// (usually JSON; `"{}"` when not set). An error rejects the device.
    fn configure(&mut self, config: &str) -> Result<(), String>;

    /// One driver cycle: talk to the instrument, return tag updates.
    ///
    /// An empty list means "no new data"; an error puts the device into
    /// reconnect (the port is closed and the host retries with the
    /// `[device.reconnect]` policy, then calls `configure` again).
    fn poll(&mut self) -> Result<Vec<TagUpdate>, String>;
}

// ─── Tag update constructors ─────────────────────────────────────────────────

/// Numeric tag update with good quality.
pub fn tag_value(tag: &str, value: f64) -> TagUpdate {
    TagUpdate {
        tag: tag.into(),
        value,
        text: None,
        timestamp_ms: None,
        quality: Quality::Good,
    }
}

/// Text tag update (for `data_type = "string"` tags) with good quality.
/// The numeric projection is parsed from the text when possible.
pub fn tag_text(tag: &str, text: impl AsRef<str>) -> TagUpdate {
    let text = text.as_ref().to_string();
    let value = text
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    TagUpdate {
        tag: tag.into(),
        value,
        text: Some(text),
        timestamp_ms: None,
        quality: Quality::Good,
    }
}

/// Override the quality of an update.
pub fn with_quality(mut update: TagUpdate, quality: Quality) -> TagUpdate {
    update.quality = quality;
    update
}

/// Attach a source timestamp (unix, ms).
pub fn with_timestamp(mut update: TagUpdate, timestamp_ms: u64) -> TagUpdate {
    update.timestamp_ms = Some(timestamp_ms);
    update
}

// ─── Host imports ────────────────────────────────────────────────────────────

/// Diagnostic log at the debug level.
pub fn log_debug(message: impl AsRef<str>) {
    __bindings::prism::device::host::log(Level::Debug, message.as_ref());
}

/// Diagnostic log at the info level.
pub fn log_info(message: impl AsRef<str>) {
    __bindings::prism::device::host::log(Level::Info, message.as_ref());
}

/// Diagnostic log at the warn level.
pub fn log_warn(message: impl AsRef<str>) {
    __bindings::prism::device::host::log(Level::Warn, message.as_ref());
}

/// Diagnostic log at the error level.
pub fn log_error(message: impl AsRef<str>) {
    __bindings::prism::device::host::log(Level::Error, message.as_ref());
}

/// Host wall clock (unix), ms.
pub fn now_ms() -> u64 {
    __bindings::prism::device::host::now_ms()
}

/// Sleep for `ms` (the host clamps the duration).
pub fn sleep_ms(ms: u32) {
    __bindings::prism::device::host::sleep_ms(ms);
}

/// Write bytes to the port opened by the host.
pub fn serial_write(bytes: &[u8]) -> Result<(), String> {
    __bindings::prism::device::host::serial_write(bytes)
}

/// Read up to and including `delim`, or until the timeout.
/// `Ok(None)` - timeout (the instrument is silent), `Err` - line error.
pub fn serial_read_until(delim: u8, timeout_ms: u32) -> Result<Option<Vec<u8>>, String> {
    __bindings::prism::device::host::serial_read_until(delim, timeout_ms)
}

/// Bytes available in the port input buffer (no waiting).
pub fn serial_available() -> Result<u32, String> {
    __bindings::prism::device::host::serial_available()
}

/// Drop the port input buffer.
pub fn serial_clear_input() -> Result<(), String> {
    __bindings::prism::device::host::serial_clear_input()
}

// ─── Instance manager ────────────────────────────────────────────────────────

/// Object-safe facade over [`DevicePlugin`] for the instance slot: the public
/// trait cannot be used as `dyn` due to the `Default` supertrait
/// (`Default: Sized`), so `INSTANCE` holds an "erasing" wrapper.
trait ErasedDevice {
    fn configure(&mut self, config: &str) -> Result<(), String>;
    fn poll(&mut self) -> Result<Vec<TagUpdate>, String>;
}

impl<P: DevicePlugin> ErasedDevice for P {
    fn configure(&mut self, config: &str) -> Result<(), String> {
        <P as DevicePlugin>::configure(self, config)
    }

    fn poll(&mut self) -> Result<Vec<TagUpdate>, String> {
        <P as DevicePlugin>::poll(self)
    }
}

thread_local! {
    /// One device per WASM instance. Thread safety is not needed: an instance
    /// is single-threaded, and the host serializes calls.
    static INSTANCE: RefCell<Option<Box<dyn ErasedDevice>>> = const { RefCell::new(None) };
}

/// Plugin identity. Called by the generated `get-info`.
#[doc(hidden)]
pub fn __get_info<P: DevicePlugin>() -> PluginInfo {
    P::info()
}

/// Initial configuration: create the instance. On error the previous
/// instance (if any) is left untouched.
#[doc(hidden)]
pub fn __configure<P: DevicePlugin>(config: String) -> Result<(), String> {
    let mut plugin: Box<dyn ErasedDevice> = Box::new(P::default());
    plugin.configure(&config)?;
    INSTANCE.with(|cell| *cell.borrow_mut() = Some(plugin));
    Ok(())
}

/// One driver cycle. An error means "poll before configure" or a plugin error.
#[doc(hidden)]
pub fn __poll<P: DevicePlugin>() -> Result<Vec<TagUpdate>, String> {
    INSTANCE.with(|cell| match cell.borrow_mut().as_mut() {
        Some(plugin) => plugin.poll(),
        None => Err("poll before configure".into()),
    })
}

// ─── Entry point export ──────────────────────────────────────────────────────

/// Export the [`DevicePlugin`] implementation as the WASM component
/// `prism:device/device`.
///
/// Called once in the plugin crate:
///
/// ```ignore
/// # use device_sdk::{export_plugin, tag_value, DevicePlugin, TagUpdate};
/// # #[derive(Default)] struct Reader;
/// # impl DevicePlugin for Reader {
/// #     fn configure(&mut self, _config: &str) -> Result<(), String> { Ok(()) }
/// #     fn poll(&mut self) -> Result<Vec<TagUpdate>, String> { Ok(vec![tag_value("v", 1.0)]) }
/// # }
/// export_plugin!(Reader);
/// ```
#[macro_export]
macro_rules! export_plugin {
    ($plugin:ty) => {
        const _: () = {
            // Internal export carrier: the user type must have no naming
            // requirements other than implementing `DevicePlugin`.
            struct __PrismDeviceExport;

            impl $crate::__bindings::exports::prism::device::device::Guest for __PrismDeviceExport {
                fn get_info() -> $crate::PluginInfo {
                    $crate::__get_info::<$plugin>()
                }

                fn configure(
                    config: ::std::string::String,
                ) -> ::core::result::Result<(), ::std::string::String> {
                    $crate::__configure::<$plugin>(config)
                }

                fn poll()
                -> ::core::result::Result<::std::vec::Vec<$crate::TagUpdate>, ::std::string::String>
                {
                    $crate::__poll::<$plugin>()
                }
            }

    $crate::__bindings::export!(__PrismDeviceExport with_types_in $crate::__bindings);
        };
    };
}
