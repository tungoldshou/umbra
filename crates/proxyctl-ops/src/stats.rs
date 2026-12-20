//! 流量与延迟采样：从 Clash API 读取累计流量/当前节点延迟，写入 `runtime/stats.json`。
//!
//! 用 `/connections` 而不是 `/traffic`：`/traffic` 是 SSE 长连接，读一次会挂住。

use crate::util::{fmt_bytes, fmt_bytes_value, info, json_pretty, now_iso, ok, out, value_i64, warn};
use proxyctl_core::clash;
use proxyctl_core::io_utils::secure_write;
use proxyctl_core::Paths;
use proxyctl_sys::platform::SystemRunner;
use proxyctl_sys::proc;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

/// 5 分钟一次采样 → 保留 24 小时。
pub const STATS_KEEP: usize = 288;

#[derive(Debug, Clone)]
pub struct StatsArgs {
    pub limit: usize,
    /// `--sample` 次数；0 表示不采样，`--sample` 不带值时为 1。
    pub sample: usize,
    pub json: bool,
    pub reset: bool,
}

impl Default for StatsArgs {
    fn default() -> Self {
        Self {
            limit: 20,
            sample: 0,
            json: false,
            reset: false,
        }
    }
}

pub fn stats_load(paths: &Paths) -> Value {
    let Ok(text) = fs::read_to_string(paths.stats_file()) else {
        return json!({"samples": []});
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(mut map)) => {
            if !map.get("samples").map(|v| v.is_array()).unwrap_or(false) {
                map.insert("samples".to_string(), Value::Array(Vec::new()));
            }
            Value::Object(map)
        }
        _ => json!({"samples": []}),
    }
}

pub fn stats_save(paths: &Paths, data: &Value) {
    let mut obj = match data {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    let mut samples = obj
        .get("samples")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if samples.len() > STATS_KEEP {
        let start = samples.len() - STATS_KEEP;
        samples = samples[start..].to_vec();
    }
    obj.insert("samples".to_string(), Value::Array(samples));
    let out = Value::Object(obj);
    let _ = secure_write(&paths.stats_file(), json_pretty(&out).as_bytes());
}

/// 从 clash api 取一次累计流量与当前节点延迟，追加一条采样。
pub fn stats_sample(paths: &Paths) -> Value {
    let mut data = stats_load(paths);
    let mut sample = Map::new();
    sample.insert("at".to_string(), json!(now_iso()));
    match clash::api_get(paths, "/connections", None, 4, None) {
        Ok(conn) => {
            sample.insert("down".to_string(), json!(value_i64(conn.get("downloadTotal"))));
            sample.insert("up".to_string(), json!(value_i64(conn.get("uploadTotal"))));
            let n = conn
                .get("connections")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            sample.insert("conns".to_string(), json!(n));
            if let Ok(proxies) = clash::api_get(paths, "/proxies", None, 4, None) {
                let cur = proxies
                    .get("proxies")
                    .and_then(|p| p.get("proxy"))
                    .and_then(|p| p.get("now"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                sample.insert("node".to_string(), json!(cur));
                if !cur.is_empty() {
                    if let Some(d) = clash::delay_test(paths, &cur, None, 5) {
                        if d > 0 {
                            sample.insert("delay".to_string(), json!(d));
                        }
                    }
                }
            }
        }
        Err(_) => {
            // 内核没跑时也留一条空采样，好让 stats 能看出“这段时间是停的”。
            sample.insert("down".to_string(), Value::Null);
        }
    }
    let sample = Value::Object(sample);
    if !data.is_object() {
        data = json!({"samples": []});
    }
    if let Some(obj) = data.as_object_mut() {
        let arr = obj
            .entry("samples".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !arr.is_array() {
            *arr = Value::Array(Vec::new());
        }
        if let Some(a) = arr.as_array_mut() {
            a.push(sample.clone());
        }
    }
    stats_save(paths, &data);
    sample
}

fn tail_samples(samples: &[Value], limit: usize) -> &[Value] {
    if limit == 0 || samples.len() <= limit {
        samples
    } else {
        &samples[samples.len() - limit..]
    }
}

/// `proxyctl stats [--sample] [--json] [--reset] [-n N]`。
pub fn cmd_stats(paths: &Paths, args: &StatsArgs) -> i32 {
    if args.reset {
        let _ = fs::remove_file(paths.stats_file());
        ok("已清空采样历史");
        return 0;
    }
    if args.sample > 0 {
        let s = stats_sample(paths);
        let node = s
            .get("node")
            .and_then(|v| v.as_str())
            .filter(|x| !x.is_empty())
            .unwrap_or("-");
        let delay = s
            .get("delay")
            .and_then(|v| v.as_i64())
            .map(|d| d.to_string())
            .unwrap_or_else(|| "-".to_string());
        if !args.json {
            ok(&format!("已采样：{node}  延迟 {delay} ms"));
            if args.sample == 1 {
                return 0;
            }
        }
    }
    let data = stats_load(paths);
    let samples = data
        .get("samples")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if args.json {
        let shown = tail_samples(&samples, args.limit);
        out(&json_pretty(&json!({"samples": shown})));
        return 0;
    }
    let running = proc::running_pid(paths, &SystemRunner).is_some();
    if samples.is_empty() {
        info("还没有采样数据。跑 proxyctl stats --sample 采一次，或让 launchd 的 monitor 定期采样（proxyctl stats --sample 可挂到 cron）");
        if !running {
            return 0;
        }
    }
    if running {
        match clash::get_connections(paths, None) {
            Ok(conn) => {
                out("\n实时");
                let conns = conn
                    .get("connections")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                out(&format!(
                    "  累计下行 {}   累计上行 {}   活动连接 {}",
                    fmt_bytes_value(conn.get("downloadTotal")),
                    fmt_bytes_value(conn.get("uploadTotal")),
                    conns.len()
                ));
                let mut by_node: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
                for c in &conns {
                    let chain = c
                        .get("chains")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string();
                    let entry = by_node
                        .entry(chain)
                        .or_insert_with(|| (0, BTreeSet::new()));
                    entry.0 += 1;
                    let meta = c.get("metadata");
                    let host = meta
                        .and_then(|m| m.get("host"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            meta.and_then(|m| m.get("destinationIP"))
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                        });
                    if let Some(h) = host {
                        entry.1.insert(h.to_string());
                    }
                }
                if !by_node.is_empty() {
                    out("\n  按出口分布：");
                    let mut rows: Vec<(&String, &(usize, BTreeSet<String>))> =
                        by_node.iter().collect();
                    rows.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then_with(|| a.0.cmp(b.0)));
                    for (name, (n, hosts)) in rows {
                        let hs: Vec<&str> = hosts.iter().take(4).map(|s| s.as_str()).collect();
                        out(&format!("    {:<12} {:>3} 条  {}", name, n, hs.join("、")));
                    }
                }
            }
            Err(e) => warn(&format!("读不到 clash api：{e}")),
        }
    }
    if !samples.is_empty() {
        let shown = tail_samples(&samples, args.limit);
        out(&format!(
            "\n采样历史（最近 {} 条，共 {} 条）",
            shown.len(),
            samples.len()
        ));
        out(&format!(
            "  {:<20} {:<12} {:>7}  {:>10}  {:>10}  连接",
            "时间", "节点", "延迟", "累计下行", "累计上行"
        ));
        for s in shown {
            let at_raw = s.get("at").and_then(|v| v.as_str()).unwrap_or("");
            let at: String = at_raw.chars().take(19).collect::<String>().replace('T', " ");
            let node = s
                .get("node")
                .and_then(|v| v.as_str())
                .filter(|x| !x.is_empty())
                .unwrap_or("-");
            let delay = s
                .get("delay")
                .and_then(|v| v.as_i64())
                .filter(|d| *d > 0)
                .map(|d| format!("{d} ms"))
                .unwrap_or_else(|| "-".to_string());
            let conns = s
                .get("conns")
                .and_then(|v| v.as_i64())
                .map(|n| n.to_string())
                .unwrap_or_else(|| "-".to_string());
            out(&format!(
                "  {:<20} {:<12} {:>7}  {:>10}  {:>10}  {}",
                at,
                node,
                delay,
                fmt_bytes_value(s.get("down")),
                fmt_bytes_value(s.get("up")),
                conns
            ));
        }
        if shown.len() >= 2 {
            let first = &shown[0];
            let last = &shown[shown.len() - 1];
            let first_down = first.get("down").filter(|v| !v.is_null());
            let last_down = last.get("down").filter(|v| !v.is_null());
            if first_down.is_some() && last_down.is_some() {
                let down_delta =
                    value_i64(last.get("down")) - value_i64(first.get("down"));
                let up_delta = value_i64(last.get("up")) - value_i64(first.get("up"));
                out(&format!(
                    "\n  区间变化：下行 {}  上行 {}",
                    fmt_bytes(down_delta as f64),
                    fmt_bytes(up_delta as f64)
                ));
                let delays: Vec<i64> = shown
                    .iter()
                    .filter_map(|x| {
                        x.get("delay")
                            .and_then(|v| v.as_i64())
                            .filter(|d| *d > 0)
                    })
                    .collect();
                if !delays.is_empty() {
                    let min = *delays.iter().min().unwrap();
                    let max = *delays.iter().max().unwrap();
                    let sum: i64 = delays.iter().sum();
                    let avg = sum / delays.len() as i64;
                    out(&format!(
                        "  延迟：最低 {min} ms  最高 {max} ms  平均 {avg} ms"
                    ));
                }
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::thread;
    use std::time::{Duration, Instant};

    fn setup_root() -> (tempfile::TempDir, Paths) {
        let td = tempfile::tempdir().unwrap();
        let paths = Paths::new(td.path());
        fs::create_dir_all(paths.runtime_dir()).unwrap();
        (td, paths)
    }

    fn write_api_cfg(paths: &Paths, port: u16) {
        fs::write(
            paths.nodes_json(),
            json_pretty(&json!({"client": {"api_port": port, "mixed_port": 1}})),
        )
        .unwrap();
    }

    fn spawn_fake_api(responses: Vec<(&'static str, String)>) -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let expected = responses.len();
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut handled = 0;
            while handled < expected && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 1024];
                        loop {
                            match stream.read(&mut tmp) {
                                Ok(0) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&tmp[..n]);
                                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let req = String::from_utf8_lossy(&buf);
                        let path = req
                            .lines()
                            .next()
                            .unwrap_or("")
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("");
                        let body = responses
                            .iter()
                            .find(|(prefix, _)| path.starts_with(prefix))
                            .map(|(_, b)| b.as_str())
                            .unwrap_or("{}");
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        handled += 1;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (port, handle)
    }

    /// 绑定端口后只接受并立刻断开连接：内核 API 不可达且端口不会被其他测试复用。
    fn spawn_refusing_api() -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => {
                        drop(stream);
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (port, handle)
    }

    #[test]
    fn stats_load_missing_and_corrupt() {
        let (_td, paths) = setup_root();
        assert_eq!(stats_load(&paths), json!({"samples": []}));
        fs::write(paths.stats_file(), "{not json").unwrap();
        assert_eq!(stats_load(&paths), json!({"samples": []}));
        fs::write(paths.stats_file(), "[1,2,3]").unwrap();
        assert_eq!(stats_load(&paths), json!({"samples": []}));
        fs::write(paths.stats_file(), "{\"foo\":1}").unwrap();
        assert_eq!(stats_load(&paths)["samples"], json!([]));
        assert_eq!(stats_load(&paths)["foo"], json!(1));
    }

    #[test]
    fn stats_save_truncates_to_keep() {
        let (_td, paths) = setup_root();
        let samples: Vec<Value> = (0..300)
            .map(|i| json!({"at": format!("2026-10-29T01:00:{:02}+08:00", i % 60), "down": i}))
            .collect();
        stats_save(&paths, &json!({"samples": samples, "extra": "kept"}));
        let data = stats_load(&paths);
        let got = data["samples"].as_array().unwrap();
        assert_eq!(got.len(), STATS_KEEP);
        assert_eq!(got[0]["down"], 12);
        assert_eq!(got[got.len() - 1]["down"], 299);
        assert_eq!(data["extra"], "kept");
        let mode = fs::metadata(paths.stats_file())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn stats_sample_reads_fake_api() {
        let (_td, paths) = setup_root();
        let (port, handle) = spawn_fake_api(vec![
            (
                "/connections",
                r#"{"downloadTotal":123456,"uploadTotal":7890,"connections":[{},{}]}"#
                    .to_string(),
            ),
            (
                "/proxies/node-hy2/delay",
                r#"{"delay":42}"#.to_string(),
            ),
            (
                "/proxies",
                r#"{"proxies":{"proxy":{"now":"node-hy2"}}}"#.to_string(),
            ),
        ]);
        write_api_cfg(&paths, port);
        let s = stats_sample(&paths);
        let _ = handle.join();
        assert_eq!(s["down"], 123456);
        assert_eq!(s["up"], 7890);
        assert_eq!(s["conns"], 2);
        assert_eq!(s["node"], "node-hy2");
        assert_eq!(s["delay"], 42);
        assert!(s["at"].as_str().unwrap().contains('T'));

        let data = stats_load(&paths);
        let arr = data["samples"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["down"], 123456);
        assert_eq!(arr[0]["delay"], 42);
    }

    #[test]
    fn stats_sample_offline_records_null_down() {
        let (_td, paths) = setup_root();
        let (port, handle) = spawn_refusing_api();
        write_api_cfg(&paths, port);
        let s = stats_sample(&paths);
        let _ = handle.join();
        assert!(s.get("down").map(|v| v.is_null()).unwrap_or(false));
        assert!(s.get("up").is_none());
        let data = stats_load(&paths);
        let arr = data["samples"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert!(arr[0]["down"].is_null());
    }

    #[test]
    fn cmd_stats_json_reset_and_sample() {
        let (_td, paths) = setup_root();
        stats_save(
            &paths,
            &json!({"samples": [
                {"at":"2026-10-29T01:20:50+08:00","down":100,"up":10,"conns":1,"node":"n1","delay":50},
                {"at":"2026-10-29T01:25:51+08:00","down":200,"up":20,"conns":2,"node":"n1","delay":60},
                {"at":"2026-10-29T01:30:51+08:00","down":300,"up":30,"conns":3,"node":"n2","delay":70}
            ]}),
        );
        let rc = cmd_stats(
            &paths,
            &StatsArgs {
                limit: 2,
                json: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 0);
        assert_eq!(tail_samples(stats_load(&paths)["samples"].as_array().unwrap(), 2).len(), 2);
        assert_eq!(
            tail_samples(stats_load(&paths)["samples"].as_array().unwrap(), 0).len(),
            3
        );

        let rc = cmd_stats(
            &paths,
            &StatsArgs {
                reset: true,
                ..Default::default()
            },
        );
        assert_eq!(rc, 0);
        assert!(!paths.stats_file().exists());
        assert_eq!(stats_load(&paths)["samples"], json!([]));

        // --sample 离线也会写入一条空采样
        let (port, handle) = spawn_refusing_api();
        write_api_cfg(&paths, port);
        let rc = cmd_stats(
            &paths,
            &StatsArgs {
                sample: 1,
                ..Default::default()
            },
        );
        let _ = handle.join();
        assert_eq!(rc, 0);
        assert_eq!(stats_load(&paths)["samples"].as_array().unwrap().len(), 1);
    }
}
