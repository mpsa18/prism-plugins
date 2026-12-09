//! Pure PAMAS S40 protocol logic: checksum, frames, measurement row parsing.
//! Independent of WASM and the host — tested natively.
//!
//! Sources: the PAMAS S40 download protocol notes and a real device download
//! (measurement rows like
//! `07/23/2026	09:27:15	55427	…	0	->	11`).

/// Number of measurement channels of the device (>2.00 … >200.00 µm).
pub const CHANNEL_COUNT: usize = 16;

/// One measurement record from the device memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measurement {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Accumulated counts by channel in device order.
    pub counts: [u64; CHANNEL_COUNT],
    /// Cleanliness class — the field after `->` as is (GOST 17216 etc.);
    /// kept as a string to preserve non-numeric variants (ISO 4406 `x/y/z`).
    pub class: Option<String>,
}

impl Measurement {
    /// Normalized timestamp "YYYY-MM-DD HH:MM:SS" (device clock).
    pub fn timestamp_text(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// Unix time of the measurement in seconds, treating the device clock as
    /// UTC; the device local offset is added by the caller (`tz_offset_min`).
    pub fn timestamp_unix_s(&self) -> i64 {
        days_from_civil(self.year as i64, self.month as i64, self.day as i64) * 86_400
            + self.hour as i64 * 3_600
            + self.minute as i64 * 60
            + self.second as i64
    }
}

/// Arithmetic mean of the runs of one sample (the last downloaded records).
///
/// The number of runs differs between profiles (1, 2, 3, 5, 7, …): the
/// boundary of the last sample is set by the `Block N Number of Measurements K`
/// header — [`DownloadParser`] parses it, and the driver averages exactly that
/// block. Counts are averaged per channel independently and rounded to the
/// nearest integer; the time is taken from the last run (measurement end).
/// The class stays the device-reported one only if all runs reported the same
/// value; otherwise `None` — it is recomputed from the averaged counts and the
/// sample volume (`gost17216_class`).
///
/// `None` — the run list is empty.
pub fn average_measurements(rows: &[Measurement]) -> Option<Measurement> {
    let last = rows.last()?;
    let divisor = rows.len() as u128;
    let mut counts = [0u64; CHANNEL_COUNT];
    for (channel, slot) in counts.iter_mut().enumerate() {
        let sum: u128 = rows.iter().map(|row| u128::from(row.counts[channel])).sum();
        // Integer division rounded to the nearest.
        *slot = ((sum + divisor / 2) / divisor) as u64;
    }
    let first_class = rows.first().and_then(|row| row.class.as_deref());
    let agreed = rows.iter().all(|row| row.class.as_deref() == first_class);
    let class = if agreed {
        first_class.map(str::to_string)
    } else {
        None
    };
    Some(Measurement {
        year: last.year,
        month: last.month,
        day: last.day,
        hour: last.hour,
        minute: last.minute,
        second: last.second,
        counts,
        class,
    })
}

/// Cleanliness class from a measurement row as an integer (GOST 17216).
/// `ISO 4406` (`x/y/z`) cannot be represented as an integer — `None`.
pub fn class_value(class: Option<&str>) -> Option<u32> {
    class?.trim().parse::<u32>().ok()
}

/// GOST 17216-2001 Table 1 exactly as the device software uses it
/// (`S40_Download2.NormGOST17216.m_table_100ml_AC_table1`, recovered from the
/// IL of the vendor build).
///
/// Row `r` — class `r − 1` (row 0 → "00"); columns 2..7 — size bands
/// (2, 5], (5, 10], (10, 25], (25, 50], (50, 100], (100, 200] µm.
/// The value is the allowed particle count per 100 ml; `-2` — the band is not
/// normalized for this class and all subsequent ones.
const GOST17216_TABLE1: [[i32; 8]; 19] = [
    [800, 400, 32, 8, 4, 1, 0, -1],
    [1600, 800, 63, 16, 8, 2, 0, 0],
    [-2, 1600, 125, 32, 16, 3, 0, 0],
    [-2, -2, 250, 63, 32, 4, 1, 0],
    [-2, -2, -2, 125, 63, 8, 2, 0],
    [-2, -2, -2, 250, 125, 12, 3, 0],
    [-2, -2, -2, 500, 250, 25, 4, 1],
    [-2, -2, -2, 1000, 500, 50, 6, 2],
    [-2, -2, -2, 2000, 1000, 100, 12, 4],
    [-2, -2, -2, 4000, 2000, 200, 25, 6],
    [-2, -2, -2, 8000, 4000, 400, 50, 12],
    [-2, -2, -2, 16000, 8000, 800, 100, 25],
    [-2, -2, -2, 31500, 16000, 1600, 200, 50],
    [-2, -2, -2, 63000, 31500, 3150, 400, 100],
    [-2, -2, -2, -2, 63000, 6300, 800, 200],
    [-2, -2, -2, -2, 125000, 12500, 1600, 400],
    [-2, -2, -2, -2, -2, 25000, 3150, 800],
    [-2, -2, -2, -2, -2, 50000, 6300, 1600],
    [-2, -2, -2, -2, -2, -2, 12500, 3150],
];

/// GOST 17216 bands: indices of the lower and upper threshold channels
/// (`counts`) for columns 2..7 of the table above.
const GOST17216_BANDS: [(usize, usize); 6] = [
    (0, 3),   // (2, 5]
    (3, 7),   // (5, 10]
    (7, 10),  // (10, 25]
    (10, 12), // (25, 50]
    (12, 13), // (50, 100]
    (13, 15), // (100, 200]
];

/// GOST 17216-2001 cleanliness class — the same calculation the device
/// software performs: for each size band take the differential count
/// (`counts[lower] - counts[upper]`), normalize to 100 ml by the sample
/// volume, find the first table row where the count does not exceed the limit;
/// the result is the maximum across bands.
///
/// Values: `-1` — class "00", `0..=17` — the class, `18` — ">17" (beyond the
/// scale), `-3` — undefined (volume ≤ 0 or all bands outside the table; not
/// reachable on real data — the (100, 200] band always yields a result).
pub fn gost17216_class(counts: &[u64; CHANNEL_COUNT], volume_ml: f64) -> i32 {
    if !(volume_ml > 0.0) {
        return -3;
    }
    let mut result = -3i32;
    for (band, &(lo, hi)) in GOST17216_BANDS.iter().enumerate() {
        let column = band + 2;
        let diff = counts[lo] as i64 - counts[hi] as i64;
        let per_100_ml = (diff * 100) as f64 / volume_ml;
        let mut class = -3i32;
        for (row, limits) in GOST17216_TABLE1.iter().enumerate() {
            let limit = limits[column];
            if limit == -2 {
                // The band is not normalized: it contributes nothing to the
                // class.
                break;
            }
            if per_100_ml > f64::from(limit) {
                if row == GOST17216_TABLE1.len() - 1 && class == -3 {
                    class = 18; // Beyond the table — ">17".
                }
                continue;
            }
            class = row as i32 - 1;
            break;
        }
        if class > result {
            result = class;
        }
    }
    result
}

/// `MeasVolume: 10.0` from the download stream — sample volume in ml. `None`
/// if the line is not about volume or the number cannot be parsed; values ≤ 0
/// are rejected (the device software does not compute a class for them). The
/// fractional separator is a dot or a comma; the tail ("ml" etc.) is dropped.
pub fn parse_meas_volume(line: &str) -> Option<f64> {
    let rest = line.split_once("MeasVolume:")?.1.trim();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ','))
        .unwrap_or(rest.len());
    let mut number = rest[..end].to_string();
    if number.contains('.') {
        number.retain(|c| c != ',');
    } else {
        number = number.replace(',', ".");
    }
    let value: f64 = number.parse().ok()?;
    (value > 0.0).then_some(value)
}

/// Run count from the download block header:
/// `Block 1\t Number of Measurements 3`.
///
/// The header line is parsed by words, not by exact text: different firmware
/// profiles use different separators (tabs, multiple spaces, `:` after
/// `Measurements`, NBSP), and a checksum `<dddd>` may be appended to the tail,
/// as on measurement rows. `None` — not a block header or zero runs.
pub fn parse_block_header(line: &str) -> Option<usize> {
    let line = strip_checksum(line);
    // Treat any non-ASCII separator (including an invalid cp1251 byte, which
    // `from_utf8_lossy` turns into U+FFFD) as a space: header words stay
    // intact and `number of measurements` is found regardless of the actual
    // separators.
    let words: Vec<String> = line
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if !words.iter().any(|word| word == "block") {
        return None;
    }
    let at = words
        .windows(3)
        .position(|w| w[0] == "number" && w[1] == "of" && w[2] == "measurements")?;
    words[at + 3..]
        .iter()
        .find_map(|word| word.parse::<usize>().ok())
        .filter(|count| *count > 0)
}

/// Result of parsing one memory download line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DownloadLine {
    /// Block header: the declared number of measurements in the sample.
    BlockHeader(usize),
    /// Sample volume, ml.
    Volume(f64),
    /// Measurement row (stored in the accumulator).
    Measurement,
    /// Other lines (column headers, messages, empty).
    Other,
}

/// Accumulator for the device memory download stream.
///
/// Splits lines into measurements and remembers the last block boundary: it
/// tells the driver how many runs arrived in the current sample (the device
/// writes this number in the `Block N Number of Measurements K` header, but K
/// differs between profiles — 1, 2, 3, 5, 7, …).
#[derive(Debug, Default)]
pub struct DownloadParser {
    /// Recognized measurement rows in download order.
    pub rows: Vec<Measurement>,
    /// Sample volume from the last `MeasVolume:` header.
    pub volume_ml: Option<f64>,
    /// Actual number of measurement rows after the last block header.
    pub last_block_runs: usize,
    /// Run count declared in the last header (for validation).
    pub last_block_declared: Option<usize>,
}

impl DownloadParser {
    /// Parse one download line (without the final `!mea`).
    pub fn push_line(&mut self, line: &str) -> DownloadLine {
        if let Some(declared) = parse_block_header(line) {
            self.last_block_declared = Some(declared);
            self.last_block_runs = 0;
            return DownloadLine::BlockHeader(declared);
        }
        if let Some(volume) = parse_meas_volume(line) {
            self.volume_ml = Some(volume);
            return DownloadLine::Volume(volume);
        }
        if let Some(measurement) = parse_measurement(line) {
            self.rows.push(measurement);
            self.last_block_runs += 1;
            return DownloadLine::Measurement;
        }
        DownloadLine::Other
    }
}

/// Number of days from 1970-01-01 to `y-m-d` (Howard Hinnant's
/// `days_from_civil` algorithm; years 2000–2099, the range is validated by
/// date parsing).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Device local time offset from UTC in minutes from the plugin options
/// (`[device.wasm].options`, free-form JSON): `{"tz_offset_min": 180}`.
/// Missing key or garbage — 0 (the device clock is treated as UTC).
/// The value is clamped to the real timezone range ±14 hours.
pub fn parse_tz_offset_min(options: &str) -> i64 {
    const KEY: &str = "\"tz_offset_min\"";
    let Some(key) = options.find(KEY) else {
        return 0;
    };
    let rest = &options[key + KEY.len()..];
    let Some(colon) = rest.find(':') else {
        return 0;
    };
    let rest = rest[colon + 1..].trim_start();
    let (sign, digits) = match rest.as_bytes().first() {
        Some(b'-') => (-1i64, &rest[1..]),
        Some(b'+') => (1i64, &rest[1..]),
        _ => (1i64, rest),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 {
        return 0;
    }
    let value: i64 = digits[..end].parse().unwrap_or(0);
    (sign * value).clamp(-14 * 60, 14 * 60)
}

/// "Delete records from the device memory after download" flag from the
/// plugin options (`[device.wasm].options`, free-form JSON):
/// `{"clear_after_download": true}`. Missing key or garbage — `false`:
/// the device memory is left untouched unless explicitly requested.
pub fn parse_clear_after_download(options: &str) -> bool {
    const KEY: &str = "\"clear_after_download\"";
    let Some(key) = options.find(KEY) else {
        return false;
    };
    let rest = &options[key + KEY.len()..];
    let Some(colon) = rest.find(':') else {
        return false;
    };
    rest[colon + 1..].trim_start().starts_with("true")
}

/// Memory fill threshold from the plugin options (`[device.wasm].options`,
/// free-form JSON): `{"clear_when_records_above": 900}` — delete records
/// after a download when at least N measurements have accumulated in memory.
/// `None` — no threshold set (memory is not cleared by fill level).
pub fn parse_clear_when_records_above(options: &str) -> Option<u64> {
    const KEY: &str = "\"clear_when_records_above\"";
    let key = options.find(KEY)?;
    let rest = &options[key + KEY.len()..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let value: u64 = rest[..end].parse().ok()?;
    (value > 0).then_some(value)
}

/// PAMAS checksum: sum of the body bytes modulo 10000
/// (`DL M` → 253, `!` → 33).
pub fn checksum_sum10000(body: &[u8]) -> u16 {
    (body.iter().map(|b| u32::from(*b)).sum::<u32>() % 10_000) as u16
}

/// Command frame with the checksum: `DL M` → `DL M<0253>`.
pub fn with_checksum(body: &str) -> String {
    format!("{body}<{:04}>", checksum_sum10000(body.as_bytes()))
}

/// Strip the trailing checksum like `<0253>` from a reply line (if present).
pub fn strip_checksum(line: &str) -> &str {
    let t = line.trim_end();
    if t.len() < 6 {
        return t;
    }
    let bytes = t.as_bytes();
    let tail = &bytes[t.len() - 5..t.len() - 1];
    if bytes[t.len() - 6] == b'<'
        && bytes[t.len() - 1] == b'>'
        && tail.iter().all(u8::is_ascii_digit)
    {
        return t[..t.len() - 6].trim_end();
    }
    t
}

/// Parse a measurement row. Tolerant to separators (tab/spaces) and to the
/// trailing checksum; header lines and device messages return `None`.
pub fn parse_measurement(line: &str) -> Option<Measurement> {
    let line = strip_checksum(line);
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.len() < CHANNEL_COUNT + 2 {
        return None;
    }
    let (date, time, mut i) = find_datetime(&tokens)?;

    // After the time — consecutive integers (counts), then `->` and the class.
    let mut counts: Vec<u64> = Vec::with_capacity(CHANNEL_COUNT);
    let mut class: Option<String> = None;
    while i < tokens.len() {
        let token = tokens[i];
        if token == "->" {
            class = tokens.get(i + 1).map(|t| (*t).to_string());
            break;
        }
        match token.parse::<u64>() {
            Ok(value) => counts.push(value),
            Err(_) => break,
        }
        i += 1;
    }
    if counts.len() < CHANNEL_COUNT {
        return None;
    }
    // Variant without `->`: treat the extra number after the channels as the
    // class.
    if class.is_none() && counts.len() > CHANNEL_COUNT {
        class = counts[CHANNEL_COUNT..].last().map(u64::to_string);
    }
    counts.truncate(CHANNEL_COUNT);

    let mut channels = [0u64; CHANNEL_COUNT];
    channels.copy_from_slice(&counts);
    Some(Measurement {
        year: date.0,
        month: date.1,
        day: date.2,
        hour: time.0,
        minute: time.1,
        second: time.2,
        counts: channels,
        class,
    })
}

type Date = (u16, u8, u8);
type Time = (u8, u8, u8);

/// The first pair "date HH:MM:SS"; returns the position after the time.
fn find_datetime(tokens: &[&str]) -> Option<(Date, Time, usize)> {
    for i in 0..tokens.len().saturating_sub(1) {
        if let (Some(date), Some(time)) = (parse_date(tokens[i]), parse_time(tokens[i + 1])) {
            return Some((date, time, i + 2));
        }
    }
    None
}

/// `MM/DD/YYYY` (as in the trace) or `DD.MM.YYYY`; month/day are swapped if
/// the first number is greater than 12.
fn parse_date(token: &str) -> Option<Date> {
    let parts: Vec<&str> = token.split(['/', '.']).collect();
    if parts.len() != 3 || parts[2].len() != 4 {
        return None;
    }
    let a: u32 = parts[0].parse().ok()?;
    let b: u32 = parts[1].parse().ok()?;
    let year: u32 = parts[2].parse().ok()?;
    if !(1..=31).contains(&a) || !(1..=31).contains(&b) || !(2000..=2099).contains(&year) {
        return None;
    }
    // 07/23/2026 — the first number is the month; 23.07.2026 — the first
    // number is the day.
    let (month, day) = if a > 12 { (b, a) } else { (a, b) };
    if month > 12 {
        return None;
    }
    Some((year as u16, month as u8, day as u8))
}

/// `HH:MM:SS`.
fn parse_time(token: &str) -> Option<Time> {
    let parts: Vec<&str> = token.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let hour: u32 = parts[0].parse().ok()?;
    let minute: u32 = parts[1].parse().ok()?;
    let second: u32 = parts[2].parse().ok()?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some((hour as u8, minute as u8, second as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three real rows from the bench download (tab separators).
    const ROW_1: &str = "07/23/2026\t09:27:15\t55427\t29691\t16348\t9390\t5675\t3608\t2331\t1083\t214\t60\t17\t9\t1\t0\t0\t0\t->\t11";
    const ROW_2: &str = "07/23/2026\t09:27:40\t56482\t30534\t16819\t9755\t5908\t3747\t2433\t1126\t218\t64\t18\t7\t1\t0\t0\t0\t->\t11";
    const ROW_3: &str = "07/23/2026\t09:28:05\t57775\t31640\t17557\t10196\t6295\t4049\t2680\t1258\t262\t82\t32\t9\t0\t0\t0\t0\t->\t11";

    #[test]
    fn checksum_matches_known_frames() {
        assert_eq!(with_checksum("DL M"), "DL M<0253>");
        assert_eq!(with_checksum("!"), "!<0033>");
        assert_eq!(checksum_sum10000(b"DL M"), 253);
    }

    #[test]
    fn strip_checksum_only_trailing_4_digits() {
        assert_eq!(strip_checksum("3<0253>"), "3");
        assert_eq!(strip_checksum("5"), "5");
        assert_eq!(strip_checksum("!mea<9999>"), "!mea");
        assert_eq!(strip_checksum("abc<12>"), "abc<12>");
        assert_eq!(strip_checksum("x<0253> "), "x");
    }

    #[test]
    fn parses_real_measurement_rows() {
        let m = parse_measurement(ROW_1).expect("row 1");
        assert_eq!((m.year, m.month, m.day), (2026, 7, 23));
        assert_eq!((m.hour, m.minute, m.second), (9, 27, 15));
        assert_eq!(m.counts[0], 55427);
        assert_eq!(m.counts[15], 0);
        assert_eq!(m.class.as_deref(), Some("11"));
        assert_eq!(m.timestamp_text(), "2026-07-23 09:27:15");
        assert_eq!(m.timestamp_unix_s(), 1_784_798_835);

        let m = parse_measurement(ROW_2).expect("row 2");
        assert_eq!(m.counts[0], 56482);
        assert_eq!(m.counts[8], 218);

        let m = parse_measurement(ROW_3).expect("row 3");
        assert_eq!(m.counts[0], 57775);
        assert_eq!(m.counts[11], 9);
        assert_eq!(m.class.as_deref(), Some("11"));
        assert_eq!(m.timestamp_text(), "2026-07-23 09:28:05");
        assert_eq!(m.timestamp_unix_s(), 1_784_798_885);
    }

    #[test]
    fn class_is_an_integer_or_none() {
        assert_eq!(class_value(Some("11")), Some(11));
        assert_eq!(class_value(Some(" 9 ")), Some(9));
        // ISO 4406 x/y/z cannot be represented by a single integer.
        assert_eq!(class_value(Some("18/16/13")), None);
        assert_eq!(class_value(None), None);
    }

    /// "16 channels → class (GOST 17216)" pairs from a real device download
    /// (`Result.txt`): the class was set by the PAMAS S40_Download2 software.
    /// Sample volume 10.0 ml; 18 means ">17" in the download.
    #[test]
    fn gost_class_matches_the_vendor_software() {
        const CASES: [([u64; CHANNEL_COUNT], i32); 25] = [
            (
                [
                    55427, 29691, 16348, 9390, 5675, 3608, 2331, 1083, 214, 60, 17, 9, 1, 0, 0, 0,
                ],
                11,
            ),
            (
                [
                    56482, 30534, 16819, 9755, 5908, 3747, 2433, 1126, 218, 64, 18, 7, 1, 0, 0, 0,
                ],
                11,
            ),
            (
                [
                    57775, 31640, 17557, 10196, 6295, 4049, 2680, 1258, 262, 82, 32, 9, 0, 0, 0, 0,
                ],
                11,
            ),
            (
                [
                    428941, 299559, 195055, 123832, 78866, 50542, 32837, 14677, 3318, 1245, 607,
                    348, 65, 5, 0, 0,
                ],
                13,
            ),
            (
                [
                    429730, 299844, 195274, 123911, 78846, 50636, 33125, 14793, 3550, 1315, 640,
                    356, 68, 7, 0, 0,
                ],
                13,
            ),
            (
                [
                    429473, 300051, 195326, 124233, 79232, 50770, 33199, 15038, 3509, 1368, 670,
                    383, 61, 3, 0, 0,
                ],
                13,
            ),
            (
                [
                    89527, 64335, 43857, 29673, 20846, 15346, 11845, 8153, 5512, 4716, 4305, 3948,
                    2949, 1757, 826, 364,
                ],
                18,
            ),
            (
                [
                    421930, 293468, 188314, 117016, 72717, 45556, 29025, 12459, 2630, 928, 436,
                    243, 49, 4, 1, 1,
                ],
                14,
            ),
            (
                [
                    421726, 292270, 187371, 116018, 71691, 44983, 28431, 11994, 2451, 892, 432,
                    238, 47, 4, 1, 0,
                ],
                14,
            ),
            (
                [
                    421978, 292515, 187357, 115839, 71610, 44582, 28123, 11727, 2308, 803, 401,
                    216, 23, 3, 0, 0,
                ],
                14,
            ),
            (
                [
                    418460, 289215, 184294, 113506, 69699, 43075, 26950, 11033, 1962, 645, 295,
                    158, 19, 2, 0, 0,
                ],
                14,
            ),
            (
                [
                    417219, 288300, 184273, 113311, 70064, 43348, 27073, 11099, 2005, 660, 278,
                    143, 18, 1, 0, 0,
                ],
                14,
            ),
            (
                [
                    416587, 288689, 184456, 113901, 70420, 43374, 27177, 11031, 1979, 635, 279,
                    131, 12, 0, 0, 0,
                ],
                14,
            ),
            (
                [
                    417514, 288131, 183143, 112515, 69046, 42173, 26063, 10323, 1669, 450, 175, 79,
                    9, 1, 0, 0,
                ],
                14,
            ),
            (
                [
                    419542, 289777, 184134, 112854, 68931, 42224, 25975, 10186, 1624, 427, 177, 96,
                    18, 0, 0, 0,
                ],
                14,
            ),
            (
                [
                    419370, 289712, 184361, 113470, 69441, 42250, 26064, 10289, 1660, 440, 168, 71,
                    8, 0, 0, 0,
                ],
                14,
            ),
            (
                [
                    60244, 26337, 12672, 7031, 4458, 2948, 2065, 1168, 411, 176, 98, 55, 7, 0, 0, 0,
                ],
                12,
            ),
            (
                [
                    59074, 26127, 12726, 7249, 4620, 3176, 2275, 1304, 462, 199, 101, 58, 16, 4, 1,
                    0,
                ],
                12,
            ),
            (
                [
                    58624, 25956, 12686, 7205, 4664, 3164, 2267, 1309, 453, 193, 100, 53, 6, 0, 0,
                    0,
                ],
                12,
            ),
            (
                [
                    39873, 15910, 7106, 3908, 2428, 1539, 1096, 587, 198, 106, 50, 27, 4, 2, 0, 0,
                ],
                12,
            ),
            (
                [
                    39451, 15349, 6824, 3743, 2339, 1567, 1097, 609, 217, 97, 46, 26, 4, 0, 0, 0,
                ],
                11,
            ),
            (
                [
                    39352, 15519, 7006, 3893, 2419, 1600, 1116, 615, 206, 85, 46, 22, 6, 0, 0, 0,
                ],
                12,
            ),
            (
                [
                    33200, 13955, 6818, 3891, 2429, 1592, 1071, 554, 154, 62, 28, 15, 0, 0, 0, 0,
                ],
                12,
            ),
            (
                [
                    33509, 13929, 6853, 3931, 2368, 1544, 1089, 540, 145, 47, 20, 9, 1, 0, 0, 0,
                ],
                12,
            ),
            (
                [
                    33335, 13835, 6815, 3904, 2452, 1578, 1023, 504, 154, 62, 31, 15, 2, 1, 0, 0,
                ],
                12,
            ),
        ];
        for (counts, expected) in CASES {
            assert_eq!(
                gost17216_class(&counts, 10.0),
                expected,
                "counts {counts:?}"
            );
        }
    }

    #[test]
    fn gost_class_depends_on_the_sample_volume() {
        const COUNTS: [u64; CHANNEL_COUNT] = [
            55427, 29691, 16348, 9390, 5675, 3608, 2331, 1083, 214, 60, 17, 9, 1, 0, 0, 0,
        ];
        // A smaller sample volume gives a higher class for the same counts
        // (normalization to 100 ml), as in the device software.
        assert_eq!(gost17216_class(&COUNTS, 5.0), 12);
        assert_eq!(gost17216_class(&COUNTS, 10.0), 11);
        assert_eq!(gost17216_class(&COUNTS, 100.0), 10);
        // Without a volume the class is undefined.
        assert_eq!(gost17216_class(&COUNTS, 0.0), -3);
    }

    #[test]
    fn meas_volume_line_is_parsed() {
        assert_eq!(parse_meas_volume("MeasVolume:\t10.0"), Some(10.0));
        assert_eq!(parse_meas_volume(" MeasVolume: 0.2 ml "), Some(0.2));
        assert_eq!(parse_meas_volume("MeasVolume:\t10,0"), Some(10.0));
        assert_eq!(parse_meas_volume("MeasVolume:"), None);
        assert_eq!(parse_meas_volume("MeasVolume:\t0"), None);
        assert_eq!(parse_meas_volume("ProfileName:\t????"), None);
    }

    #[test]
    fn tz_offset_from_plugin_options() {
        assert_eq!(parse_tz_offset_min("{}"), 0);
        assert_eq!(parse_tz_offset_min("not json"), 0);
        assert_eq!(parse_tz_offset_min(r#"{"tz_offset_min": 180}"#), 180);
        assert_eq!(parse_tz_offset_min(r#"{"tz_offset_min":-30}"#), -30);
        assert_eq!(parse_tz_offset_min(r#"{"tz_offset_min": +45}"#), 45);
        // String form and garbage — 0 (device clock as UTC).
        assert_eq!(parse_tz_offset_min(r#"{"tz_offset_min": "180"}"#), 0);
        assert_eq!(parse_tz_offset_min(r#"{"tz_offset_min":}"#), 0);
        // Clamp to the real timezone range.
        assert_eq!(parse_tz_offset_min(r#"{"tz_offset_min": 9999}"#), 840);
    }

    /// Memory clear option after download: enabled only with an explicit
    /// `true`.
    #[test]
    fn clear_after_download_from_plugin_options() {
        assert!(!parse_clear_after_download("{}"));
        assert!(!parse_clear_after_download("not json"));
        assert!(!parse_clear_after_download(
            r#"{"clear_after_download": false}"#
        ));
        assert!(!parse_clear_after_download(
            r#"{"clear_after_download": "true"}"#
        ));
        assert!(parse_clear_after_download(
            r#"{"clear_after_download": true}"#
        ));
        assert!(parse_clear_after_download(
            r#"{"tz_offset_min": 180, "clear_after_download": true}"#
        ));
    }

    /// Block header: "Block 1 Number of Measurements 3" — the run count.
    #[test]
    fn block_header_gives_the_run_count() {
        assert_eq!(
            parse_block_header("Block 1\t Number of Measurements 3"),
            Some(3)
        );
        assert_eq!(
            parse_block_header("block 2 number of measurements 1"),
            Some(1)
        );
        assert_eq!(
            parse_block_header("Number of Measurements 3\tBlock 1"),
            Some(3)
        );
        // Separators and a trailing checksum must not hide the header: on
        // another bench the firmware may send tabs, `:` or `<dddd>`.
        assert_eq!(
            parse_block_header("00000100 Block 1\t Number of Measurements 3<0123>"),
            Some(3)
        );
        assert_eq!(
            parse_block_header("Block  2\tNumber  of   Measurements: 5"),
            Some(5)
        );
        assert_eq!(
            parse_block_header("Block 1\u{a0}Number\u{a0}of\u{a0}Measurements 7"),
            Some(7)
        );
        // Not a header: columns, messages, incomplete lines.
        assert_eq!(parse_block_header("Date\tTime"), None);
        assert_eq!(parse_block_header("Measurement aborted by user!"), None);
        assert_eq!(parse_block_header("Block 1"), None);
        assert_eq!(parse_block_header("Block 1 Number of Measurements 0"), None);
        assert_eq!(parse_block_header(""), None);
    }

    /// Memory clear threshold by fill level: a positive number only.
    #[test]
    fn clear_threshold_from_plugin_options() {
        assert_eq!(parse_clear_when_records_above("{}"), None);
        assert_eq!(parse_clear_when_records_above("not json"), None);
        assert_eq!(
            parse_clear_when_records_above(r#"{"clear_when_records_above": 900}"#),
            Some(900)
        );
        assert_eq!(
            parse_clear_when_records_above(
                r#"{"tz_offset_min": 180, "clear_when_records_above": 900}"#
            ),
            Some(900)
        );
        assert_eq!(
            parse_clear_when_records_above(r#"{"clear_when_records_above": 0}"#),
            None
        );
        assert_eq!(
            parse_clear_when_records_above(r#"{"clear_when_records_above": -5}"#),
            None
        );
    }

    /// Download with several blocks: the last sample boundary is determined
    /// by the block header, not by the number 3 (profiles emit 1, 2, 5, 7
    /// runs).
    #[test]
    fn download_parser_segments_the_last_block() {
        fn row(n: u32) -> String {
            format!(
                "{n:08} 10/08/2026\t14:07:28\t1\t2\t3\t4\t5\t6\t7\t8\t9\t10\t11\t12\t13\t14\t15\t16"
            )
        }
        let mut parser = DownloadParser::default();
        let lines = [
            "00000100 Block 1\t Number of Measurements 3".to_string(),
            "00000101 Date\tTime".to_string(),
            row(102),
            row(103),
            row(104),
            "00000105 MeasVolume:\t   10.0".to_string(),
            "00000106 Block 1\t Number of Measurements 5".to_string(),
            row(107),
            row(108),
            row(109),
            row(110),
            row(111),
            "00000112 Measurement aborted by user!".to_string(),
        ];
        for line in &lines {
            parser.push_line(line);
        }
        assert_eq!(parser.rows.len(), 8);
        assert_eq!(parser.volume_ml, Some(10.0));
        assert_eq!(parser.last_block_declared, Some(5));
        assert_eq!(parser.last_block_runs, 5);

        // One run in the last sample — nothing to average.
        parser.push_line("00000113 Block 1\t Number of Measurements 1");
        parser.push_line(&row(114));
        assert_eq!(parser.last_block_runs, 1);
        assert_eq!(parser.last_block_declared, Some(1));
    }

    /// Without a block header the sample boundary is unknown: there is no
    /// declared count, and the actual count is taken from the download start —
    /// the driver uses the fallback.
    #[test]
    fn download_parser_without_block_header_reports_no_declared_count() {
        let mut parser = DownloadParser::default();
        parser.push_line(
            "10/08/2026\t14:07:28\t1\t2\t3\t4\t5\t6\t7\t8\t9\t10\t11\t12\t13\t14\t15\t16",
        );
        assert_eq!(parser.rows.len(), 1);
        assert_eq!(parser.last_block_runs, 1);
        assert_eq!(parser.last_block_declared, None);
    }

    /// Three runs of one measurement are averaged per channel; the time is the
    /// measurement end (last run), the class is the device-reported one if the
    /// runs agree.
    #[test]
    fn measurement_runs_are_averaged() {
        let rows: Vec<_> = [ROW_1, ROW_2, ROW_3]
            .iter()
            .filter_map(|line| parse_measurement(line))
            .collect();
        assert_eq!(rows.len(), 3);
        let mean = average_measurements(&rows).expect("mean");
        assert_eq!(mean.counts[0], 56561); // 169684 / 3 = 56561.33
        assert_eq!(mean.counts[1], 30622); //  91865 / 3 = 30621.67
        assert_eq!(mean.counts[7], 1156); //   3467 / 3 = 1155.67
        assert_eq!(mean.counts[15], 0);
        assert_eq!(mean.class.as_deref(), Some("11"));
        assert_eq!(mean.timestamp_text(), "2026-07-23 09:28:05");
    }

    /// The device class differs between runs — the class is recomputed from
    /// the averaged counts and volume (`None`); a single run is the result
    /// itself.
    #[test]
    fn averaged_class_requires_agreement() {
        let first = parse_measurement(ROW_1).expect("row 1");
        let mut second = parse_measurement(ROW_2).expect("row 2");
        assert_eq!(
            average_measurements(&[first.clone(), second.clone()])
                .unwrap()
                .class
                .as_deref(),
            Some("11")
        );
        second.class = Some("12".into());
        assert_eq!(average_measurements(&[first, second]).unwrap().class, None);

        let single = [parse_measurement(ROW_3).expect("row 3")];
        let mean = average_measurements(&single).expect("single run");
        assert_eq!(mean.counts[0], 57775);
        assert_eq!(mean.class.as_deref(), Some("11"));

        assert!(average_measurements(&[]).is_none());
    }

    /// The averaged block class is computed from the mean counts and volume
    /// (three identical runs of 400…250 µm, sample 10 ml).
    #[test]
    fn averaged_block_class_is_computed_from_the_mean() {
        const MEAN: [u64; CHANNEL_COUNT] = [
            400, 390, 380, 370, 360, 350, 340, 330, 320, 310, 300, 290, 280, 270, 260, 250,
        ];
        assert_eq!(gost17216_class(&MEAN, 10.0), 13);
    }

    #[test]
    fn tolerates_spaces_and_checksum() {
        let spaced = "07/23/2026 09:28:05 57775 31640 17557 10196 6295 4049 2680 1258 262 82 32 9 0 0 0 0 -> 11<0233>";
        let m = parse_measurement(spaced).expect("spaced row");
        assert_eq!(m.counts[0], 57775);
        assert_eq!(m.class.as_deref(), Some("11"));
    }

    #[test]
    fn row_without_class_parses_with_none() {
        let no_class = "07/23/2026\t09:28:05\t57775\t31640\t17557\t10196\t6295\t4049\t2680\t1258\t262\t82\t32\t9\t0\t0\t0\t0";
        let m = parse_measurement(no_class).expect("row without class");
        assert_eq!(m.class, None);
    }

    #[test]
    fn class_from_extra_number_without_arrow() {
        let extra = "07/23/2026 09:28:05 57775 31640 17557 10196 6295 4049 2680 1258 262 82 32 9 0 0 0 0 11";
        let m = parse_measurement(extra).expect("row with trailing class");
        assert_eq!(m.class.as_deref(), Some("11"));
    }

    #[test]
    fn rejects_headers_and_messages() {
        assert!(parse_measurement("Block 1\t Number of Measurements 3").is_none());
        assert!(parse_measurement(">2.00\t>3.00\t>4.00\t>5.00\t>6.00").is_none());
        assert!(parse_measurement("Measurement aborted by user!").is_none());
        assert!(parse_measurement("").is_none());
        assert!(parse_measurement("07/23/2026\t09:27:15").is_none());
        // Date without enough channels.
        assert!(parse_measurement("07/23/2026\t09:27:15\t1\t2\t3").is_none());
    }

    #[test]
    fn full_download_lines_are_filtered() {
        // Block header lines and device messages must not become measurements
        // when parsing the whole download.
        let lines = [
            "S40 Download24.5.3",
            "S4031_oPnD-23-V004-R022-250807",
            "ProfileName:\tStd. RINSING",
            "Measurement aborted by user!",
            "Block 1\t Number of Measurements 3",
            "Date\tTime",
            "07/23/2026\t09:27:15\t55427\t29691\t16348\t9390\t5675\t3608\t2331\t1083\t214\t60\t17\t9\t1\t0\t0\t0\t->\t11",
        ];
        let rows: Vec<_> = lines.iter().filter_map(|l| parse_measurement(l)).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].counts[0], 55427);
    }
}
