//! Чистая логика протокола PAMAS S40: контрольная сумма, кадры, разбор строк
//! измерения. Не зависит от WASM и хоста — тестируется нативно.
//!
//! Источники: `docs/dev/FIELD_DEVICE_PROTOCOLS.md` (§2) и реальная выгрузка
//! прибора (строки измерений вида
//! `07/23/2026	09:27:15	55427	…	0	->	11`).

/// Число каналов измерения прибора (>2.00 … >200.00 мкм).
pub const CHANNEL_COUNT: usize = 16;

/// Одна запись измерения из памяти прибора.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measurement {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Накопленные счётчики по каналам в порядке прибора.
    pub counts: [u64; CHANNEL_COUNT],
    /// Класс чистоты — поле после `->` как есть (GOST 17216 и т.п.);
    /// строкой, чтобы не терять нечисловые варианты (ISO 4406 `x/y/z`).
    pub class: Option<String>,
}

impl Measurement {
    /// Нормализованная метка времени «ГГГГ-ММ-ДД ЧЧ:ММ:СС» (часы прибора).
    pub fn timestamp_text(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// Unix-время измерения в секундах, если считать часы прибора как UTC;
    /// локальное смещение прибора добавляет вызывающая сторона (`tz_offset_min`).
    pub fn timestamp_unix_s(&self) -> i64 {
        days_from_civil(self.year as i64, self.month as i64, self.day as i64) * 86_400
            + self.hour as i64 * 3_600
            + self.minute as i64 * 60
            + self.second as i64
    }
}

/// Среднее арифметическое проходов одной пробы (последние записи выгрузки).
///
/// Число проходов у разных профилей разное (1, 2, 3, 5, 7, …): границу
/// последней пробы задаёт заголовок `Block N Number of Measurements K` — его
/// разбирает [`DownloadParser`], драйвер усредняет ровно этот блок. Счётчики
/// усредняются по каналам
/// независимо и округляются к ближайшему целому; время берётся у последнего
/// прохода (окончание измерения). Класс остаётся приборным, только если все
/// проходы сообщили один и тот же; иначе `None` — его пересчитают из
/// усреднённых счётчиков и объёма пробы (`gost17216_class`).
///
/// `None` — список проходов пуст.
pub fn average_measurements(rows: &[Measurement]) -> Option<Measurement> {
    let last = rows.last()?;
    let divisor = rows.len() as u128;
    let mut counts = [0u64; CHANNEL_COUNT];
    for (channel, slot) in counts.iter_mut().enumerate() {
        let sum: u128 = rows.iter().map(|row| u128::from(row.counts[channel])).sum();
        // Целочисленное деление с округлением к ближайшему.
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

/// Класс чистоты из строки измерения как целое (GOST 17216).
/// `ISO 4406` (`x/y/z`) целым не представляется — `None`.
pub fn class_value(class: Option<&str>) -> Option<u32> {
    class?.trim().parse::<u32>().ok()
}

/// Таблица 1 ГОСТ 17216-2001 ровно в том виде, в каком её использует ПО
/// прибора (`S40_Download2.NormGOST17216.m_table_100ml_AC_table1`,
/// получена из IL вендорской сборки).
///
/// Строка `r` — класс `r − 1` (строка 0 → «00»); столбцы 2..7 — полосы
/// размеров (2, 5], (5, 10], (10, 25], (25, 50], (50, 100], (100, 200] мкм.
/// Значение — допустимое число частиц на 100 мл; `-2` — полоса для класса
/// и всех последующих не нормируется.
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

/// Полосы ГОСТ 17216: индексы нижнего и верхнего пороговых каналов
/// (`counts`) для столбцов 2..7 таблицы выше.
const GOST17216_BANDS: [(usize, usize); 6] = [
    (0, 3),   // (2, 5]
    (3, 7),   // (5, 10]
    (7, 10),  // (10, 25]
    (10, 12), // (25, 50]
    (12, 13), // (50, 100]
    (13, 15), // (100, 200]
];

/// Класс чистоты по ГОСТ 17216-2001 — тот же расчёт, что выполняет ПО
/// прибора: для каждой полосы размеров берётся дифференциальный счёт
/// (`counts[нижний] - counts[верхний]`), нормируется на 100 мл по объёму
/// пробы, ищется первая строка таблицы, где счёт не превышает лимит;
/// результат — максимум по полосам.
///
/// Значения: `-1` — класс «00», `0..=17` — класс, `18` — «>17» (за
/// пределами шкалы), `-3` — не определено (объём ≤ 0 или все полосы вне
/// таблицы; на реальных данных недостижимо — полоса (100, 200] всегда даёт
/// результат).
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
                // Полоса не нормируется: вклад в класс отсутствует.
                break;
            }
            if per_100_ml > f64::from(limit) {
                if row == GOST17216_TABLE1.len() - 1 && class == -3 {
                    class = 18; // За пределами таблицы — «>17».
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

/// `MeasVolume: 10.0` из потока выгрузки — объём пробы в мл. `None`, если
/// строка не про объём или число не разобралось; значения ≤ 0 не
/// принимаются (ПО прибора класс для них не считает). Разделитель дробной
/// части — точка или запятая, хвост («ml» и пр.) отбрасывается.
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

/// Число проходов из заголовка блока выгрузки:
/// `Block 1\t Number of Measurements 3`.
///
/// Строка заголовка разбирается по словам, а не по точному тексту: у разных
/// прошивок/профилей разделители отличаются (табы, несколько пробелов,
/// `:` после `Measurements`, NBSP), а к хвосту может быть приписана сумма
/// `<dddd>` — как у строк измерений. `None` — не заголовок блока или в нём
/// ноль проходов.
pub fn parse_block_header(line: &str) -> Option<usize> {
    let line = strip_checksum(line);
    // Любой не-ASCII-разделитель (в т.ч. невалидный байт cp1251, который
    // `from_utf8_lossy` превращает в U+FFFD) считаем пробелом: слова
    // заголовка остаются целыми, а `number of measurements` находится
    // независимо от фактических разделителей.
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

/// Итог разбора одной строки выгрузки памяти.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DownloadLine {
    /// Заголовок блока: заявленное число измерений в пробе.
    BlockHeader(usize),
    /// Объём пробы, мл.
    Volume(f64),
    /// Строка измерения (сохранена в накопителе).
    Measurement,
    /// Прочие строки (заголовки колонок, сообщения, пустые).
    Other,
}

/// Накопитель потока выгрузки памяти прибора.
///
/// Раскладывает строки на измерения и запоминает границу последнего блока:
/// по ней драйвер понимает, сколько проходов пришло в текущей пробе (прибор
/// пишет это число в заголовке `Block N Number of Measurements K`, но K у
/// разных профилей разное — 1, 2, 3, 5, 7, …).
#[derive(Debug, Default)]
pub struct DownloadParser {
    /// Распознанные строки измерений в порядке выгрузки.
    pub rows: Vec<Measurement>,
    /// Объём пробы из последнего заголовка `MeasVolume:`.
    pub volume_ml: Option<f64>,
    /// Фактическое число строк измерений после последнего заголовка блока.
    pub last_block_runs: usize,
    /// Заявленное в последнем заголовке число проходов (для проверки).
    pub last_block_declared: Option<usize>,
}

impl DownloadParser {
    /// Разобрать одну строку выгрузки (без финального `!mea`).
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

/// Число дней от 1970-01-01 до `y-m-d` (алгоритм Howard Hinnant
/// `days_from_civil`; годы 2000–2099, диапазон проверен разбором даты).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Смещение локального времени прибора от UTC в минутах из опций плагина
/// (`[device.wasm].options`, свободный JSON): `{"tz_offset_min": 180}`.
/// Без ключа или при мусоре — 0 (часы прибора считаются UTC).
/// Значение ограничивается реальным диапазоном часовых поясов ±14 часов.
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

/// Признак «после выгрузки удалить записи из памяти прибора» из опций
/// плагина (`[device.wasm].options`, свободный JSON):
/// `{"clear_after_download": true}`. Без ключа или при мусоре — `false`:
/// память прибора не трогаем, пока это не попросили явно.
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

/// Порог заполнения памяти из опций плагина (`[device.wasm].options`,
/// свободный JSON): `{"clear_when_records_above": 900}` — удалять записи
/// после выгрузки, когда в памяти накопилось не меньше N измерений.
/// `None` — порог не задан (память по заполнению не очищается).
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

/// Контрольная сумма PAMAS: сумма байт тела по модулю 10000
/// (`DL M` → 253, `!` → 33).
pub fn checksum_sum10000(body: &[u8]) -> u16 {
    (body.iter().map(|b| u32::from(*b)).sum::<u32>() % 10_000) as u16
}

/// Кадр команды с суммой: `DL M` → `DL M<0253>`.
pub fn with_checksum(body: &str) -> String {
    format!("{body}<{:04}>", checksum_sum10000(body.as_bytes()))
}

/// Убрать хвостовую сумму вида `<0253>` из строки ответа (если она есть).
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

/// Разобрать строку измерения. Терпим к разделителям (таб/пробелы) и к
/// хвостовой сумме; строки заголовков и сообщения прибора возвращают `None`.
pub fn parse_measurement(line: &str) -> Option<Measurement> {
    let line = strip_checksum(line);
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.len() < CHANNEL_COUNT + 2 {
        return None;
    }
    let (date, time, mut i) = find_datetime(&tokens)?;

    // После времени — подряд идущие целые (счётчики), затем `->` и класс.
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
    // Вариант без `->`: лишнее число после каналов считаем классом.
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

/// Первая пара «дата ЧЧ:ММ:СС»; возвращает позицию после времени.
fn find_datetime(tokens: &[&str]) -> Option<(Date, Time, usize)> {
    for i in 0..tokens.len().saturating_sub(1) {
        if let (Some(date), Some(time)) = (parse_date(tokens[i]), parse_time(tokens[i + 1])) {
            return Some((date, time, i + 2));
        }
    }
    None
}

/// `ММ/ДД/ГГГГ` (как в трассе) или `ДД.ММ.ГГГГ`; месяц/день меняются местами,
/// если первое число больше 12.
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
    // 07/23/2026 — первое число месяц; 23.07.2026 — первое число день.
    let (month, day) = if a > 12 { (b, a) } else { (a, b) };
    if month > 12 {
        return None;
    }
    Some((year as u16, month as u8, day as u8))
}

/// `ЧЧ:ММ:СС`.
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

    /// Три реальных строки из выгрузки стенда (таб-разделители).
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
        // ISO 4406 x/y/z не представляется одним целым.
        assert_eq!(class_value(Some("18/16/13")), None);
        assert_eq!(class_value(None), None);
    }

    /// Пары «16 каналов → класс (GOST 17216)» из реальной выгрузки прибора
    /// (`Result.txt`): класс проставлен ПО PAMAS S40_Download2. Объём пробы
    /// 10.0 мл; 18 — это «>17» в выгрузке.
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
        // Меньше объём пробы — выше класс при тех же счётчиках (нормировка
        // на 100 мл), как в ПО прибора.
        assert_eq!(gost17216_class(&COUNTS, 5.0), 12);
        assert_eq!(gost17216_class(&COUNTS, 10.0), 11);
        assert_eq!(gost17216_class(&COUNTS, 100.0), 10);
        // Без объёма класс не определён.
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
        // Строковая форма и мусор — 0 (часы прибора как UTC).
        assert_eq!(parse_tz_offset_min(r#"{"tz_offset_min": "180"}"#), 0);
        assert_eq!(parse_tz_offset_min(r#"{"tz_offset_min":}"#), 0);
        // Ограничение реальным диапазоном часовых поясов.
        assert_eq!(parse_tz_offset_min(r#"{"tz_offset_min": 9999}"#), 840);
    }

    /// Опция очистки памяти после выгрузки: включена только при явном `true`.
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

    /// Заголовок блока: «Block 1 Number of Measurements 3» — число проходов.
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
        // Разделители и хвостовая сумма не должны скрывать заголовок: на
        // другом стенде прошивка может прислать табы, `:` или `<dddd>`.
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
        // Не заголовок: столбцы, сообщения, неполные строки.
        assert_eq!(parse_block_header("Date\tTime"), None);
        assert_eq!(parse_block_header("Measurement aborted by user!"), None);
        assert_eq!(parse_block_header("Block 1"), None);
        assert_eq!(parse_block_header("Block 1 Number of Measurements 0"), None);
        assert_eq!(parse_block_header(""), None);
    }

    /// Порог очистки памяти по заполнению: только положительное число.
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

    /// Выгрузка с несколькими блоками: граница последней пробы определяется
    /// заголовком блока, а не числом 3 (профили дают 1, 2, 5, 7 проходов).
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

        // Один проход в последней пробе — усреднять нечего.
        parser.push_line("00000113 Block 1\t Number of Measurements 1");
        parser.push_line(&row(114));
        assert_eq!(parser.last_block_runs, 1);
        assert_eq!(parser.last_block_declared, Some(1));
    }

    /// Без заголовка блока граница пробы неизвестна: заявленного числа нет,
    /// фактическое считается от начала выгрузки — драйвер берёт запасное.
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

    /// Три прохода одного измерения усредняются по каналам; время — окончание
    /// измерения (последний проход), класс — приборный, если проходы согласны.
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

    /// Расхождение приборного класса между проходами — класс пересчитают из
    /// усреднённых счётчиков и объёма (`None`); один проход — он же результат.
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

    /// Класс усреднённого блока считается по средним счётчикам и объёму
    /// (три одинаковых прохода 400…250 мкм, проба 10 мл).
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
        // Дата без достаточного числа каналов.
        assert!(parse_measurement("07/23/2026\t09:27:15\t1\t2\t3").is_none());
    }

    #[test]
    fn full_download_lines_are_filtered() {
        // Строки заголовка блока и сообщения прибора не должны попадать
        // в измерения при разборе всей выгрузки.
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
