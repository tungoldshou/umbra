//! 契约测试：用**真实 CLI/Clash 抓下来的脱敏 fixture** 跑一遍解析层。
//!
//! 这些 fixture 都是真机上跑 `proxyctl --json` / `curl clash_api` 的输出，只把 IP、域名、
//! 节点名换成了示例值（tests/fixtures/ 里绝不含真实凭据）。单元测试在 src/ 里各自覆盖
//! 边界情况，这里保证的是「真实形状能被完整吃下、字段名对得上前端 types.ts」。

use proxyctl_mac_lib::clash::{parse_connections, parse_traffic_line};
use proxyctl_mac_lib::cli::{
    parse_doctor, parse_explain, parse_list, parse_log_errors, parse_route, parse_stats,
    parse_status, parse_update, samples_to_traffic, strip_ansi,
};
use proxyctl_mac_lib::commands::build_snapshot;
use proxyctl_mac_lib::config::{NodesFile, RuntimeConfig};
use proxyctl_mac_lib::dto::{HelperState, Settings};
use proxyctl_mac_lib::helper;
use proxyctl_mac_lib::logs::LogSource;
use std::path::{Path, PathBuf};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn json(name: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(fixture(name)).unwrap_or_else(|e| panic!("读 {name}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("解析 {name}: {e}"))
}

fn text(name: &str) -> String {
    std::fs::read_to_string(fixture(name)).unwrap_or_else(|e| panic!("读 {name}: {e}"))
}

// ---------------------------------------------------------------- CLI 输出

#[test]
fn status_fixture_matches_snapshot_fields() {
    let st = parse_status(&json("status.json"));
    assert!(st.running);
    assert_eq!(st.pid, Some(4242));
    assert_eq!(st.port, 10808);
    assert_eq!(st.api_port, 10813);
    assert_eq!(st.active.as_deref(), Some("node-hy2"));
    // 前端要纯版本号，CLI 给的是 "sing-box 1.12.12"
    assert_eq!(st.core_version, "1.12.12");
    // 版本号只校验形状（fixture 每次发版都会变，写死会把升级变成假失败）：
    // 形如 x.y.z，且不带 "proxyctl " 前缀。
    assert!(
        st.version.chars().all(|c| c.is_ascii_digit() || c == '.'),
        "版本号带了前缀：{}",
        st.version
    );
    assert_eq!(
        st.version.split('.').count(),
        3,
        "版本号不是 x.y.z：{}",
        st.version
    );
    assert!(st.tun_configured && st.tun_ready);
    // sysproxy.port 在 CLI 里是字符串，必须变成数字
    assert_eq!(st.sysproxy["Wi-Fi"].port, 10808);
    assert!(!st.sysproxy["Wi-Fi"].enabled);
    assert!(st.sysproxy["Ethernet"].enabled);
}

#[test]
fn list_fixture_normalizes_null_disabled() {
    let list = parse_list(&json("list.json"));
    assert_eq!(list.active.as_deref(), Some("node-hy2"));
    assert_eq!(list.nodes.len(), 13, "fixture 里有 13 个节点");
    // disabled: null 必须变成 false，否则前端会把所有节点画成灰色。
    // 真实数据里 13 个节点都没停用，所以这里只能断言"null→false"；停用映射用内联 JSON 补一例。
    assert!(
        list.nodes.iter().all(|n| !n.disabled),
        "null 要被归一成 false"
    );
    let one_disabled = parse_list(&serde_json::json!({
        "active": "a",
        "nodes": [
            {"name": "a", "type": "hysteria2", "server": "203.0.113.1", "port": 443, "disabled": true},
            {"name": "b", "type": "shadowsocks", "server": "203.0.113.2", "port": 8388, "disabled": null}
        ]
    }));
    assert!(one_disabled.nodes[0].disabled);
    assert!(!one_disabled.nodes[1].disabled);
    assert_eq!(list.nodes[0].kind, "shadowsocks");
    assert!(list
        .nodes
        .iter()
        .all(|n| !n.server.is_empty() && n.port > 0));
}

#[test]
fn explain_fixture_has_one_result_per_domain() {
    let results = parse_explain(&json("explain.json"));
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].domain, "github.com");
    assert_eq!(results[0].outbound, "proxy");
    assert!(results[0].matched);
    assert_eq!(results[1].outbound, "direct");
    assert!(!results[1].verdict.is_empty(), "verdict 要直接给前端展示");
}

#[test]
fn doctor_fixture_levels_are_normalized() {
    let d = parse_doctor(&json("doctor.json"));
    assert!(d.ok);
    assert!(d.problems.is_empty(), "problems=0 时不该编造问题");
    assert!(!d.checks.is_empty());
    // CLI 里有 "info"/"ok"/"warn"/"err"，前端只认 info/ok/warn/error
    assert!(d
        .checks
        .iter()
        .all(|c| matches!(c.level.as_str(), "ok" | "info" | "warn" | "error")));
}

#[test]
fn route_fixture_keeps_both_lists() {
    let r = parse_route(&json("route.json"));
    assert_eq!(
        r.proxy_domains,
        vec!["cdn.example.com", "static.example.com"]
    );
    assert_eq!(r.direct_domains.len(), 5);
}

#[test]
fn update_fixture_reports_unreachable_source_without_error() {
    // 发布源不可用时 CLI 打印 {"ok":false,...} 并退出 1；这里必须当成「有结果」而不是异常。
    let u = parse_update(&json("update.json"), "0.3.2");
    assert!(!u.ok);
    assert_eq!(u.current, "0.3.2");
    // up_to_date 在 !ok 时被兜底成 true（"不知道就别吓用户说有新版本"）；
    // 命令层会把 !ok 变成 AppError，所以界面不会拿这个兜底值当结论。
    assert!(u.up_to_date);
    assert!(u.latest.is_none());
}

#[test]
fn stats_fixture_converts_cumulative_counters_to_rates() {
    let samples = parse_stats(&json("stats.json"));
    assert_eq!(samples.len(), 12);
    let traffic = samples_to_traffic(&samples);
    assert_eq!(traffic.len(), samples.len());
    // 第一条没有前一条可比，速率记 0
    assert_eq!(traffic[0].down_rate, 0.0);
    assert!(traffic
        .iter()
        .all(|t| t.down_rate >= 0.0 && t.up_rate >= 0.0));
    assert!(traffic.windows(2).all(|w| w[0].at <= w[1].at), "时间要递增");
    assert!(traffic.iter().all(|t| !t.node.is_empty()));
    assert!(
        traffic.iter().any(|t| t.down_rate > 0.0),
        "真实流量不能全是 0"
    );
}

#[test]
fn log_errors_fixture_groups_and_hides_summary_line() {
    let e = parse_log_errors(&text("log_errors.txt"));
    assert!(!e.groups.is_empty());
    assert!(e
        .groups
        .iter()
        .all(|g| !g.title.is_empty() && !g.lines.is_empty()));
    // 末尾那行「真实报错 511 条 / 11 类；噪音 3489 条」是汇总，不是一组
    assert!(e
        .groups
        .iter()
        .all(|g| !(g.title.contains("真实报错") && g.title.contains("噪音"))));
    assert!(e.groups[0].lines[0].contains('×'), "每行是 `220× 文案`");
}

// ---------------------------------------------------------------- Clash API

#[test]
fn connections_fixture_maps_clash_payload() {
    let c = parse_connections(&json("connections.json"));
    assert_eq!(c.connections.len(), 3);
    let first = &c.connections[0];
    assert!(!first.id.is_empty());
    assert!(!first.host.is_empty(), "host 为空时要退回 destinationIP");
    assert!(first.destination_port > 0);
    assert!(!first.chains.is_empty());
    assert_eq!(c.download_total, 1_234_567);
    assert_eq!(c.upload_total, 765_432);
}

#[test]
fn traffic_sse_lines_are_bare_json() {
    // Clash 的 /traffic 推的是裸 JSON（没有 `data:` 前缀）
    let r = parse_traffic_line(r#"{"up":444,"down":177624}"#).expect("要能解析");
    assert_eq!(r.up, 444);
    assert_eq!(r.down, 177624);
    assert!(parse_traffic_line("").is_none());
    assert!(parse_traffic_line("data: {}").is_none());
}

// ---------------------------------------------------------------- 内核日志

#[test]
fn singbox_log_fixture_parses_ansi_colored_lines() {
    let src = LogSource::new(fixture("singbox_tail.log"));
    assert!(src.exists());
    let entries = src.tail(12).unwrap();
    assert!(!entries.is_empty());
    assert!(
        entries.iter().all(|e| !e.raw.contains('\u{1b}')),
        "raw 不能带色码"
    );
    assert!(
        entries.iter().any(|e| e.level == "ERROR"),
        "fixture 里全是 ERROR"
    );
    assert!(
        entries.iter().all(|e| e.ts.len() == 8),
        "时间戳统一成 HH:MM:SS"
    );
    // strip_ansi 是公开工具，单独确认一次
    assert_eq!(strip_ansi("\u{1b}[31mERROR\u{1b}[0m"), "ERROR");
}

// ---------------------------------------------------------------- 本地配置 + 快照

#[test]
fn nodes_fixture_never_leaks_secrets_into_wire_types() {
    let nodes = NodesFile::load(&fixture("nodes.json")).unwrap();
    assert_eq!(nodes.active.as_deref(), Some("node-hy2"));
    assert_eq!(nodes.nodes.len(), 3);
    assert_eq!(
        nodes.server_of("node-hy2").as_deref(),
        Some("203.0.113.10:20000")
    );
    assert_eq!(nodes.kind_of("node-reality").as_deref(), Some("vless"));

    // 前端拿到的 NodeList 里不能出现任何凭据字段
    let list = serde_json::to_string(&nodes.to_node_list()).unwrap();
    for secret in ["password", "uuid", "public_key", "SECRET_"] {
        assert!(!list.contains(secret), "NodeList 泄漏了 {secret}：{list}");
    }
    assert!(list.contains("node-hy2"));
}

#[test]
fn snapshot_fixture_merges_status_and_local_config() {
    let status = json("status.json");
    let nodes = NodesFile::load(&fixture("nodes.json")).unwrap();
    let runtime = RuntimeConfig::load(&fixture("runtime_config.json")).unwrap();
    let helper_state = HelperState {
        installed: true,
        running: true,
        version: Some("0.3.2".into()),
        socket: helper::SOCKET_PATH.into(),
        error: None,
    };
    let snap = build_snapshot(
        &status,
        Some(&nodes),
        Some(&runtime),
        helper_state,
        Some(3600),
    );

    // status 里没有、只能从本地配置补的字段
    assert_eq!(snap.active_type.as_deref(), Some("hysteria2"));
    assert_eq!(snap.tun_iface.as_deref(), Some("utun9"));
    assert!(snap.block_quic);
    assert!(snap.tun_enabled);
    // dns 展示的是三个 DoH 上游（remote 在前），不是 tun 网卡地址
    assert_eq!(
        snap.dns,
        vec![
            "https://cloudflare-dns.com/dns-query",
            "https://dns.alidns.com/dns-query",
            "https://doh.pub/dns-query",
        ]
    );
    // status 里有的字段
    assert!(snap.running);
    assert_eq!(snap.uptime_sec, Some(3600));
    assert_eq!(snap.core_version, "1.12.12");

    // 快照整体不能带出 secret（runtime/config.json 里那份也不行）
    let wire = serde_json::to_string(&snap).unwrap();
    assert!(!wire.contains("SECRET_"), "快照泄漏了 api_secret：{wire}");
}

// ---------------------------------------------------------------- 设置 + 助手

#[test]
fn settings_patch_roundtrip_uses_real_file() {
    let dir = std::env::temp_dir().join(format!("pc-contract-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");

    let mut s = Settings::default();
    assert!(s.apply_patch(&serde_json::json!({
        "theme": "light",
        "poll": { "snapshot": 0, "connections": 99, "logs": 5 }
    })));
    // 越界的轮询间隔要被夹到安全范围，而不是照单全收
    assert_eq!(s.poll.snapshot, 1);
    assert_eq!(s.poll.connections, 30);
    assert_eq!(s.poll.logs, 100);
    std::fs::write(&path, serde_json::to_string(&s).unwrap()).unwrap();

    let back = Settings::load_from(&path);
    assert_eq!(back.theme, "light");
    assert_eq!(back.poll.snapshot, 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn helper_request_rejects_commands_outside_whitelist() {
    // 客户端只能发白名单里的命令，别指望助手兜底
    assert!(helper::encode_request("up", &["--tun".into()]).is_ok());
    assert!(helper::encode_request("rm", &[]).is_err());
    // encode_request 只管"命令名 + 体积"，参数语义由命令层把关：
    // dns 的参数在协议层是合法的（助手按 argv 精确匹配），到 resolve_priv_action 才判 on|off。
    assert!(helper::encode_request("dns", &["maybe".into()]).is_ok());
    assert!(proxyctl_mac_lib::commands::resolve_priv_action("dns", &["maybe".into()]).is_err());
    assert!(proxyctl_mac_lib::commands::resolve_priv_action("dns", &["on".into()]).is_ok());
    // 请求体不能超过 8KB（助手会直接拒）
    let big = "x".repeat(9000);
    assert!(helper::encode_request("up", &[big]).is_err());
}
