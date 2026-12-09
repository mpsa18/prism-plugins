//! Dialogue with the PAMAS S40 over host imports (WASM builds only).
//!
//! Tags receive the **arithmetic mean of the last three downloaded records**
//! (runs of the last sample): the device performs three runs per sample and
//! groups them under `Block N Number of Measurements 3` (the header is used
//! for diagnostics only); the plugin averages the channel counts and recomputes
//! the GOST 17216 class from the averaged counts and the sample volume
//! ([`crate::protocol`]).
//!
//! With `clear_after_download`, a successful publication also deletes the
//! records from the device memory (`ME`, the vendor's "Delete data in
//! memory") — the memory keeps only the fresh sample.

use device_sdk::{
    DevicePlugin, PluginInfo, TagUpdate, log_debug, log_info, log_warn, now_ms, serial_clear_input,
    serial_read_until, serial_write, tag_value,
};

use crate::protocol::{self, CHANNEL_COUNT, Measurement};

/// Short channel names (device column order, >2.00 … >200.00 µm).
const CHANNELS: [&str; CHANNEL_COUNT] = [
    "2um", "3um", "4um", "5um", "6um", "7um", "8um", "10um", "15um", "20um", "25um", "30um",
    "50um", "100um", "150um", "200um",
];

/// Cleanliness class tag (the field after `->`) — GOST 17216 integer (int).
const CLASS_TAG: &str = "class";
/// Measurement time tag — Unix seconds by the device clock (dword).
const TIME_TAG: &str = "timestamp";

/// Timeout of one device reply, ms (2 s by protocol).
const REPLY_TIMEOUT_MS: u32 = 2_000;
/// Overall download deadline, ms.
const DOWNLOAD_DEADLINE_MS: u64 = 30_000;
/// Timeout for the clear-memory command, ms — the same as `ReadTimeout` (3000)
/// in the vendor software.
const CLEAR_TIMEOUT_MS: u32 = 3_000;
/// Maximum rows per download (guards against a stream of garbage).
const MAX_ROWS: usize = 4_096;
/// How many consecutive polls the device may stay silent right after
/// connection before the line is considered dead and the host reopens the
/// port. After sleep the USB port may remain "open" but unresponsive: without
/// this counter `poll` would return Ok(empty) forever and reconnection would
/// never start. The threshold must cover a whole measurement: the profile
/// performs 3 runs of ~25 s each, and the device may not answer `MPN` during
/// that time. 60 polls at poll_interval_ms = 2000 with a 2 s reply timeout —
/// about 4 minutes.
const SILENT_POLLS_BEFORE_RECONNECT: u32 = 60;
/// The same for an already running device: silence after successful replies
/// indicates a stuck USB channel (port open, no data). The threshold is
/// longer: normal silence during a measurement must not break the session.
/// 120 polls — about 8 minutes.
const SILENT_POLLS_WHILE_READY: u32 = 120;
/// Fallback run count when the download has no block header
/// (`Block N Number of Measurements K`): normally the profile reports K itself
/// (1, 2, 3, 5, 7, …), and the plugin averages exactly that block.
const RUNS_PER_MEASUREMENT: usize = 3;

/// Counter driver; one state per device.
#[derive(Default)]
pub struct Pamas {
    /// Record count in the device memory at the last successful poll.
    last_count: Option<u64>,
    /// Offset of the device local time from UTC, minutes
    /// (`[device.wasm].options` → `{"tz_offset_min": 180}`).
    tz_offset_min: i64,
    /// Delete records from the device memory after every successful download
    /// (`[device.wasm].options` → `{"clear_after_download": true}`).
    clear_after_download: bool,
    /// Delete records when at least N measurements have accumulated in memory
    /// (`[device.wasm].options` → `{"clear_when_records_above": 900}`).
    /// Threshold clearing is a rare operation: the device memory resource is
    /// not spent on every test.
    clear_when_records_above: Option<u64>,
    /// The device has not answered `MPN` since `configure` yet.
    awaiting_first_reply: bool,
    /// Consecutive polls without an `MPN` reply (both before the first reply
    /// and after).
    silent_polls: u32,
}

impl DevicePlugin for Pamas {
    fn info() -> PluginInfo {
        PluginInfo {
            name: env!("CARGO_PKG_NAME").into(),
            version: env!("CARGO_PKG_VERSION").into(),
            abi: device_sdk::ABI.into(),
        }
    }

    fn configure(&mut self, config: &str) -> Result<(), String> {
        self.last_count = None;
        self.awaiting_first_reply = true;
        self.silent_polls = 0;
        self.tz_offset_min = protocol::parse_tz_offset_min(config);
        self.clear_after_download = protocol::parse_clear_after_download(config);
        self.clear_when_records_above = protocol::parse_clear_when_records_above(config);
        // Garbage left from the previous session (a line cut mid-way).
        let _ = serial_clear_input();
        log_info(format!(
            "PAMAS S40 reader configured (tz_offset_min={}, clear_after_download={}, \
             clear_when_records_above={:?})",
            self.tz_offset_min, self.clear_after_download, self.clear_when_records_above
        ));
        Ok(())
    }

    fn poll(&mut self) -> Result<Vec<TagUpdate>, String> {
        let Some(count) = query_count()? else {
            // The device is silent: it may be busy measuring. But if the
            // silence drags on, the line is considered dead and the host
            // closes/reopens the port. Previously this rule applied only until
            // the first reply: after sleep/failure the USB port stayed "open",
            // `poll` returned Ok(empty) forever, the status stuck in error, and
            // a new measurement was lost.
            self.silent_polls = self.silent_polls.saturating_add(1);
            let limit = if self.awaiting_first_reply {
                SILENT_POLLS_BEFORE_RECONNECT
            } else {
                SILENT_POLLS_WHILE_READY
            };
            if self.silent_polls >= limit {
                return Err(format!(
                    "device did not answer MPN in {} polls; reconnecting",
                    self.silent_polls
                ));
            }
            return Ok(Vec::new());
        };
        self.awaiting_first_reply = false;
        self.silent_polls = 0;
        // First poll after start: only remember the record count, download
        // nothing. Otherwise `DL M` at startup opens the "download results…"
        // window on the device with a timeout; wait for a new measurement
        // specifically.
        let Some(previous) = self.last_count else {
            self.last_count = Some(count);
            log_debug(format!(
                "baseline: {count} record(s) in memory, waiting for a new measurement"
            ));
            return Ok(Vec::new());
        };
        // Download only when the memory changed. No periodic re-downloads
        // "just in case": every download opens the "download results…" window
        // on the device, annoys the operator while idle and provokes timeouts.
        // A memory clear is simply noted (the counter dropped).
        if count == 0 {
            if previous != 0 {
                log_debug("memory cleared, waiting for a new measurement");
                self.last_count = Some(0);
            }
            return Ok(Vec::new());
        }
        if count == previous {
            return Ok(Vec::new());
        }
        // The memory changed — download and average the last records (runs of
        // the last sample).
        let Some(download) = download()? else {
            // Handshake failed — retry on the next poll.
            return Ok(Vec::new());
        };
        self.last_count = Some(count);
        let rows = &download.rows;
        // How many runs arrived in the current sample: the boundary is the
        // block header (`Block N Number of Measurements K`). K differs between
        // profiles (1, 2, 3, 5, 7, …), so the fixed three is only a fallback
        // when the download has no header.
        let runs_count = match download.last_block_declared {
            Some(declared) => {
                if download.last_block_runs == 0 {
                    log_warn(format!(
                        "last block declares {declared} measurement(s), but no rows were parsed"
                    ));
                    return Ok(Vec::new());
                }
                if declared != download.last_block_runs {
                    log_warn(format!(
                        "last block declares {declared} measurement(s), but {} parsed",
                        download.last_block_runs
                    ));
                }
                download.last_block_runs
            }
            None => {
                log_warn(
                    "no block header in the download; using the fallback run count (last 3 rows)",
                );
                RUNS_PER_MEASUREMENT.min(rows.len())
            }
        };
        let runs = &rows[rows.len().saturating_sub(runs_count)..];
        let Some(measurement) = protocol::average_measurements(runs) else {
            log_warn(format!(
                "download finished but no measurement rows parsed (count={count}); \
                 check the wire format against the device output"
            ));
            return Ok(Vec::new());
        };
        log_info(format!(
            "new measurement: {} (memory {count}, rows {}, runs {})",
            measurement.timestamp_text(),
            download.rows.len(),
            runs.len()
        ));
        let updates = updates(&measurement, download.volume_ml, self.tz_offset_min);
        // Memory clear: either explicit "after every download", or by the fill
        // threshold (for example, 900 of 1030 measurements). The records are
        // already in the tag updates: a clear failure does not cancel
        // publication — the device memory will be handled on the next poll.
        let occupied = download.rows.len() as u64;
        let clear_reason = if self.clear_after_download {
            Some("clear_after_download".to_string())
        } else {
            self.clear_when_records_above
                .filter(|limit| occupied >= *limit)
                .map(|limit| format!("memory {occupied} >= threshold {limit}"))
        };
        if let Some(reason) = clear_reason {
            log_info(format!("clearing device memory: {reason}"));
            if let Err(err) = clear_memory() {
                log_warn(format!("memory clear failed: {err}"));
            }
        }
        Ok(updates)
    }
}

/// `MPN` — record count in memory. `Ok(None)` — the device is silent
/// (timeout).
fn query_count() -> Result<Option<u64>, String> {
    // As in the working script: ID/MPN are sent without a checksum.
    serial_write(b"MPN\r")?;
    let deadline = now_ms().saturating_add(u64::from(REPLY_TIMEOUT_MS));
    loop {
        let remaining = deadline.saturating_sub(now_ms());
        if remaining == 0 {
            return Ok(None);
        }
        let Some(line) = read_line(remaining as u32)? else {
            return Ok(None);
        };
        if line.is_empty() {
            continue;
        }
        // Raw reply to the debug log (wire-format diagnostics on the bench).
        log_debug(format!("MPN rx: {line:?}"));
        // A measurement line arriving at the wrong moment is not an MPN reply.
        if line.contains('/') || line.contains(':') {
            log_debug(format!("MPN: unexpected line {line:?}"));
            continue;
        }
        let reply = protocol::strip_checksum(&line);
        if let Some(count) = parse_count(reply) {
            log_debug(format!("MPN -> {count}"));
            return Ok(Some(count));
        }
        log_debug(format!("MPN: unexpected reply {line:?}"));
    }
}

/// MPN reply — a short number (`3` or `MPN 3`) so it cannot be confused with
/// garbage.
fn parse_count(reply: &str) -> Option<u64> {
    let tokens: Vec<&str> = reply.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 2 {
        return None;
    }
    tokens.iter().find_map(|t| t.parse::<u64>().ok())
}

/// Delete all records from the device memory — `ME` (the vendor command
/// "Delete data in memory"; recovered from the IL of `S40_Download2.exe`,
/// method `deleteData()`). The frame is built like `DL M`, with a checksum:
/// `ME<0146>`; the device replies `!<0033>`, and the software mirrors the
/// reply with the same frame. The reply is only logged: its format may differ
/// between firmware versions.
fn clear_memory() -> Result<(), String> {
    let command = protocol::with_checksum("ME");
    let handshake = protocol::with_checksum("!");
    log_debug(format!("memory clear: sending {command}"));
    serial_write(format!("{command}\r").as_bytes())?;
    match read_line(CLEAR_TIMEOUT_MS)? {
        Some(line) if line == handshake => {
            serial_write(format!("{handshake}\r").as_bytes())?;
            log_info(format!("device memory cleared ({command})"));
        }
        Some(line) => log_warn(format!("memory clear: unexpected response {line:?}")),
        None => log_warn(format!(
            "memory clear: no answer to {command}; records stay in memory"
        )),
    }
    Ok(())
}

/// Result of a device memory download.
struct Download {
    /// All parsed measurement rows (in download order).
    rows: Vec<Measurement>,
    /// Sample volume from the last `MeasVolume:` header (for the GOST class).
    volume_ml: Option<f64>,
    /// Actual number of measurement rows in the last block (current sample).
    last_block_runs: usize,
    /// Run count declared in the last block header.
    last_block_declared: Option<usize>,
}

/// Full memory download: `DL M<0253>` → `!<0033>` → rows with `!` → `!mea`.
///
/// `Ok(None)` — the handshake failed (device busy);
/// `Ok(Some(download))` — the download completed (rows may be empty).
fn download() -> Result<Option<Download>, String> {
    serial_write(format!("{}\r", protocol::with_checksum("DL M")).as_bytes())?;
    if !wait_handshake()? {
        return Ok(None);
    }
    serial_write(format!("{}\r", protocol::with_checksum("!")).as_bytes())?;

    let deadline = now_ms().saturating_add(DOWNLOAD_DEADLINE_MS);
    let mut parser = protocol::DownloadParser::default();
    loop {
        if parser.rows.len() >= MAX_ROWS {
            log_warn(format!("download row limit reached ({MAX_ROWS})"));
            break;
        }
        let remaining = deadline.saturating_sub(now_ms());
        if remaining == 0 {
            log_warn("download deadline reached");
            break;
        }
        let Some(line) = read_line(remaining.min(u64::from(REPLY_TIMEOUT_MS)) as u32)? else {
            // Silence: end of download or a broken link — stop in both cases.
            break;
        };
        if line.starts_with("!mea") {
            // Final session acknowledgement: the vendor software replies `!`
            // to the `!mea ` line (method `readResult`); the device ignores the
            // acknowledgement — the next command replies immediately (verified
            // by a trace).
            serial_write(b"!\r")?;
            break;
        }
        // Raw device line to the debug log (wire-format diagnostics on the
        // bench).
        log_debug(format!("rx: {line:?}"));
        // Block headers and device messages are acknowledged just like
        // measurement rows (a bare `!`).
        match parser.push_line(&line) {
            protocol::DownloadLine::BlockHeader(expected) => {
                log_debug(format!("block header: {expected} measurement(s)"));
            }
            protocol::DownloadLine::Volume(volume) => {
                log_debug(format!("MeasVolume: {volume} ml"));
            }
            protocol::DownloadLine::Measurement => {}
            protocol::DownloadLine::Other => {
                if !line.is_empty() {
                    log_debug(format!("skip line: {line:?}"));
                }
            }
        }
        // Acknowledge every accepted line (a bare `!`).
        serial_write(b"!\r")?;
    }
    Ok(Some(Download {
        rows: parser.rows,
        volume_ml: parser.volume_ml,
        last_block_runs: parser.last_block_runs,
        last_block_declared: parser.last_block_declared,
    }))
}

/// Wait for the `!` handshake to `DL M`. `Ok(false)` — the device is silent.
fn wait_handshake() -> Result<bool, String> {
    let deadline = now_ms().saturating_add(u64::from(REPLY_TIMEOUT_MS));
    loop {
        let remaining = deadline.saturating_sub(now_ms());
        if remaining == 0 {
            return Ok(false);
        }
        let Some(line) = read_line(remaining as u32)? else {
            return Ok(false);
        };
        if line.contains('!') {
            return Ok(true);
        }
        log_debug(format!("handshake: unexpected line {line:?}"));
    }
}

/// Reply line (up to `\r`) without the terminator; `Ok(None)` — timeout.
fn read_line(timeout_ms: u32) -> Result<Option<String>, String> {
    match serial_read_until(b'\r', timeout_ms)? {
        Some(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            Ok(Some(text.trim_end_matches(['\r', '\n']).trim().to_string()))
        }
        None => Ok(None),
    }
}

/// Tag updates for one measurement record. `class` is a GOST 17216 integer
/// ("00" is stored as 0, 18 is ">17"), `timestamp` is Unix seconds by the
/// device clock (`dword`); the device clock is treated as UTC plus
/// `tz_offset_min` from `[device.wasm].options`.
fn updates(m: &Measurement, volume_ml: Option<f64>, tz_offset_min: i64) -> Vec<TagUpdate> {
    // NaN/±Inf are not published to tags: averages must be numbers (NaN = 0),
    // otherwise SCADA/scripts receive empty or corrupt averages.
    fn finite_or_zero(value: f64) -> f64 {
        if value.is_finite() { value } else { 0.0 }
    }
    let mut out = Vec::with_capacity(CHANNEL_COUNT + 2);
    for (name, value) in CHANNELS.iter().zip(m.counts.iter()) {
        out.push(tag_value(name, finite_or_zero(*value as f64)));
    }
    // The device does not transmit the class on the line (the PAMAS software
    // appends it to the download). If a row does arrive with a class (format
    // `… -> 11`), use it; otherwise compute it per GOST 17216 from the counts
    // and the sample volume.
    let class = match protocol::class_value(m.class.as_deref()) {
        Some(value) => Some(value as i32),
        None => match volume_ml {
            Some(volume) if volume > 0.0 => {
                let computed = protocol::gost17216_class(&m.counts, volume);
                if computed >= -1 {
                    Some(computed)
                } else {
                    log_warn("GOST 17216 class is undefined; tag skipped");
                    None
                }
            }
            _ => {
                log_warn("no MeasVolume in the download; GOST 17216 class is skipped");
                None
            }
        },
    };
    if let Some(value) = class {
        // Class "00" (internal -1) is indistinguishable from "0" in an int
        // tag — store 0.
        let value = if value == -1 { 0 } else { value };
        out.push(tag_value(CLASS_TAG, f64::from(value)));
    }
    let timestamp_s = m.timestamp_unix_s() + tz_offset_min * 60;
    out.push(tag_value(TIME_TAG, finite_or_zero(timestamp_s as f64)));
    out
}

device_sdk::export_plugin!(Pamas);
