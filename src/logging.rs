//! Small structured JSON logger matching the fields the deployment probes and
//! audit trail expect (time, level, msg, plus arbitrary key/value fields).

use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};

use chrono::Utc;
use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

static CURRENT_LEVEL: AtomicU8 = AtomicU8::new(Level::Warn as u8);

pub fn parse_level(raw: &str) -> Level {
    match raw.trim().to_ascii_lowercase().as_str() {
        "debug" => Level::Debug,
        "info" => Level::Info,
        "warn" | "warning" => Level::Warn,
        "error" => Level::Error,
        _ => Level::Warn,
    }
}

pub fn set_level(level: Level) {
    CURRENT_LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn current_level() -> Level {
    match CURRENT_LEVEL.load(Ordering::Relaxed) {
        0 => Level::Debug,
        1 => Level::Info,
        2 => Level::Warn,
        _ => Level::Error,
    }
}

pub fn insert_field<T: Serialize + ?Sized>(map: &mut Map<String, Value>, key: &str, value: &T) {
    map.insert(
        key.to_string(),
        serde_json::to_value(value).unwrap_or(Value::Null),
    );
}

pub fn emit(level: Level, msg: &str, fields: Map<String, Value>) {
    if level < current_level() {
        return;
    }
    let mut record = Map::new();
    record.insert(
        "time".to_string(),
        Value::String(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
    );
    record.insert(
        "level".to_string(),
        Value::String(level.as_str().to_string()),
    );
    record.insert("msg".to_string(), Value::String(msg.to_string()));
    for (k, v) in fields {
        record.insert(k, v);
    }
    let line = serde_json::Value::Object(record).to_string();
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    let _ = writeln!(handle, "{line}");
    let _ = handle.flush();
}

#[macro_export]
macro_rules! log_event {
    ($level:ident, $msg:expr $(, $key:literal => $value:expr)* $(,)?) => {{
        let mut __fields = ::serde_json::Map::new();
        $(
            $crate::logging::insert_field(&mut __fields, $key, &$value);
        )*
        $crate::logging::emit($crate::logging::Level::$level, $msg, __fields);
    }};
}

#[macro_export]
macro_rules! log_init {
    ($level:ident, $msg:expr) => {{
        $crate::logging::emit(
            $crate::logging::Level::$level,
            $msg,
            ::serde_json::Map::new(),
        );
    }};
}
