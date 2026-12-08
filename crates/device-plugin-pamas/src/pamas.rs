//! Диалог с PAMAS S40 поверх host-импортов (только для сборки под WASM).
//!
//! В теги идёт **среднее арифметическое трёх последних записей выгрузки**
//! (проходов последней пробы): прибор делает три прохода на пробу и
//! группирует их заголовком `Block N Number of Measurements 3` (заголовок
//! используется только для диагностики), плагин усредняет счётчики по
//! каналам и пересчитывает класс ГОСТ 17216 из усреднённых счётчиков и
//! объёма пробы ([`crate::protocol`]).
//!
//! С опцией `clear_after_download` после успешной публикации плагин удаляет
//! записи из памяти прибора (команда `ME`, вендорская «Delete data in
//! memory») — память держит только свежую пробу.

use device_sdk::{
    DevicePlugin, PluginInfo, TagUpdate, log_debug, log_info, log_warn, now_ms, serial_clear_input,
    serial_read_until, serial_write, tag_value,
};

use crate::protocol::{self, CHANNEL_COUNT, Measurement};

/// Короткие имена каналов (порядок столбцов прибора, >2.00 … >200.00 мкм).
const CHANNELS: [&str; CHANNEL_COUNT] = [
    "2um", "3um", "4um", "5um", "6um", "7um", "8um", "10um", "15um", "20um", "25um", "30um",
    "50um", "100um", "150um", "200um",
];

/// Тег класса чистоты (поле после `->`) — целое GOST 17216 (int).
const CLASS_TAG: &str = "class";
/// Тег времени измерения — unix-секунды по часам прибора (dword).
const TIME_TAG: &str = "timestamp";

/// Таймаут одного ответа прибора, мс (2 с по протоколу).
const REPLY_TIMEOUT_MS: u32 = 2_000;
/// Предел всей выгрузки, мс.
const DOWNLOAD_DEADLINE_MS: u64 = 30_000;
/// Таймаут ответа на команду удаления записей, мс — как `ReadTimeout` (3000)
/// в вендорском ПО.
const CLEAR_TIMEOUT_MS: u32 = 3_000;
/// Максимум строк за одну выгрузку (защита от потока мусора).
const MAX_ROWS: usize = 4_096;
/// Сколько тактов подряд прибор может молчать сразу после подключения,
/// прежде чем линия считается мёртвой и хост переподключит порт. После сна
/// USB-порт может остаться «открытым», но не отвечать: без этого счётчика
/// `poll` вечно возвращал бы Ok(empty) и реконнект не запускался бы.
/// Порог должен перекрывать целое измерение: профиль делает 3 прохода по
/// ~25 с, и на это время прибор может не отвечать на `MPN`. 60 тактов при
/// poll_interval_ms = 2000 и таймауте ответа 2 с — около 4 минут.
const SILENT_POLLS_BEFORE_RECONNECT: u32 = 60;
/// То же для уже работавшего прибора: молчание после успешных ответов —
/// признак зависшего USB-канала (порт открыт, данных нет). Порог длиннее:
/// штатное молчание во время измерения не должно рвать сессию.
/// 120 тактов — около 8 минут.
const SILENT_POLLS_WHILE_READY: u32 = 120;
/// Запасное число проходов, если в выгрузке не нашлось заголовка блока
/// (`Block N Number of Measurements K`): обычно профиль сам сообщает K
/// (1, 2, 3, 5, 7, …), и плагин усредняет ровно этот блок.
const RUNS_PER_MEASUREMENT: usize = 3;

/// Драйвер счётчика; одно состояние на устройство.
#[derive(Default)]
pub struct Pamas {
    /// Число записей в памяти прибора на прошлом удачном такте.
    last_count: Option<u64>,
    /// Смещение локального времени прибора от UTC, минуты
    /// (`[device.wasm].options` → `{"tz_offset_min": 180}`).
    tz_offset_min: i64,
    /// Удалять записи из памяти прибора после каждой успешной выгрузки
    /// (`[device.wasm].options` → `{"clear_after_download": true}`).
    clear_after_download: bool,
    /// Удалять записи, когда в памяти накопилось не меньше N измерений
    /// (`[device.wasm].options` → `{"clear_when_records_above": 900}`).
    /// Очистка по порогу — редкая операция: ресурс памяти прибора не тратится
    /// на каждое испытание.
    clear_when_records_above: Option<u64>,
    /// Прибор ещё ни разу не ответил на `MPN` с момента `configure`.
    awaiting_first_reply: bool,
    /// Подряд идущие такты без ответа на `MPN` (до первого ответа и после).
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
        // Мусор, оставшийся с прошлой сессии (обрыв посреди строки).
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
            // Прибор молчит: возможно, занят измерением. Но если молчание
            // затянулось, линия считается мёртвой и хост закрывает/заново
            // открывает порт. Раньше это правило действовало только до
            // первого ответа: после сна/сбоя USB порт оставался «открытым»,
            // `poll` вечно возвращал Ok(empty), статус застревал в error, а
            // новое измерение терялось.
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
        // Первый такт после старта: только запоминаем число записей и ничего
        // не выгружаем. Иначе `DL M` на старте открывает на приборе окно
        // «скачать результаты…» с таймаутом; ждём именно нового измерения.
        let Some(previous) = self.last_count else {
            self.last_count = Some(count);
            log_debug(format!(
                "baseline: {count} record(s) in memory, waiting for a new measurement"
            ));
            return Ok(Vec::new());
        };
        // Выгружаем только когда память изменилась. Никаких периодических
        // повторных выгрузок «на всякий случай»: каждая выгрузка открывает на
        // приборе окно «скачать результаты…», в простое это раздражает
        // оператора и провоцирует таймауты. Очистку памяти просто принимаем
        // к сведению (счётчик упал).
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
        // Память изменилась — выгружаем и усредняем последние записи (проходы
        // последней пробы).
        let Some(download) = download()? else {
            // Рукопожатие не состоялось — повторим в следующий такт.
            return Ok(Vec::new());
        };
        self.last_count = Some(count);
        let rows = &download.rows;
        // Сколько проходов пришло в текущей пробе: граница — заголовок блока
        // (`Block N Number of Measurements K`). У разных профилей K разное
        // (1, 2, 3, 5, 7, …), поэтому фиксированная тройка — только запасной
        // вариант, когда заголовка в выгрузке не оказалось.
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
                 check the wire format in docs/dev/FIELD_DEVICE_PROTOCOLS.md"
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
        // Очистка памяти: либо явная «после каждой выгрузки», либо по порогу
        // заполнения (например, 900 из 1030 измерений). Записи уже в
        // обновлениях тегов: ошибка очистки не отменяет публикацию — память
        // прибора разберётся в следующий такт.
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

/// `MPN` — число записей в памяти. `Ok(None)` — прибор молчит (таймаут).
fn query_count() -> Result<Option<u64>, String> {
    // Как в рабочем скрипте: ID/MPN уходят без контрольной суммы.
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
        // Сырой ответ — в debug-лог (диагностика формата на стенде).
        log_debug(format!("MPN rx: {line:?}"));
        // Строка измерения, прилетевшая не в свой момент, — не ответ на MPN.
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

/// Ответ MPN — короткое число (`3` или `MPN 3`), чтобы не спутать с мусором.
fn parse_count(reply: &str) -> Option<u64> {
    let tokens: Vec<&str> = reply.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 2 {
        return None;
    }
    tokens.iter().find_map(|t| t.parse::<u64>().ok())
}

/// Удалить все записи из памяти прибора — `ME` (вендорская команда «Delete
/// data in memory»; восстановлена из IL `S40_Download2.exe`, метод
/// `deleteData()`). Кадр строится как у `DL M`, с контрольной суммой:
/// `ME<0146>`; прибор отвечает `!<0033>`, и ПО зеркалит ответ тем же кадром.
/// Ответ только логируем: его формат у разных прошивок может отличаться.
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

/// Итог выгрузки памяти прибора.
struct Download {
    /// Все распознанные строки измерений (в порядке выгрузки).
    rows: Vec<Measurement>,
    /// Объём пробы из последнего заголовка `MeasVolume:` (для класса ГОСТ).
    volume_ml: Option<f64>,
    /// Фактическое число строк измерений в последнем блоке (текущая проба).
    last_block_runs: usize,
    /// Заявленное в последнем заголовке блока число проходов.
    last_block_declared: Option<usize>,
}

/// Полная выгрузка памяти: `DL M<0253>` → `!<0033>` → строки с `!` → `!mea`.
///
/// `Ok(None)` — рукопожатие не состоялось (прибор занят);
/// `Ok(Some(download))` — выгрузка завершена (строки могут быть и пустыми).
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
            // Тишина: конец выгрузки или обрыв — в обоих случаях прекращаем.
            break;
        };
        if line.starts_with("!mea") {
            // Финальное подтверждение сессии: вендорское ПО на строку `!mea `
            // отвечает `!` (метод `readResult`); прибор подтверждение
            // игнорирует — следующая команда отвечает сразу (проверено
            // трейсом).
            serial_write(b"!\r")?;
            break;
        }
        // Сырая строка прибора — в debug-лог (диагностика формата на стенде).
        log_debug(format!("rx: {line:?}"));
        // Заголовки блоков и сообщения прибору тоже подтверждаем наравне со
        // строками измерений (голый `!`).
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
        // Подтверждение каждой принятой строки (голый `!`).
        serial_write(b"!\r")?;
    }
    Ok(Some(Download {
        rows: parser.rows,
        volume_ml: parser.volume_ml,
        last_block_runs: parser.last_block_runs,
        last_block_declared: parser.last_block_declared,
    }))
}

/// Ждём рукопожатие `!` на `DL M`. `Ok(false)` — прибор молчит.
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

/// Строка ответа (до `\r`) без терминатора; `Ok(None)` — таймаут.
fn read_line(timeout_ms: u32) -> Result<Option<String>, String> {
    match serial_read_until(b'\r', timeout_ms)? {
        Some(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            Ok(Some(text.trim_end_matches(['\r', '\n']).trim().to_string()))
        }
        None => Ok(None),
    }
}

/// Обновления тегов для одной записи измерения. `class` — целое ГОСТ 17216
/// («00» хранится как 0, 18 — «>17»), `timestamp` — unix-секунды по часам
/// прибора (`dword`); часы прибора считаются UTC плюс `tz_offset_min` из
/// `[device.wasm].options`.
fn updates(m: &Measurement, volume_ml: Option<f64>, tz_offset_min: i64) -> Vec<TagUpdate> {
    // NaN/±Inf в теги не публикуются: средние значения должны быть числами
    // (NaN = 0), иначе SCADA/скрипты получают пустые/битые средние.
    fn finite_or_zero(value: f64) -> f64 {
        if value.is_finite() { value } else { 0.0 }
    }
    let mut out = Vec::with_capacity(CHANNEL_COUNT + 2);
    for (name, value) in CHANNELS.iter().zip(m.counts.iter()) {
        out.push(tag_value(name, finite_or_zero(*value as f64)));
    }
    // Прибор класс по линии не передаёт (в выгрузке его дописывает ПО PAMAS).
    // Если строка всё же пришла с классом (формат `… -> 11`) — берём его,
    // иначе считаем по ГОСТ 17216 из счётчиков и объёма пробы.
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
        // Класс «00» (внутренний -1) в int-теге неотличим от «0» — храним 0.
        let value = if value == -1 { 0 } else { value };
        out.push(tag_value(CLASS_TAG, f64::from(value)));
    }
    let timestamp_s = m.timestamp_unix_s() + tz_offset_min * 60;
    out.push(tag_value(TIME_TAG, finite_or_zero(timestamp_s as f64)));
    out
}

device_sdk::export_plugin!(Pamas);
