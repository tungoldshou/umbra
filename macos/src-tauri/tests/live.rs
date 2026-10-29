//! 真机冒烟测试（默认 `#[ignore]`，只在装了 ProxyCtl 的 Mac 上手动跑）。
//!
//! ```bash
//! cd macos/src-tauri && cargo test --offline --test live -- --ignored --test-threads=1
//! ```
//!
//! 只跑**只读**命令：status / list / route / doctor / stats / log / update --check /
//! helper status + Clash API 的 GET。绝不碰 allow / deny / switch / up / down / route rm，
//! 那些会改写 nodes.json 和运行中的内核。

use proxyctl_mac_lib::clash::Clash;
use proxyctl_mac_lib::cli::{
    detect_python, parse_doctor, parse_list, parse_log_errors, parse_route, parse_stats,
    parse_status, parse_update, samples_to_traffic, Cli,
};
use proxyctl_mac_lib::commands::build_snapshot;
use proxyctl_mac_lib::config::{
    clash_controller, detect_root, load_secret, NodesFile, RuntimeConfig,
};
use proxyctl_mac_lib::dto::HelperState;
use proxyctl_mac_lib::helper;
use std::time::Duration;

const T: Duration = Duration::from_secs(60);

fn repo_root() -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("macos/src-tauri 的上级上级")
        .display()
        .to_string()
}

fn cli() -> Cli {
    let root = detect_root(Some(&repo_root())).expect("要能找到 proxyctl 仓库");
    let py = detect_python(None).expect("要能找到 python3");
    Cli::new(root.root, py.path)
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[tokio::test]
#[ignore = "需要真机 ProxyCtl 环境"]
async fn live_status_and_list() {
    let c = cli();
    let status = parse_status(&c.run_json(&args(&["status", "--json"]), T).await.unwrap());
    assert!(!status.version.is_empty(), "version 不能为空");
    assert!(status.port > 0 && status.api_port > 0);
    assert!(
        !status.core_version.contains("sing-box"),
        "要剥掉内核名前缀"
    );

    let list = parse_list(&c.run_json(&args(&["list", "--json"]), T).await.unwrap());
    assert!(!list.nodes.is_empty(), "至少要有一个节点");
    assert!(list.nodes.iter().all(|n| !n.name.is_empty() && n.port > 0));
    // 当前生效的节点必须能在列表里找到
    if let Some(active) = &list.active {
        assert!(
            list.nodes.iter().any(|n| &n.name == active),
            "active 要在列表里"
        );
    }
}

#[tokio::test]
#[ignore = "需要真机 ProxyCtl 环境"]
async fn live_snapshot_matches_real_config() {
    let c = cli();
    let paths = detect_root(Some(&repo_root())).unwrap();
    let status = c.run_json(&args(&["status", "--json"]), T).await.unwrap();
    let nodes = NodesFile::load(&paths.nodes_json()).ok();
    let runtime = RuntimeConfig::load(&paths.runtime_config()).ok();
    let hs = HelperState::default();
    let snap = build_snapshot(&status, nodes.as_ref(), runtime.as_ref(), hs, Some(60));

    assert!(!snap.version.is_empty());
    assert_eq!(
        snap.port,
        status.get("port").and_then(|v| v.as_u64()).unwrap() as u16
    );
    // 快照里绝不能出现凭据
    let wire = serde_json::to_string(&snap).unwrap();
    assert!(
        !wire.contains("password") && !wire.contains("uuid"),
        "快照泄漏了凭据"
    );
    assert!(wire.contains("core_version"));
}

#[tokio::test]
#[ignore = "需要真机 ProxyCtl 环境"]
async fn live_route_doctor_stats() {
    let c = cli();
    let route = parse_route(&c.run_json(&args(&["route", "--json"]), T).await.unwrap());
    // 两个名单都可能为空，但字段必须存在且都是字符串数组
    assert!(route.proxy_domains.iter().all(|d| !d.is_empty()));
    assert!(route.direct_domains.iter().all(|d| !d.is_empty()));

    let doctor = parse_doctor(&c.run_json(&args(&["doctor", "--json"]), T).await.unwrap());
    assert!(!doctor.checks.is_empty(), "体检至少有一条检查项");
    assert!(doctor
        .checks
        .iter()
        .all(|c| matches!(c.level.as_str(), "ok" | "info" | "warn" | "error")));

    let samples = parse_stats(
        &c.run_json(&args(&["stats", "--json", "-n", "12"]), T)
            .await
            .unwrap(),
    );
    let traffic = samples_to_traffic(&samples);
    assert!(traffic.len() <= 12);
    assert!(traffic.iter().all(|t| t.down_rate >= 0.0));
}

#[tokio::test]
#[ignore = "需要真机 ProxyCtl 环境"]
async fn live_log_errors_and_tail() {
    let c = cli();
    let out = c.run_text(&args(&["log", "--errors"]), T).await.unwrap();
    let errors = parse_log_errors(&out);
    // 没有报错时 groups 为空是正常的，但解析不能炸
    for g in &errors.groups {
        assert!(!g.title.is_empty());
    }

    let paths = detect_root(Some(&repo_root())).unwrap();
    let src = proxyctl_mac_lib::logs::LogSource::new(paths.singbox_log());
    if src.exists() {
        let entries = src.tail(50).unwrap();
        assert!(entries.iter().all(|e| !e.raw.contains('\u{1b}')));
        assert!(entries.iter().all(|e| e.ts.is_empty() || e.ts.len() == 8));
    }
}

#[tokio::test]
#[ignore = "需要真机 ProxyCtl 环境 + 可用的 Clash API"]
async fn live_clash_api() {
    let paths = detect_root(Some(&repo_root())).unwrap();
    let controller = clash_controller(&paths, 10813);
    let clash = Clash::new(&controller, load_secret(&paths)).expect("Clash 客户端要能建起来");
    let now = clash
        .now()
        .await
        .expect("Clash API 要能读（需要内核在跑）")
        .expect("selector 上要有当前节点");
    assert!(!now.is_empty(), "当前节点名不能为空");
    let all = clash.selector_all().await.unwrap();
    assert!(all.iter().any(|n| n == &now), "当前节点要在候选列表里");
    let payload = clash.connections().await.unwrap();
    assert!(payload.connections.len() < 10_000);
}

#[tokio::test]
#[ignore = "需要真机 ProxyCtl 环境"]
async fn live_helper_status_and_update() {
    let c = cli();
    // helper status 永远 exit 0，未安装时 error 有中文提示
    let hs = c
        .run_json(&args(&["helper", "status", "--json"]), T)
        .await
        .unwrap();
    assert!(hs.get("socket").is_some(), "socket 字段必须存在");
    assert_eq!(
        hs.get("socket").and_then(|v| v.as_str()),
        Some(helper::SOCKET_PATH)
    );

    // update --check 依赖 GitHub Releases，拿不到时 ok=false（不是崩溃）
    if let Ok(v) = c.run_json(&args(&["update", "--check", "--json"]), T).await {
        let u = parse_update(&v, "0.3.2");
        assert!(!u.current.is_empty());
        if !u.ok {
            assert!(v.get("error").is_some(), "失败时要有 error 文案");
        }
    }
}
