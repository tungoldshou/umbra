//! 内部公共辅助：输出格式、时间戳、JSON 与字节格式化。

use chrono::{Local, SecondsFormat};
use serde_json::Value;

pub fn out(msg: &str) {
    println!("{msg}");
}

pub fn ok(msg: &str) {
    println!("✔ {msg}");
}

pub fn warn(msg: &str) {
    println!("! {msg}");
}

pub fn info(msg: &str) {
    println!("· {msg}");
}

pub fn err_msg(msg: &str) {
    eprintln!("✘ {msg}");
}

pub fn die(msg: &str) -> i32 {
    err_msg(msg);
    1
}

pub fn now_iso() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

pub fn now_stamp() -> String {
    Local::now().format("%Y%m%d-%H%M%S").to_string()
}

pub fn json_line(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string())
}

pub fn json_pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".to_string())
}

/// 对齐 Python `_fmt_bytes`：B 用整数，其余保留 1 位小数，1024 进制。
pub fn fmt_bytes(n: f64) -> String {
    let mut v = if n.is_finite() { n } else { 0.0 };
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if v < 1024.0 || unit == "TB" {
            return if unit == "B" {
                format!("{} B", v as i64)
            } else {
                format!("{v:.1} {unit}")
            };
        }
        v /= 1024.0;
    }
    format!("{v:.1} TB")
}

pub fn fmt_bytes_value(v: Option<&Value>) -> String {
    let n = match v {
        Some(Value::Number(x)) => x.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    };
    fmt_bytes(n)
}

pub fn value_i64(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(x)) => x
            .as_i64()
            .or_else(|| x.as_u64().map(|u| u as i64))
            .or_else(|| x.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

pub fn value_truthy(v: Option<&Value>) -> bool {
    proxyctl_core::config::truthy(v)
}
