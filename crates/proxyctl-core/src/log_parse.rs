//! 日志轮转/截断、错误聚合与签名归一化。

use crate::config::truthy;
use crate::io_utils::handback;
use crate::paths::Paths;
use chrono::{Duration, Local, NaiveDateTime};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

pub const LOG_KEEP: usize = 7;
pub const LOG_MAX_BYTES: u64 = 8_000_000;
pub const LOG_TRIM_RATIO: f64 = 0.75;
pub const DOCTOR_LOG_RECENT_MIN: u64 = 60;

pub fn log_archives(paths: &Paths) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(paths.runtime_dir()) {
        for ent in entries.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if name.starts_with("sing-box-") && name.ends_with(".log") {
                out.push(ent.path());
            }
        }
    }
    out.sort_by(|a, b| b.cmp(a));
    out
}

/// 按天归档日志并只保留最近 LOG_KEEP 份（只在 up 时跑）。
pub fn rotate_log(paths: &Paths) {
    let log_path = paths.singbox_log();
    let meta = match fs::metadata(&log_path) {
        Ok(m) => m,
        Err(_) => return,
    };
    if meta.len() == 0 {
        return;
    }
    let modified = match meta.modified() {
        Ok(t) => t,
        Err(_) => return,
    };
    let dt: chrono::DateTime<Local> = modified.into();
    let day = dt.format("%Y-%m-%d").to_string();
    let today = Local::now().format("%Y-%m-%d").to_string();
    if day == today && meta.len() < 20_000_000 {
        return;
    }
    let mut target = paths.runtime_dir().join(format!("sing-box-{day}.log"));
    let mut n = 1;
    while target.exists() {
        target = paths
            .runtime_dir()
            .join(format!("sing-box-{day}.{n}.log"));
        n += 1;
    }
    if fs::rename(&log_path, &target).is_err() {
        return;
    }
    let archives = log_archives(paths);
    for old in archives.into_iter().skip(LOG_KEEP) {
        let _ = fs::remove_file(old);
    }
}

/// 单份日志上限（字节），`client.log_max_mb` 可调，0 = 不限制。
pub fn log_cap_bytes(cfg: Option<&Value>) -> u64 {
    let default_mb = LOG_MAX_BYTES as f64 / 1_000_000.0;
    let mb = cfg
        .and_then(|c| c.get("client"))
        .and_then(|c| c.get("log_max_mb"));
    let mb = match mb {
        None | Some(Value::Null) => default_mb,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default_mb),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(default_mb),
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Some(_) => default_mb,
    };
    if mb <= 0.0 {
        return 0;
    }
    (mb * 1_000_000.0) as u64
}

/// 往内核日志末尾补一行自己的标记（O_APPEND 独立 fd）。
pub fn append_log_marker(paths: &Paths, text: &str) {
    let log_path = paths.singbox_log();
    let res = OpenOptions::new()
        .write(true)
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .and_then(|mut f| f.write_all(format!("\n--- {text} ---\n").as_bytes()));
    if res.is_ok() {
        handback(&log_path);
    }
}

/// 把超限的日志原地截断到最近一部分，返回丢弃字节数（0 = 没动）。
pub fn trim_log(
    paths: &Paths,
    max_bytes: Option<u64>,
    cfg: Option<&Value>,
    quiet: bool,
    dry_run: bool,
) -> u64 {
    let max_bytes = max_bytes.unwrap_or_else(|| log_cap_bytes(cfg));
    if max_bytes == 0 {
        return 0;
    }
    let log_path = paths.singbox_log();
    let size = match fs::metadata(&log_path) {
        Ok(m) => m.len(),
        Err(_) => return 0,
    };
    if size <= max_bytes {
        return 0;
    }
    let keep = ((max_bytes as f64 * LOG_TRIM_RATIO) as u64).max((64 * 1024).min(max_bytes / 2));
    let start = size.saturating_sub(keep);
    let mut data = Vec::new();
    {
        let mut f = match fs::File::open(&log_path) {
            Ok(f) => f,
            Err(_) => return 0,
        };
        if f.seek(SeekFrom::Start(start)).is_err() {
            return 0;
        }
        if f.read_to_end(&mut data).is_err() {
            return 0;
        }
    }
    if let Some(nl) = data.iter().position(|b| *b == b'\n') {
        data = data[nl + 1..].to_vec();
    }
    let dropped = size - data.len() as u64;
    if dry_run {
        return dropped;
    }
    let head = format!(
        "\n--- log trimmed {}：丢弃 {:.1} MB，单文件上限 {:.0} MB ---\n",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        dropped as f64 / 1_000_000.0,
        max_bytes as f64 / 1_000_000.0
    );
    let write_res = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&log_path)
        .and_then(|mut f| {
            f.write_all(head.as_bytes())?;
            f.write_all(&data)
        });
    if write_res.is_err() {
        return 0;
    }
    if !quiet {
        println!(
            "日志已截断：丢弃 {:.1} MB，保留最近 {:.1} MB",
            dropped as f64 / 1_000_000.0,
            data.len() as f64 / 1_000_000.0
        );
    }
    dropped
}

static ANSI_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\x1b\[[0-9;]*m").unwrap());
static TS_PREFIX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\+?\d{4} \d{4}-\d\d-\d\d \d\d:\d\d:\d\d\s*").unwrap()
});
static LEVEL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(ERROR|FATAL)\s+").unwrap());
static BRACKET_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\[[^\]]*\]\s*").unwrap());
static V6_PORT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[[0-9a-fA-F:]+\]:\d+").unwrap());
static V4_PORT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\d+\.\d+\.\d+\.\d+:\d+").unwrap());
static V4_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\d+\.\d+\.\d+\.\d+").unwrap());
static HOST_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(?:[a-zA-Z0-9_-]+\.)+[a-zA-Z]{2,}\b").unwrap());
static DUR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b\d+(\.\d+)?(ms|s|m)\b").unwrap());
static NUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b\d+\b").unwrap());
static TS_FIND_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2})").unwrap());
static ERROR_WORD_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(ERROR|FATAL)").unwrap());

/// 去掉 ANSI 颜色码、时间戳前缀与 trace id，便于同类错误聚合。
pub fn strip_log_line(line: &str) -> String {
    let s = ANSI_RE.replace_all(line, "");
    let s = TS_PREFIX_RE.replace(&s, "");
    let s = LEVEL_RE.replace(&s, "");
    let s = BRACKET_RE.replace(&s, "");
    s.trim().to_string()
}

/// 把 IP、端口、域名、耗时等易变部分归一，得到「错误类别」。
pub fn log_signature(line: &str) -> String {
    let s = strip_log_line(line);
    let s = V6_PORT_RE.replace_all(&s, "[addr]");
    let s = V4_PORT_RE.replace_all(&s, "addr");
    let s = V4_RE.replace_all(&s, "addr");
    let s = HOST_RE.replace_all(&s, "host");
    let s = DUR_RE.replace_all(&s, "dur");
    let s = NUM_RE.replace_all(&s, "n");
    s.chars().take(160).collect()
}

pub const LOG_NOISE: &[&str] = &[
    "network is unreachable",
    "no route to internet",
    "missing default interface",
    "can't assign requested address",
    "no route to host",
    "process dns packet: unpack request",
];

pub fn log_is_noise(sig: &str) -> bool {
    let low = sig.to_lowercase();
    LOG_NOISE.iter().any(|n| low.contains(n))
}

pub const LOG_KNOWN: &[(&str, &str)] = &[
    (
        "unpack request: bad question name: dns: buffer size too small",
        "同一个 UDP 会话里先发过合法 DNS 查询（会话被 sniff 标记为 dns），\
之后又在这个会话上发了被截断的包（声明长度与实际不符）。\
会话级 sniff 是 sing-box 的设计，配置层面消不掉；包被丢弃，\
不泄漏也不影响代理，属已知噪音",
    ),
    (
        "unpack request: bad question name: dns: bad rdata",
        "同一个 UDP 会话里先发过合法 DNS 查询（会话被 sniff 标记为 dns），\
之后又在这个会话上发了不合法的包（QNAME 标签非法），hijack-dns 仍按 \
DNS 解包 → miekg/dns Unpack 失败。会话级 sniff 是 sing-box 的设计，\
配置层面消不掉；包被丢弃，不泄漏也不影响代理，属已知噪音",
    ),
    (
        "unpack request: bad header bits",
        "同上，同一 UDP 会话里后发的包头部字段非法（如 QDCOUNT/ANCOUNT 溢出）",
    ),
    (
        "unpack request",
        "同上，同一 UDP 会话里后发的包不是合法 DNS 报文",
    ),
];

pub fn log_known(sig: &str) -> &'static str {
    let low = sig.to_lowercase();
    for (k, v) in LOG_KNOWN {
        if low.contains(k) {
            return v;
        }
    }
    ""
}

pub fn log_ts(line: &str) -> Option<NaiveDateTime> {
    let caps = TS_FIND_RE.captures(line)?;
    let raw = caps.get(1)?.as_str();
    NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S").ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogError {
    pub count: usize,
    pub signature: String,
    pub noise: bool,
}

/// 当前这次运行（上次 up 之后）的错误，按类别聚合，按出现次数降序。
pub fn log_errors(paths: &Paths, limit: usize, recent_min: u64) -> Vec<LogError> {
    let text = match fs::read(paths.singbox_log()) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).to_string(),
        Err(_) => return Vec::new(),
    };
    let lines: Vec<&str> = text.lines().collect();
    let marks: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.starts_with("--- proxyctl up"))
        .map(|(i, _)| i)
        .collect();
    let start = marks.last().copied().unwrap_or(0);
    let tail = &lines[start..];
    let tail: Vec<&str> = if tail.len() > limit {
        tail[tail.len() - limit..].to_vec()
    } else {
        tail.to_vec()
    };
    let since = if recent_min > 0 {
        Some(Local::now().naive_local() - Duration::minutes(recent_min as i64))
    } else {
        None
    };
    let mut counts: Vec<(String, usize)> = Vec::new();
    for line in tail {
        let no_ansi = ANSI_RE.replace_all(line, "");
        if !ERROR_WORD_RE.is_match(&no_ansi) {
            continue;
        }
        if let Some(since_ts) = since {
            if let Some(ts) = log_ts(line) {
                if ts < since_ts {
                    continue;
                }
            }
        }
        let sig = log_signature(line);
        if let Some((_, n)) = counts.iter_mut().find(|(s, _)| *s == sig) {
            *n += 1;
        } else {
            counts.push((sig, 1));
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    counts
        .into_iter()
        .map(|(sig, n)| LogError {
            count: n,
            noise: log_is_noise(&sig),
            signature: sig,
        })
        .collect()
}

pub fn log_size(paths: &Paths) -> u64 {
    fs::metadata(paths.singbox_log()).map(|m| m.len()).unwrap_or(0)
}

pub fn log_inode(paths: &Paths) -> Option<(u64, u64)> {
    fs::metadata(paths.singbox_log())
        .ok()
        .map(|m| (m.ino(), m.len()))
}

#[allow(dead_code)]
fn _truthy_used(_: &Value) -> bool {
    truthy(Some(&Value::Null))
}
