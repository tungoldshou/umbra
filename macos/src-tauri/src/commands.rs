//! 前端能调用的 25 个命令（名字与 macos/src/lib/backend.ts 一一对应）。
//!
//! 每个命令都遵循同一套路：
//! 1. 从 AppState 取 **clone 出来的** 设置/路径/CLI（绝不跨 await 持锁）；
//! 2. 调 CLI 或助手，把错误包成 AppError（前端能直接 toast）；
//! 3. 顺手更新缓存，并 `events::nudge()` 让事件循环立刻推一帧新状态，
//!    这样用户点完「启动」不用等 3 秒轮询才看到变化。

use crate::clash::Clash;
use crate::cli::{
    parse_advise, parse_ai_check, parse_ai_config, parse_apply, parse_ask, parse_doctor,
    parse_explain, parse_list, parse_log_errors, parse_route, parse_route_change,
    parse_rules_update, parse_stats, parse_status, parse_switch, parse_test, parse_update,
    samples_to_traffic,
};
use crate::config::{clash_controller, load_secret, ClientCfg, NodesFile, Paths, RuntimeConfig};
use crate::dto::{
    AdviseReport, AiCheckReport, AiConfigSafe, ApplyResult, AskResult, Bootstrap,
    ConnectionsPayload, DelayMap, DoctorReport, ExplainResult, HelperState, LogEntry, LogErrors,
    NodeList, PrivResult, RouteChange, RouteLists, RulesUpdateResult, Settings, Snapshot,
    SwitchResult, TrafficSample, UpdateInfo,
};
use crate::error::{AppError, AppResult};
use crate::events;
use crate::helper;
use crate::logs::LogSource;
use crate::state::AppState;
use crate::sys;
use serde_json::Value;
use std::time::Duration;
use tauri::{AppHandle, Manager, State};

// 超时：原生 CLI 正常命令都在 1s 内；留大余量是为了「机器很卡/内核在重启」时
// 不误报超时。测速/体检/升级这类会碰网络或遍历节点的单独给更长的时间。
const T_QUICK: Duration = Duration::from_secs(25);
/// `apply` 会渲染配置、做校验、热应用，必要时还会走一次预检重启；
/// 25s 在慢机器/大规则集上不够，容易出现「CLI 还在跑，前端已经超时」。
const T_APPLY: Duration = Duration::from_secs(120);
const T_DOCTOR: Duration = Duration::from_secs(150);
const T_TEST: Duration = Duration::from_secs(180);
const T_SWITCH: Duration = Duration::from_secs(90);
const T_UPDATE: Duration = Duration::from_secs(150);
const T_PRIV: Duration = Duration::from_secs(240);

// ---------------------------------------------------------------- 内部工具

fn jargs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// 拼 `["status", "--json"]` 这种参数表。
fn args_with_json(cmd: &str, extra: &[String]) -> Vec<String> {
    let mut v = vec![cmd.to_string()];
    v.extend(extra.iter().cloned());
    v.push("--json".into());
    v
}

/// 把特权动作翻译成助手的 (cmd, args)。
///
/// 助手的白名单是**精确 argv**，所以客户端必须先做这层映射；多余/非法参数在这里拒掉，
/// 不要指望助手兜底（那样用户看到的是 forbidden，不如这里给个准确提示）。
pub fn resolve_priv_action(action: &str, args: &[String]) -> AppResult<(String, Vec<String>)> {
    let a = action.trim();
    match a {
        "up" => Ok(("up".into(), jargs(&["--tun"]))),
        "down" => Ok(("down".into(), vec![])),
        // restart 有三种语义：--tun = 重启后进入 TUN 全局接管；--no-tun = 退出 TUN
        // 回到系统代理模式；不带参数 = 沿用当前模式。
        // 这里曾经把 args 整个丢掉：面板上的「TUN 开关」发的是 restart + ["--tun"]，
        // 到了助手手里只剩 `restart`，内核被重启成 mixed 模式、nodes.json 里
        // tun.enabled 仍是 false，于是 UI 一直显示「未启用」。
        // 助手白名单只认 `restart` / `restart --tun` / `restart --no-tun` 三种精确 argv。
        "restart" => match args {
            [] => Ok(("restart".into(), vec![])),
            [only] if only.as_str() == "--tun" => Ok(("restart".into(), jargs(&["--tun"]))),
            [only] if only.as_str() == "--no-tun" => Ok(("restart".into(), jargs(&["--no-tun"]))),
            _ => Err(AppError::invalid_arg(format!(
                "restart 只接受 --tun 或 --no-tun：{args:?}"
            ))),
        },
        "repair" => Ok(("repair".into(), vec![])),
        "doctor" | "doctor_fix" | "doctor-fix" => Ok(("doctor".into(), jargs(&["--fix"]))),
        "ping" => Ok(("ping".into(), vec![])),
        "dns" => {
            let mode = args.first().map(String::as_str).unwrap_or("");
            match mode {
                "on" => Ok(("dns".into(), jargs(&["on"]))),
                "off" => Ok(("dns".into(), jargs(&["off"]))),
                _ => Err(AppError::invalid_arg("DNS 操作需要参数 on 或 off")),
            }
        }
        other => Err(AppError::invalid_arg(format!(
            "不支持的特权动作：{other}（可用：up / down / restart / dns on|off / repair / doctor）"
        ))),
    }
}

/// 清洗域名列表：去空白、去空项、去重、保持顺序。
/// **拒绝以 `-` 开头的项** —— 否则 `--json` 这类会被 argparse 当成开关，命令语义就跑偏了。
pub fn validate_domains(domains: &[String]) -> AppResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for d in domains {
        let t = d.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('-') {
            return Err(AppError::invalid_arg(format!("域名不能以 - 开头：{t}")));
        }
        if t.chars().any(char::is_whitespace) {
            return Err(AppError::invalid_arg(format!("域名不能含空格：{t}")));
        }
        if t.chars().count() > 253 {
            return Err(AppError::invalid_arg("域名太长（超过 253 字符）"));
        }
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    if out.is_empty() {
        return Err(AppError::invalid_arg("至少需要一个域名"));
    }
    Ok(out)
}

/// 从 status --json 的原始 JSON + 本地配置文件拼出前端要的 Snapshot。
///
/// 为什么要合并：`status --json` 里没有 active_type / tun_iface / dns / block_quic，
/// 这些只有 nodes.json / runtime/config.json 有；而 running/pid/sysproxy 只有 status 有。
pub fn build_snapshot(
    status: &Value,
    nodes: Option<&NodesFile>,
    runtime: Option<&RuntimeConfig>,
    helper_state: HelperState,
    uptime_sec: Option<u64>,
) -> Snapshot {
    let st = parse_status(status);
    let client = nodes.map(|n| &n.client);

    let active = st.active.clone();
    let active_server = st
        .active_server
        .clone()
        .or_else(|| nodes.and_then(|n| active.as_deref().and_then(|a| n.server_of(a))));
    let active_type = nodes.and_then(|n| active.as_deref().and_then(|a| n.kind_of(a)));

    let tun_enabled = client.map(|c| c.tun.enabled).unwrap_or(st.tun_configured);
    let tun_iface = if st.running {
        runtime.and_then(|r| r.tun_iface())
    } else {
        None
    };

    // DNS 展示的是「上游是谁」（DoH URL / IP），不是 tun 网卡地址——
    // 前端 Overview 把它当"当前 DNS"给人看，塞 172.19.0.1/30 会误导。
    let mut dns: Vec<String> = client.map(ClientCfg::dns_servers).unwrap_or_default();
    if dns.is_empty() {
        if let Some(addr) = client
            .map(|c| c.tun.dns_addr.clone())
            .filter(|s| !s.is_empty())
        {
            dns.push(addr);
        }
    }

    Snapshot {
        running: st.running,
        pid: st.pid,
        // 端口以 status 为准，其次看正在跑的 runtime 配置，最后退回 nodes.json / 默认值。
        port: if st.port != 0 {
            st.port
        } else {
            runtime
                .and_then(|r| r.mixed_port())
                .or(client.map(|c| c.mixed_port))
                .unwrap_or(10808)
        },
        api_port: if st.api_port != 0 {
            st.api_port
        } else {
            client.map(|c| c.api_port).unwrap_or(10813)
        },
        active,
        active_server,
        active_type,
        clash_mode: st.clash_mode,
        ai_node: st.ai_node,
        tun_enabled,
        tun_ready: st.tun_ready,
        tun_iface,
        dns,
        dns_misconfigured: st.dns_misconfigured,
        ad_block: st.ad_block || client.map(|c| c.ad_block).unwrap_or(false),
        block_quic: client.map(|c| c.block_quic).unwrap_or(false),
        sysproxy: st.sysproxy,
        uptime_sec: if st.running { uptime_sec } else { None },
        version: st.version,
        core_version: st.core_version,
        helper: helper_state,
        applied: st.applied,
        updated_at: sys::now_unix(),
    }
}

/// 查助手状态。策略：先 ping socket（快、能确认 running），
/// 不通再用 `proxyctl helper status --json`（慢 ~150ms，但能给出 installed/error 细节）。
pub async fn query_helper(state: &AppState) -> HelperState {
    let socket = helper::socket_path();
    let (running, version, ping_err) = helper::ping(&socket).await;
    if running {
        return HelperState {
            installed: true,
            running: true,
            version,
            socket: helper::SOCKET_PATH.to_string(),
            error: None,
        };
    }

    let cli = state.cli();
    if let Ok(v) = cli
        .run_json(&jargs(&["helper", "status", "--json"]), T_QUICK)
        .await
    {
        if v.get("ok").and_then(Value::as_bool).unwrap_or(false) || v.get("installed").is_some() {
            return HelperState {
                installed: v.get("installed").and_then(Value::as_bool).unwrap_or(false),
                running: v.get("running").and_then(Value::as_bool).unwrap_or(false),
                version: v
                    .get("version")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                socket: v
                    .get("socket")
                    .and_then(Value::as_str)
                    .unwrap_or(helper::SOCKET_PATH)
                    .to_string(),
                error: v.get("error").and_then(Value::as_str).map(str::to_string),
            };
        }
    }

    // CLI 太老没有 helper 子命令：退化成「文件在不在」。
    HelperState {
        installed: helper::installed(),
        running: false,
        version: None,
        socket: helper::SOCKET_PATH.to_string(),
        error: ping_err,
    }
}

/// 读本地配置（读不到就当没有，不能让 snapshot 因此失败）。
fn read_local(paths: &Paths) -> (Option<NodesFile>, Option<RuntimeConfig>) {
    (
        NodesFile::load(&paths.nodes_json()).ok(),
        RuntimeConfig::load(&paths.runtime_config()).ok(),
    )
}

fn clash_of(paths: &Paths) -> Clash {
    let port = NodesFile::load(&paths.nodes_json())
        .map(|n| n.client.api_port)
        .unwrap_or(10813);
    let controller = clash_controller(paths, port);
    Clash::new(&controller, load_secret(paths))
        .unwrap_or_else(|_| Clash::new("127.0.0.1:10813", None).expect("常量地址不会失败"))
}

/// 取当前快照（命令和事件循环共用）。`fresh_helper=false` 时用缓存，避免每 3s ping 一次。
pub async fn snapshot_now(state: &AppState, fresh_helper: bool) -> AppResult<Snapshot> {
    let cli = state.cli();
    let paths = state.paths();
    let v = cli.run_json(&jargs(&["status", "--json"]), T_QUICK).await?;
    let (nodes, runtime) = read_local(&paths);
    let helper_state = if fresh_helper {
        query_helper(state).await
    } else {
        state.cached_helper()
    };
    let pid = v.get("pid").and_then(Value::as_u64).map(|p| p as u32);
    let uptime = match pid {
        Some(pid) => sys::process_etime(pid).await,
        None => None,
    };
    let snap = build_snapshot(&v, nodes.as_ref(), runtime.as_ref(), helper_state, uptime);
    state.cache_snapshot(&snap);
    state.cache_helper(&snap.helper);
    Ok(snap)
}

// ---------------------------------------------------------------- 启动 / 快照

#[tauri::command]
pub async fn bootstrap(state: State<'_, AppState>) -> AppResult<Bootstrap> {
    let settings = state.settings();
    let paths = state.paths();

    // 一次 status 同时拿到 version/core_version/running —— 少起一个 CLI 进程。
    let mut boot = Bootstrap {
        root: paths.root.display().to_string(),
        version: String::new(),
        core_version: String::new(),
        helper: state.cached_helper(),
        settings: settings.clone(),
    };

    if !paths.looks_like_root() {
        return Err(AppError::cli_missing(&paths.root));
    }

    boot.helper = query_helper(&state).await;
    state.cache_helper(&boot.helper);

    match snapshot_now(&state, false).await {
        Ok(snap) => {
            boot.version = snap.version;
            boot.core_version = snap.core_version;
            // 快照里也带上最新助手状态
            boot.helper = snap.helper;
        }
        Err(e) => {
            // 内核没跑/配置坏了不该挡住应用启动：前端仍然要能打开设置页去修。
            eprintln!("[proxyctl] bootstrap: 取快照失败：{e}");
        }
    }
    Ok(boot)
}

#[tauri::command]
pub async fn snapshot(state: State<'_, AppState>) -> AppResult<Snapshot> {
    snapshot_now(&state, false).await
}

// ---------------------------------------------------------------- 节点

#[tauri::command]
pub async fn list_nodes(state: State<'_, AppState>, refresh: Option<bool>) -> AppResult<NodeList> {
    let paths = state.paths();
    if refresh.unwrap_or(false) {
        // refresh=true：让 CLI 重新扫一遍（用户刚改了 nodes.json 时用）。
        let cli = state.cli();
        let v = cli.run_json(&jargs(&["list", "--json"]), T_QUICK).await?;
        return Ok(parse_list(&v));
    }
    // 默认直接读文件：省一次 CLI 进程，节点页秒开。
    match NodesFile::load(&paths.nodes_json()) {
        Ok(nf) => Ok(nf.to_node_list()),
        Err(_) => {
            let cli = state.cli();
            let v = cli.run_json(&jargs(&["list", "--json"]), T_QUICK).await?;
            Ok(parse_list(&v))
        }
    }
}

#[tauri::command]
pub async fn set_node_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    enabled: bool,
) -> AppResult<NodeList> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::invalid_arg("节点名不能为空"));
    }
    // enable/disable 是用户级命令（只改 nodes.json），不需要特权助手。
    // 停用当前节点时 proxyctl 会自动把 active 换到下一个可用节点，所以返回最新列表。
    let cli = state.cli();
    let verb = if enabled { "enable" } else { "disable" };
    cli.run_text(&jargs(&[verb, name.as_str()]), T_QUICK)
        .await?;
    let paths = state.paths();
    let nf = NodesFile::load(&paths.nodes_json())?;
    events::nudge(&app);
    Ok(nf.to_node_list())
}

#[tauri::command]
pub async fn switch_node(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    group: Option<String>,
) -> AppResult<SwitchResult> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::invalid_arg("节点名不能为空"));
    }
    let grp = group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("proxy");
    if grp != "proxy" && grp != "ai" {
        return Err(AppError::invalid_arg(format!("未知策略组：{grp}")));
    }
    let cli = state.cli();
    let mut args = vec!["switch".to_string(), name.clone()];
    if grp != "proxy" {
        args.push("--group".into());
        args.push(grp.into());
    }
    args.push("--json".into());
    let v = cli.run_json(&args, T_SWITCH).await?;
    let res = parse_switch(&v);
    if !res.ok {
        return Err(
            AppError::new("switch_failed", format!("切换到 {name} 失败"))
                .hint("确认节点存在且没被停用；也可以在终端跑 `proxyctl switch <name>` 看原因"),
        );
    }
    events::nudge(&app);
    Ok(res)
}

#[tauri::command]
pub async fn set_mode(
    app: AppHandle,
    state: State<'_, AppState>,
    mode: String,
) -> AppResult<String> {
    let canon = match mode.trim().to_ascii_lowercase().as_str() {
        "rule" => "Rule",
        "global" => "Global",
        "direct" => "Direct",
        other => {
            return Err(AppError::invalid_arg(format!(
                "未知分流模式：{other}（可选：Rule / Global / Direct）"
            )))
        }
    };
    let paths = state.paths();
    let res = clash_of(&paths).set_mode(canon).await?;
    events::nudge(&app);
    Ok(res)
}

#[tauri::command]
pub async fn close_connection(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> AppResult<()> {
    let id = id.trim().to_string();
    if id.is_empty() {
        return Err(AppError::invalid_arg("连接 ID 不能为空"));
    }
    let paths = state.paths();
    clash_of(&paths).close_connection(&id).await?;
    events::nudge(&app);
    Ok(())
}

#[tauri::command]
pub async fn test_nodes(
    state: State<'_, AppState>,
    names: Option<Vec<String>>,
) -> AppResult<DelayMap> {
    let cli = state.cli();
    let mut extra: Vec<String> = names
        .unwrap_or_default()
        .into_iter()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty() && !n.starts_with('-'))
        .collect();
    if !extra.is_empty() {
        extra.sort();
        extra.dedup();
    }
    let v = cli
        .run_json(&args_with_json("test", &extra), T_TEST)
        .await?;
    Ok(parse_test(&v))
}

// ---------------------------------------------------------------- 连接 / 流量

#[tauri::command]
pub async fn connections(state: State<'_, AppState>) -> AppResult<ConnectionsPayload> {
    // 内核没跑时 Clash API 必然连不上，这是正常状态而不是错误：
    // 直接给空列表，否则前端每次轮询都会弹一个「无法读取连接列表」的 toast。
    if matches!(state.cached_snapshot().map(|s| s.running), Some(false)) {
        return Ok(ConnectionsPayload {
            connections: Vec::new(),
            download_total: 0,
            upload_total: 0,
        });
    }
    let paths = state.paths();
    clash_of(&paths).connections().await
}

#[tauri::command]
pub async fn traffic_history(
    state: State<'_, AppState>,
    hours: Option<u32>,
) -> AppResult<Vec<TrafficSample>> {
    // 采样是 5 分钟一条：n = hours * 12。上限 7 天，别让 CLI 读太大的文件。
    let hours = hours.unwrap_or(24).clamp(1, 168);
    let n = (hours as usize * 12).clamp(1, 2016);

    let cli = state.cli();
    let args = vec![
        "stats".to_string(),
        "--json".to_string(),
        "-n".to_string(),
        n.to_string(),
    ];
    match cli.run_json(&args, T_QUICK).await {
        Ok(v) => {
            let samples = parse_stats(&v);
            // 只按条数取尾部是不够的：stats.json 会因为机器休眠留下跨越数天的空洞，
            // 「最后 288 条」可能横跨 3 天，图上标着「24 小时」却画了 72 小时，
            // 旧采样里的高值还会把 y 轴顶起来。这里按时间窗过滤。
            let cutoff = sys::now_unix() as i64 - hours as i64 * 3600;
            let windowed: Vec<_> = samples
                .iter()
                .filter(|s| {
                    crate::cli::parse_iso_ts(&s.at)
                        .map(|t| t >= cutoff)
                        .unwrap_or(false)
                })
                .cloned()
                .collect();
            // 以前窗口内不足 2 条会退回「全部原始尾部」：时间窗写着 1 小时，
            // 图里却画了两天前的高峰，y 轴被顶到根本看不出当前流量。宁可空图也不撒谎。
            let traffic = samples_to_traffic(&windowed);
            state.push_traffic(traffic.clone());
            // 直接返回本次窗口的序列，而不是再从环形缓冲取尾部——缓冲里可能还留着
            // 上一次更大窗口的旧采样，混进来会把时间轴弄乱。
            return Ok(traffic);
        }
        Err(e) => {
            // 内核没跑时 stats 会失败；此时返回内存里已有的采样，页面画空图而不是弹错误。
            eprintln!("[proxyctl] traffic_history: {e}");
        }
    }
    Ok(state.traffic(n))
}

// ---------------------------------------------------------------- 分流规则

#[tauri::command]
pub async fn route(state: State<'_, AppState>) -> AppResult<RouteLists> {
    let cli = state.cli();
    let v = cli.run_json(&jargs(&["route", "--json"]), T_QUICK).await?;
    Ok(parse_route(&v))
}

#[tauri::command]
pub async fn set_route(
    app: AppHandle,
    state: State<'_, AppState>,
    kind: String,
    action: String,
    domains: Vec<String>,
) -> AppResult<RouteChange> {
    let kind = kind.trim().to_string();
    let action = action.trim().to_string();
    if kind != "proxy" && kind != "direct" && kind != "ai" {
        return Err(AppError::invalid_arg(format!("未知的分流目标：{kind}")));
    }
    let cli = state.cli();

    let (args, tag) = match action.as_str() {
        "add" => {
            let list = validate_domains(&domains)?;
            let mut args = if kind == "direct" {
                vec!["deny".to_string()]
            } else {
                vec!["allow".to_string()]
            };
            if kind == "ai" {
                args.push("--ai".into());
            }
            args.extend(list);
            args.push("--json".into());
            (args, "add".to_string())
        }
        "remove" => {
            let list = validate_domains(&domains)?;
            let mut args = vec![
                "route".to_string(),
                "rm".to_string(),
                "--kind".to_string(),
                kind.clone(),
            ];
            args.extend(list);
            args.push("--json".into());
            (args, "remove".to_string())
        }
        "clear" => (
            vec![
                "route".to_string(),
                "clear".to_string(),
                "--kind".to_string(),
                kind.clone(),
                "--json".into(),
            ],
            "clear".to_string(),
        ),
        other => return Err(AppError::invalid_arg(format!("未知的操作：{other}"))),
    };

    let v = cli.run_json(&args, T_APPLY).await?;
    let change = parse_route_change(&v, &kind, &tag);
    if !change.ok {
        let detail = if change.detail.trim().is_empty() {
            "修改分流规则失败".to_string()
        } else {
            change.detail.trim().to_string()
        };
        return Err(AppError::new("route_failed", detail)
            .hint("看「日志」页的报错，或跑 proxyctl route --json 检查 nodes.json 是否可写"));
    }
    events::nudge(&app);
    Ok(change)
}

#[tauri::command]
pub async fn set_process_route(
    app: AppHandle,
    state: State<'_, AppState>,
    kind: String,
    action: String,
    names: Vec<String>,
) -> AppResult<RouteChange> {
    let kind = kind.trim().to_string();
    let action = action.trim().to_string();
    if kind != "proxy" && kind != "direct" {
        return Err(AppError::invalid_arg(format!("未知的进程分流目标：{kind}")));
    }
    let cleaned: Vec<String> = names
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
        .collect();
    if matches!(action.as_str(), "add" | "remove") && cleaned.is_empty() {
        return Err(AppError::invalid_arg(
            "请输入有效的进程名（如 WeChat / Cursor）",
        ));
    }
    let mut args = vec!["process".to_string()];
    match action.as_str() {
        "add" => {
            args.push(if kind == "proxy" {
                "allow".into()
            } else {
                "deny".into()
            });
            args.extend(cleaned);
        }
        "remove" => {
            args.push("rm".into());
            args.extend(cleaned);
        }
        "clear" => {
            args.push("clear".into());
            args.push("--kind".into());
            args.push(kind.clone());
        }
        other => return Err(AppError::invalid_arg(format!("未知的进程操作：{other}"))),
    }
    args.push("--json".into());
    let cli = state.cli();
    let v = cli.run_json(&args, T_APPLY).await?;
    let change = parse_route_change(&v, &kind, &action);
    events::nudge(&app);
    Ok(change)
}

#[tauri::command]
pub async fn rules_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<RulesUpdateResult> {
    let cli = state.cli();
    let v = cli
        .run_json(&jargs(&["rules", "update", "--json"]), T_TEST)
        .await?;
    events::nudge(&app);
    Ok(parse_rules_update(&v))
}

#[tauri::command]
pub async fn check_ai(
    app: AppHandle,
    state: State<'_, AppState>,
    nodes: Option<Vec<String>>,
    cached: Option<bool>,
    auto_bind: Option<bool>,
) -> AppResult<AiCheckReport> {
    let cli = state.cli();
    let mut args = vec!["check-ai".to_string()];
    if cached.unwrap_or(false) {
        args.push("--cached".into());
    }
    if auto_bind.unwrap_or(false) {
        args.push("--auto-bind".into());
    }
    if let Some(list) = nodes {
        for n in list {
            let t = n.trim();
            if !t.is_empty() && !t.starts_with('-') {
                args.push(t.to_string());
            }
        }
    }
    args.push("--json".into());
    let v = cli.run_json(&args, T_TEST).await?;
    if auto_bind.unwrap_or(false) {
        events::nudge(&app);
    }
    Ok(parse_ai_check(&v))
}

#[tauri::command]
pub async fn advise(state: State<'_, AppState>, use_llm: Option<bool>) -> AppResult<AdviseReport> {
    let cli = state.cli();
    let mut args = vec!["advise".to_string()];
    if use_llm.unwrap_or(false) {
        args.push("--llm".into());
    }
    args.push("--json".into());
    let v = cli.run_json(&args, T_SWITCH).await?;
    Ok(parse_advise(&v))
}

#[tauri::command]
pub async fn ask_ai(
    state: State<'_, AppState>,
    question: String,
    no_llm: Option<bool>,
) -> AppResult<AskResult> {
    let q = question.trim().to_string();
    if q.is_empty() {
        return Err(AppError::invalid_arg("请输入问题"));
    }
    let cli = state.cli();
    let mut args = vec!["ask".to_string()];
    if no_llm.unwrap_or(false) {
        args.push("--no-llm".into());
    }
    args.push("--json".into());
    args.push("--".into());
    args.push(q);
    let v = cli.run_json(&args, T_SWITCH).await?;
    Ok(parse_ask(&v))
}

#[tauri::command]
pub async fn ai_config_get(state: State<'_, AppState>) -> AppResult<AiConfigSafe> {
    let cli = state.cli();
    let v = cli
        .run_json(&jargs(&["ai-config", "--json"]), T_QUICK)
        .await?;
    Ok(parse_ai_config(&v))
}

#[tauri::command]
pub async fn ai_config_save(
    state: State<'_, AppState>,
    provider: Option<String>,
    endpoint: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
) -> AppResult<AiConfigSafe> {
    let cli = state.cli();
    let mut args = vec!["ai-config".to_string()];
    if let Some(p) = provider.filter(|s| matches!(s.as_str(), "openai" | "anthropic" | "ollama")) {
        args.push("--provider".into());
        args.push(p);
    }
    if let Some(ep) = endpoint {
        args.push("--endpoint".into());
        args.push(ep.trim().to_string());
    }
    if let Some(m) = model {
        args.push("--model".into());
        args.push(m.trim().to_string());
    }
    if let Some(k) = api_key {
        args.push("--api-key".into());
        args.push(k.trim().to_string());
    }
    args.push("--json".into());
    let v = cli.run_json(&args, T_QUICK).await?;
    Ok(parse_ai_config(&v))
}

/// 应用配置：只跑用户级的 `proxyctl apply --json`（不传 `--restart`）。
///
/// 为什么不在 Rust 里偷偷加 `--restart`：`apply --restart` 会以**当前用户**身份
/// 重启内核，TUN 模式下必然因权限不足失败；即使侥幸成功，也绕过了特权助手的
/// 预检/回滚/停机统计。需要重启时统一走设置页的「重启内核」按钮 →
/// `privileged("restart")`（特权助手，TUN 模式也免 sudo）。
///
/// 失败/回滚**不在这里压成字符串 Err**：`ApplyResult` 带着 `state` / `code` /
/// `detail` 原样交给前端，由界面按 rolled_back / failed 给出准确文案。
#[tauri::command]
pub async fn apply_config(app: AppHandle, state: State<'_, AppState>) -> AppResult<ApplyResult> {
    let cli = state.cli();
    let args = jargs(&["apply", "--json"]);
    let v = cli.run_json(&args, T_APPLY).await?;
    let result = parse_apply(&v);
    if result.restarted || !result.applied.is_empty() {
        // 内核状态变了：让事件循环立刻推一帧新快照，不用等 3 秒轮询
        events::nudge(&app);
    }
    // 只有 CLI 根本跑不起来 / 超时 / stdout 没有 JSON 才进 Err（run_json 已处理）；
    // 业务失败（校验不过、锁超时、回滚、内核已停）都保留结构交给前端。
    Ok(result)
}

#[tauri::command]
pub async fn explain(state: State<'_, AppState>, domain: String) -> AppResult<Vec<ExplainResult>> {
    let domain = domain.trim().to_string();
    if domain.is_empty() {
        return Err(AppError::invalid_arg("请输入要查询的域名"));
    }
    if domain.starts_with('-') {
        return Err(AppError::invalid_arg("域名不能以 - 开头"));
    }
    let cli = state.cli();
    let v = cli
        .run_json(&args_with_json("explain", &[domain]), T_QUICK)
        .await?;
    Ok(parse_explain(&v))
}

// ---------------------------------------------------------------- 体检 / 修复

#[tauri::command]
pub async fn doctor(state: State<'_, AppState>) -> AppResult<DoctorReport> {
    let cli = state.cli();
    let v = cli
        .run_json(&jargs(&["doctor", "--json"]), T_DOCTOR)
        .await?;
    Ok(parse_doctor(&v))
}

#[tauri::command]
pub async fn doctor_fix(state: State<'_, AppState>) -> AppResult<PrivResult> {
    run_privileged(&state, "doctor", &[]).await
}

// ---------------------------------------------------------------- 日志

#[tauri::command]
pub async fn logs(state: State<'_, AppState>, count: Option<usize>) -> AppResult<Vec<LogEntry>> {
    let paths = state.paths();
    let src = LogSource::new(paths.singbox_log());
    if !src.exists() {
        return Err(
            AppError::not_found("还没有内核日志（内核从未启动过，或日志被清掉了）")
                .hint("先启动一次内核，日志会写到 runtime/sing-box.log"),
        );
    }
    let n = count.unwrap_or(300).clamp(1, 5000);
    src.tail(n)
}

#[tauri::command]
pub async fn log_errors(state: State<'_, AppState>) -> AppResult<LogErrors> {
    let cli = state.cli();
    let text = cli.run_text(&jargs(&["log", "--errors"]), T_DOCTOR).await?;
    Ok(parse_log_errors(&text))
}

#[tauri::command]
pub async fn open_log_folder(state: State<'_, AppState>) -> AppResult<()> {
    let paths = state.paths();
    LogSource::new(paths.singbox_log()).open_folder()
}

// ---------------------------------------------------------------- 升级

#[tauri::command]
pub async fn check_update(state: State<'_, AppState>) -> AppResult<UpdateInfo> {
    let cli = state.cli();
    let current = state
        .cached_snapshot()
        .map(|s| s.version)
        .filter(|v| !v.is_empty())
        .unwrap_or_default();
    // 发布源不可用时 CLI 会返回 {ok:false,...} 且退出码非 0 —— run_json 仍能解析出 JSON。
    let v = cli
        .run_json(&jargs(&["update", "--check", "--json"]), T_UPDATE)
        .await?;
    let info = parse_update(&v, &current);
    // CLI 拿不到发布源时给的是 {ok:false,error,source}：这时既不能说"已是最新"
    // （等于骗用户），也不能给 latest=None 让界面显示"可更新到 新版本"。
    // 直接报错，前端两处调用点都会 catch 成「检查更新失败」并带上这句提示。
    if !info.ok {
        let why = crate::cli::as_opt_str(v.get("error")).unwrap_or_else(|| "发布源不可用".into());
        return Err(AppError::new("update_unreachable", why)
            .hint("检查网络或代理（GitHub Releases 需要能直连），也可以稍后再试"));
    }
    Ok(info)
}

// ---------------------------------------------------------------- 特权助手

#[tauri::command]
pub async fn helper(state: State<'_, AppState>) -> AppResult<HelperState> {
    let st = query_helper(&state).await;
    state.cache_helper(&st);
    Ok(st)
}

async fn run_privileged(_state: &AppState, action: &str, args: &[String]) -> AppResult<PrivResult> {
    let (cmd, cargs) = resolve_priv_action(action, args)?;
    let socket = helper::socket_path();
    let resp = helper::call(&socket, &cmd, &cargs, helper::EXEC_TIMEOUT).await?;
    let result = resp.to_priv_result();
    // restart 的回滚/失败要抢在通用 !ok 分支前面：helperd 对非零 rc 回 ok=false，
    // 若先走通用分支，code=4/5 会被错报成普通 helper_failed。
    if action == "restart" && matches!(result.code, 4 | 5) {
        if let Some(err) = helper_exit_error(&cmd, action, &result) {
            return Err(err);
        }
    }
    if !result.ok {
        // 助手明确拒绝（forbidden/invalid/busy/timeout）时，前端要看到原因而不是「成功」。
        // hint 必须跟着 code 走：以前一律劝「重装助手」，于是 busy/timeout 这种
        // 纯等几秒就好的情况也在诱导用户走一次要输密码的重装。
        let code = resp.code_str().unwrap_or_else(|| "failed".into());
        let hint = match code.as_str() {
            "forbidden" => "当前用户不在特权助手白名单：去设置里重装一次助手",
            "invalid" | "too_large" => "客户端与特权助手版本不一致，重装助手即可",
            "busy" | "timeout" => "助手正忙或上一条命令还没结束，等几秒再试",
            _ => "如果提示未安装/未授权，去设置里重装特权助手",
        };
        return Err(AppError::new(format!("helper_{code}"), result.err.clone()).hint(hint));
    }

    // 纵深防御：旧版 helperd（< 0.3.6）对非 doctor 命令只回 ok = (rc == 0)，
    // 但也可能把「重启后新配置起不来、已回滚」错报成 ok=true + code=4/5。
    if let Some(err) = helper_exit_error(&cmd, action, &result) {
        return Err(err);
    }
    Ok(result)
}

/// 把特权助手的非零退出码翻译成前端能分辨的错误。
///
/// `doctor --fix` 的退出码 1 表示"发现问题但已修复"，所以 doctor 不看 code。
/// 单独抽成纯函数，契约测试才能在不起 Tauri 的情况下覆盖 4/5。
fn helper_exit_error(cmd: &str, action: &str, result: &PrivResult) -> Option<AppError> {
    if cmd == "doctor" || result.code == 0 {
        return None;
    }
    let detail = if result.err.trim().is_empty() {
        format!("特权操作退出码 {}", result.code)
    } else {
        result.err.trim().to_string()
    };
    if action == "restart" && result.code == 4 {
        return Some(
            AppError::new(
                "restart_rolled_back",
                format!("新配置启动失败，已回滚到旧配置：{detail}"),
            )
            .hint("新配置启动失败，已自动回滚到旧配置，内核仍在跑旧配置"),
        );
    }
    if action == "restart" && result.code == 5 {
        return Some(
            AppError::new(
                "restart_failed",
                format!("新配置启动失败且回滚失败：{detail}"),
            )
            .hint("新配置启动失败且回滚失败，内核当前已停止，请检查配置并重新启动"),
        );
    }
    Some(
        AppError::new(format!("helper_exit_{}", result.code), detail)
            .hint("命令没有成功：看「日志」页，或在终端手跑同一条 proxyctl 命令"),
    )
}

#[tauri::command]
pub async fn privileged(
    app: AppHandle,
    state: State<'_, AppState>,
    action: String,
    args: Option<Vec<String>>,
) -> AppResult<PrivResult> {
    let res = run_privileged(&state, &action, &args.unwrap_or_default()).await?;
    events::nudge(&app);
    Ok(res)
}

#[tauri::command]
pub async fn helper_install(app: AppHandle, state: State<'_, AppState>) -> AppResult<PrivResult> {
    install_or_uninstall(app, state, false).await
}

#[tauri::command]
pub async fn helper_uninstall(app: AppHandle, state: State<'_, AppState>) -> AppResult<PrivResult> {
    install_or_uninstall(app, state, true).await
}

async fn install_or_uninstall(
    app: AppHandle,
    state: State<'_, AppState>,
    uninstall: bool,
) -> AppResult<PrivResult> {
    let paths = state.paths();
    if !paths.looks_like_root() {
        return Err(AppError::cli_missing(&paths.root));
    }
    let line = helper::install_command_line(&paths.root, uninstall);
    let res = helper::run_admin(&line, T_PRIV).await?;
    if res.code == -128 {
        // 用户在系统弹窗点了取消：不是错误，前端不该弹红色 toast。
        return Err(AppError::new("cancelled", "已取消（未授予管理员权限）"));
    }
    if !res.ok {
        return Err(AppError::new(
            "helper_install_failed",
            format!(
                "{}失败：{}",
                if uninstall { "卸载" } else { "安装" },
                if res.err.is_empty() {
                    res.out.clone()
                } else {
                    res.err.clone()
                }
            ),
        )
        .hint("可以用 `sudo proxyctl helper install` 在终端里看完整报错"));
    }

    // 装完/卸完立刻刷新状态，别让用户盯着「未安装」等下一轮轮询。
    tokio::time::sleep(Duration::from_millis(300)).await;
    let st = query_helper(&state).await;
    state.cache_helper(&st);
    events::nudge(&app);
    Ok(res)
}

// ---------------------------------------------------------------- 设置 / 窗口

#[tauri::command]
pub async fn settings(state: State<'_, AppState>) -> AppResult<Settings> {
    Ok(state.settings())
}

#[tauri::command]
pub async fn save_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    patch: Value,
) -> AppResult<Settings> {
    // 读-改-写必须串行：前端四个开关是 fire-and-forget，快速连点时两次 save 会
    // 各自基于同一份旧值合并，后写的静默吃掉先写的。
    let _guard = state.lock_settings().await;
    let prev = state.settings();
    let mut next = prev.clone();
    if !next.apply_patch(&patch) {
        return Ok(next);
    }

    let need_reinit = next.root != prev.root;
    if need_reinit {
        // 根目录写错时直接报错，不落盘 —— 否则下次启动应用会指向不存在的目录。
        next = state.reinit(next)?;
    } else {
        state.set_settings(next.clone());
    }
    next.save()?;

    if next.launch_at_login != prev.launch_at_login {
        apply_autostart(&app, next.launch_at_login);
    }
    crate::tray::apply_settings(&app, &next);
    events::nudge(&app);
    Ok(next)
}

fn apply_autostart(app: &AppHandle, enable: bool) {
    use tauri_plugin_autostart::ManagerExt;
    let manager = app.autolaunch();
    let result = if enable {
        manager.enable()
    } else {
        manager.disable()
    };
    if let Err(e) = result {
        // 登录项写失败不致命（可能被 MDM 策略禁用），但要在日志里留痕。
        eprintln!("[proxyctl] 设置开机自启失败：{e}");
    }
}

/// 前端 hash 路由允许的页面（与 `App.tsx` / `stores/ui.ts` 里的 PAGES 对齐）。
/// 面板传上来的 page 要过一遍白名单再 eval，免得外来的字符串拼进 JS。
const MAIN_PAGES: [&str; 7] = [
    "overview",
    "nodes",
    "connections",
    "traffic",
    "rules",
    "logs",
    "settings",
];

/// 打开主窗口；`page` 非空时顺带把主窗口切到那一页。
///
/// 面板（label=panel）和主窗口是两个独立 webview，各自一份 `location.hash`：
/// 面板里调 `navigate()` 只改自己的 hash，主窗口收不到。所以跳页必须在这里直接
/// eval 主窗口的 hash（App.tsx 监听 hashchange，改 hash 比发事件稳）。
#[tauri::command]
pub async fn open_main_window(app: AppHandle, page: Option<String>) -> AppResult<()> {
    let Some(w) = app.get_webview_window("main") else {
        return Err(AppError::not_found("主窗口不存在（窗口可能已被关闭）"));
    };
    w.show().map_err(AppError::from)?;
    w.set_focus().map_err(AppError::from)?;
    if let Some(page) = page.filter(|p| MAIN_PAGES.contains(&p.as_str())) {
        let js = format!("window.location.hash = '#/{page}';");
        if let Err(e) = w.eval(&js) {
            eprintln!("[proxyctl] 主窗口跳转 {page} 失败：{e}");
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn quit_app(app: AppHandle) -> AppResult<()> {
    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priv_action_mapping_is_exact() {
        assert_eq!(
            resolve_priv_action("up", &[]).unwrap(),
            ("up".to_string(), vec!["--tun".to_string()])
        );
        assert_eq!(
            resolve_priv_action("dns", &["off".to_string()]).unwrap(),
            ("dns".to_string(), vec!["off".to_string()])
        );
        assert_eq!(
            resolve_priv_action("doctor_fix", &[]).unwrap(),
            ("doctor".to_string(), vec!["--fix".to_string()])
        );
        // restart 必须原样保留 --tun：丢掉它就会把 TUN 开关变成「重启回系统代理模式」。
        assert_eq!(
            resolve_priv_action("restart", &[]).unwrap(),
            ("restart".to_string(), vec![])
        );
        assert_eq!(
            resolve_priv_action("restart", &["--tun".to_string()]).unwrap(),
            ("restart".to_string(), vec!["--tun".to_string()])
        );
        // 关掉 TUN 开关走 restart --no-tun：不能落到「沿用当前模式」那条分支。
        assert_eq!(
            resolve_priv_action("restart", &["--no-tun".to_string()]).unwrap(),
            ("restart".to_string(), vec!["--no-tun".to_string()])
        );
        assert!(resolve_priv_action("restart", &["--bogus".to_string()]).is_err());
        assert!(resolve_priv_action("rm", &[]).is_err());
        assert!(resolve_priv_action("dns", &[]).is_err());
        assert!(resolve_priv_action("dns", &["maybe".to_string()]).is_err());
    }

    #[test]
    fn helper_nonzero_exit_codes_become_distinct_errors() {
        let mut r = PrivResult {
            ok: true,
            code: 4,
            out: String::new(),
            err: "new config failed to boot".into(),
        };
        let e = helper_exit_error("restart", "restart", &r).unwrap();
        assert_eq!(e.code, "restart_rolled_back");
        assert!(e.hint.unwrap().contains("回滚"));
        assert!(e.message.contains("new config failed to boot"));

        r.code = 5;
        r.err = "rollback also failed".into();
        let e = helper_exit_error("restart", "restart", &r).unwrap();
        assert_eq!(e.code, "restart_failed");
        assert!(e.hint.unwrap().contains("已停止"));

        // 其他非零退出码不能静默成功，也不该伪装成回滚。
        r.code = 2;
        let e = helper_exit_error("up", "up", &r).unwrap();
        assert_eq!(e.code, "helper_exit_2");

        // doctor --fix 的 1 = 发现问题但已修复，必须放行。
        r.code = 1;
        assert!(helper_exit_error("doctor", "doctorFix", &r).is_none());
        // code 0 正常放行。
        r.code = 0;
        assert!(helper_exit_error("restart", "restart", &r).is_none());
    }

    #[test]
    fn domains_are_cleaned_and_deduped() {
        let out = validate_domains(&[
            " a.com ".to_string(),
            "b.com".to_string(),
            "a.com".to_string(),
            "".to_string(),
        ])
        .unwrap();
        assert_eq!(out, vec!["a.com".to_string(), "b.com".to_string()]);
    }

    #[test]
    fn domains_reject_flags_and_spaces() {
        assert_eq!(
            validate_domains(&["--json".to_string()]).unwrap_err().code,
            "invalid_arg"
        );
        assert!(validate_domains(&["a b.com".to_string()]).is_err());
        assert!(validate_domains(&[]).is_err());
    }

    fn helper_state() -> HelperState {
        HelperState {
            installed: true,
            running: true,
            version: Some("0.3.2".into()),
            socket: helper::SOCKET_PATH.into(),
            error: None,
        }
    }

    #[test]
    fn snapshot_merges_status_and_local_config() {
        let status = serde_json::json!({
            "version": "0.3.2",
            "core_version": "sing-box 1.12.12",
            "running": true,
            "pid": 65721,
            "port": 10808,
            "api_port": 10813,
            "active": "vps-hy2",
            "active_server": "203.0.113.10",
            "tun_configured": true,
            "tun_ready": true,
            "dns_misconfigured": [],
            "ad_block": false,
            "sysproxy": {"Wi-Fi": {"enabled": true, "server": "127.0.0.1", "port": "10808"}}
        });
        let nodes: NodesFile = serde_json::from_str(
            r#"{"client":{"mixed_port":10808,"api_port":10813,
                          "tun":{"enabled":true,"dns_addr":"172.19.0.2"},"block_quic":true},
                "nodes":[{"name":"vps-hy2","type":"hysteria2","server":"203.0.113.10","port":20000}],
                "active":"vps-hy2"}"#,
        )
        .unwrap();
        let runtime: RuntimeConfig = serde_json::from_str(
            r#"{"inbounds":[{"type":"tun","interface_name":"utun9","address":["172.19.0.1/30"]}],
                "experimental":{"clash_api":{"external_controller":"127.0.0.1:10813"}}}"#,
        )
        .unwrap();
        let snap = build_snapshot(
            &status,
            Some(&nodes),
            Some(&runtime),
            helper_state(),
            Some(1234),
        );

        assert_eq!(snap.active_type.as_deref(), Some("hysteria2"));
        assert_eq!(snap.active_server.as_deref(), Some("203.0.113.10"));
        assert_eq!(snap.tun_iface.as_deref(), Some("utun9"));
        assert!(snap.tun_enabled && snap.tun_ready);
        assert!(snap.block_quic);
        assert_eq!(snap.uptime_sec, Some(1234));
        assert_eq!(snap.core_version, "1.12.12");
        assert!(snap.sysproxy["Wi-Fi"].enabled);
        assert!(snap.dns.contains(&"172.19.0.2".to_string()));
        assert!(snap.updated_at > 1_577_836_800.0);
    }

    #[test]
    fn snapshot_without_local_config_still_works() {
        let status = serde_json::json!({"running": false, "tun_configured": true});
        let snap = build_snapshot(&status, None, None, helper_state(), None);
        assert!(!snap.running);
        assert_eq!(snap.uptime_sec, None, "没在跑就没有 uptime");
        assert_eq!(snap.port, 10808, "缺 port 时用默认值");
        assert!(snap.tun_iface.is_none());
        assert!(snap.active_type.is_none());
    }
}
