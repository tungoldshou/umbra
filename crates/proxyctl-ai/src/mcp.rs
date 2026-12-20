//! proxyctl 标准 MCP (Model Context Protocol) stdio 服务器（JSON-RPC 2.0，零第三方依赖）。
//!
//! 安全约束：
//!   - 绝不暴露节点密码、UUID、public_key、Clash API secret 或 AI API key；
//!   - 只执行用户级热操作与只读诊断，不触碰 root 特权命令。

use std::io::{BufRead, Write};

use serde_json::{json, Map, Value};

use proxyctl_core::apply::{
    applied_status, apply_core, patch_applied, ApplyOptions, ApplyResult, RealEnv,
};
use proxyctl_core::clash;
use proxyctl_core::config::{
    active_node, core_path, eff_api_port, eff_port, load_cfg, node_by_name, overrides, save_cfg,
    truthy, truthy_default,
};
use proxyctl_core::io_utils::atomic_write;
use proxyctl_core::log_parse::log_errors;
use proxyctl_core::routing::{apply_domain_change, explain_domain, norm_domain};
use proxyctl_core::Paths;
use proxyctl_sys::platform::SystemRunner;
use proxyctl_sys::proc::running_pid;

use crate::advise::{analyze_suggestions, collect_live_connections};
use crate::ask::load_ai_check_cache;

pub const PROTOCOL_VERSION: &str = "2024-11-05";

/// 完整暴露与 mcp_server.py 一致的全部 10 个工具及其 inputSchema。
pub fn tools_list() -> Vec<Value> {
    vec![
        json!({
            "name": "proxyctl_status",
            "description": "获取 proxyctl 内核运行状态、当前节点、分流模式、AI 分组出口、TUN 与配置同步状态。",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "proxyctl_explain",
            "description": "解释一个或多个域名/URL 会命中的 DNS 规则、解析 IP（GeoIP）、路由规则与最终出口。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "domains": {"type": "array", "items": {"type": "string"}, "minItems": 1},
                    "no_dns": {"type": "boolean", "default": false}
                },
                "required": ["domains"]
            }
        }),
        json!({
            "name": "proxyctl_route_list",
            "description": "查看当前显式分流名单（proxy_domains、direct_domains、ai_domains 及按进程分流名单）。",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "proxyctl_allow",
            "description": "将域名加入强制代理名单（或 ai=true 加入 AI 专用组），零重启热生效。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "domains": {"type": "array", "items": {"type": "string"}, "minItems": 1},
                    "ai": {"type": "boolean", "default": false}
                },
                "required": ["domains"]
            }
        }),
        json!({
            "name": "proxyctl_deny",
            "description": "将域名加入强制直连名单（可放行广告误杀或加速国内站），零重启热生效。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "domains": {"type": "array", "items": {"type": "string"}, "minItems": 1}
                },
                "required": ["domains"]
            }
        }),
        json!({
            "name": "proxyctl_switch",
            "description": "热切换代理出口节点（支持 group='proxy' 或 'ai'，也支持切换到 'auto' 自动择优）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "node": {"type": "string"},
                    "group": {"type": "string", "enum": ["proxy", "ai"], "default": "proxy"}
                },
                "required": ["node"]
            }
        }),
        json!({
            "name": "proxyctl_mode",
            "description": "查看或热切换分流模式（Rule / Global / Direct）。不传 mode 时只查询。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {"type": "string", "enum": ["Rule", "Global", "Direct"]}
                }
            }
        }),
        json!({
            "name": "proxyctl_connections",
            "description": "查看当前活动连接摘要（按规则与出口聚合，列出高频主机，不含敏感凭据）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "default": 30}
                }
            }
        }),
        json!({
            "name": "proxyctl_advise",
            "description": "运行智能分流顾问，分析当前活动连接与内核报错，返回可一键采纳的分流优化建议。",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "proxyctl_check_ai",
            "description": "查看或实测各节点对 OpenAI / Claude / Gemini / Cursor / Copilot 的可用性与出口地区。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cached": {"type": "boolean", "default": true},
                    "nodes": {"type": "array", "items": {"type": "string"}}
                }
            }
        }),
    ]
}

fn arg_string_list(args: Option<&Map<String, Value>>, key: &str) -> Vec<String> {
    args.and_then(|m| m.get(key))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn arg_truthy(args: Option<&Map<String, Value>>, key: &str, default: bool) -> bool {
    match args.and_then(|m| m.get(key)) {
        None => default,
        Some(v) => truthy(Some(v)),
    }
}

fn or_zero(v: Option<&Value>) -> Value {
    match v {
        Some(x) if truthy(Some(x)) => x.clone(),
        _ => json!(0),
    }
}

fn tool_status(paths: &Paths) -> Value {
    let cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let c = cfg.get("client").cloned().unwrap_or_else(|| json!({}));
    let active = active_node(paths, &cfg).cloned();
    let pid = running_pid(paths, &SystemRunner).map(|p| p as i64);
    let running = pid.is_some();
    let port = eff_port(paths, &cfg);
    let api_port = eff_api_port(paths, &cfg);
    let mut core_ver: Option<String> = None;
    let mut cur: Option<String> = None;
    let mut clash_mode = "Rule".to_string();
    let mut ai_cur = c
        .get("ai_node")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if ai_cur.is_empty() {
        ai_cur = "proxy".to_string();
    }
    if running {
        if let Ok(v) = clash::api_get(paths, "/version", Some(api_port), 4, None) {
            core_ver = v
                .get("version")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
        }
        if let Ok(v) = clash::api_get(paths, "/proxies/proxy", Some(api_port), 4, None) {
            cur = v
                .get("now")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
        }
        if let Ok(v) = clash::api_get(paths, "/configs", Some(api_port), 4, None) {
            if let Some(m) = v
                .get("mode")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
            {
                clash_mode = m.to_string();
            }
        }
        if let Ok(v) = clash::api_get(paths, "/proxies/ai", Some(api_port), 4, None) {
            if let Some(now) = v
                .get("now")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
            {
                ai_cur = now.to_string();
            }
        }
    }
    let active_name = cur.or_else(|| {
        active
            .as_ref()
            .and_then(|n| n.get("name"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    });
    let active_server = active
        .as_ref()
        .and_then(|n| n.get("server"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let tun_configured = proxyctl_core::config::tun_configured(&cfg);
    let tun_ready = if tun_configured {
        proxyctl_sys::tun_dns::utun_ready(paths, &SystemRunner, None)
    } else {
        false
    };
    let dns_misconfigured = if running && tun_configured {
        proxyctl_sys::tun_dns::dns_misconfigured(&cfg, &SystemRunner)
    } else {
        Vec::new()
    };
    let ai_group_on = truthy_default(c.get("ai_group"), true);
    let applied = if running {
        serde_json::to_value(applied_status(paths, &cfg, &RealEnv)).ok()
    } else {
        None
    };
    let mut sysproxy = Map::new();
    for (svc, st) in proxyctl_sys::sysproxy::sysproxy_state(&SystemRunner) {
        sysproxy.insert(
            svc,
            json!({"enabled": st.enabled, "server": st.server, "port": st.port}),
        );
    }
    json!({
        "version": proxyctl_core::VERSION,
        "core": core_path(paths, &cfg).to_string_lossy().to_string(),
        "core_version": core_ver,
        "running": running,
        "pid": pid,
        "port": port,
        "api_port": api_port,
        "active": active_name,
        "active_server": active_server,
        "clash_mode": clash_mode,
        "ai_node": if ai_group_on { Some(ai_cur) } else { None },
        "tun_configured": tun_configured,
        "tun_ready": tun_ready,
        "dns_misconfigured": dns_misconfigured,
        "ad_block": truthy_default(c.get("ad_block"), true),
        "applied": applied,
        "sysproxy": Value::Object(sysproxy),
    })
}

fn tool_explain(paths: &Paths, args: Option<&Map<String, Value>>) -> Value {
    let doms = arg_string_list(args, "domains");
    if doms.is_empty() {
        return json!({"ok": false, "error": "domains 不能为空"});
    }
    let no_dns = arg_truthy(args, "no_dns", false);
    let cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    match serde_json::to_value(explain_domain(paths, &cfg, &doms, no_dns)) {
        Ok(v) => v,
        Err(e) => json!({"ok": false, "error": e.to_string()}),
    }
}

fn tool_route_list(paths: &Paths) -> Value {
    let cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let c = cfg.get("client").cloned().unwrap_or_else(|| json!({}));
    let list = |key: &str| -> Value {
        match c.get(key) {
            Some(Value::Array(a)) => Value::Array(a.clone()),
            _ => json!([]),
        }
    };
    let ai_node_raw = c
        .get("ai_node")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let ai_node = if ai_node_raw.is_empty() {
        "proxy"
    } else {
        ai_node_raw
    };
    json!({
        "ok": true,
        "proxy_domains": list("proxy_domains"),
        "direct_domains": list("direct_domains"),
        "ai_domains": list("ai_domains"),
        "direct_processes": list("direct_processes"),
        "proxy_processes": list("proxy_processes"),
        "apple_cn_direct": truthy_default(c.get("apple_cn_direct"), true),
        "ai_group": truthy_default(c.get("ai_group"), true),
        "ai_node": ai_node,
        "auto_group": truthy_default(c.get("auto_group"), true),
    })
}

fn tool_domain_change(
    paths: &Paths,
    args: Option<&Map<String, Value>>,
    target_key: &str,
    to_proxy: bool,
) -> Value {
    let raw = arg_string_list(args, "domains");
    if raw.is_empty() {
        return json!({"ok": false, "error": "domains 不能为空"});
    }
    let domains: Vec<String> = raw
        .iter()
        .map(|x| norm_domain(x))
        .filter(|d| !d.is_empty())
        .collect();
    if domains.is_empty() {
        return json!({"ok": false, "error": "没有有效域名"});
    }
    let mut cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let changed = apply_domain_change(&mut cfg, &domains, to_proxy, Some(target_key));
    let already: Vec<String> = domains
        .iter()
        .filter(|d| !changed.contains(d))
        .cloned()
        .collect();

    let (ok, hot, needs_restart, hot_tags, cold_keys, restarted, detail, code) = if changed.is_empty()
    {
        (
            true,
            false,
            false,
            Vec::new(),
            Vec::new(),
            false,
            String::new(),
            0,
        )
    } else {
        if let Err(e) = save_cfg(paths, &cfg) {
            return json!({"ok": false, "error": format!("保存配置失败：{e}")});
        }
        let mut res = ApplyResult::new(paths, &cfg, false);
        let code = apply_core(
            paths,
            &cfg,
            &mut res,
            ApplyOptions {
                dry: false,
                want_restart: false,
                do_test: true,
                quiet: true,
            },
            &RealEnv,
        );
        (
            matches!(code, 0 | 3),
            !res.applied.is_empty(),
            !res.cold_keys.is_empty(),
            res.applied,
            res.cold_keys,
            res.restarted,
            res.detail,
            code,
        )
    };

    json!({
        "ok": ok,
        "action": target_key,
        "changed": changed,
        "unchanged": already,
        "hot": hot,
        "needs_restart": needs_restart,
        "hot_tags": hot_tags,
        "cold_keys": cold_keys,
        "restarted": restarted,
        "detail": detail,
        "code": code,
    })
}

fn tool_switch(paths: &Paths, args: Option<&Map<String, Value>>) -> Value {
    let node = args
        .and_then(|m| m.get("node"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if node.is_empty() {
        return json!({"ok": false, "error": "node 不能为空"});
    }
    let group_raw = args
        .and_then(|m| m.get("group"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let group = if group_raw.is_empty() {
        "proxy".to_string()
    } else {
        group_raw
    };
    let mut cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let n = node_by_name(&cfg, &node).cloned();
    let special_ok = node == "auto" || (group == "ai" && node == "proxy");
    if n.is_none() && !special_ok {
        return json!({"ok": false, "error": format!("没有节点 {node}（proxyctl list）")});
    }
    let running = running_pid(paths, &SystemRunner).is_some();
    let api_port = Some(eff_api_port(paths, &cfg));

    if group == "ai" {
        if !cfg.get("client").map(|v| v.is_object()).unwrap_or(false) {
            cfg["client"] = json!({});
        }
        cfg["client"]["ai_node"] = json!(if node == "proxy" { "" } else { node.as_str() });
        if let Err(e) = save_cfg(paths, &cfg) {
            return json!({"ok": false, "error": format!("保存配置失败：{e}")});
        }
        if running {
            if let Err(e) = clash::api_put(
                paths,
                "/proxies/ai",
                &json!({"name": node}),
                api_port,
                6,
                None,
            ) {
                return json!({"ok": false, "group": "ai", "node": node, "error": e.to_string()});
            }
        }
        return json!({"ok": true, "group": "ai", "node": node, "delay": Value::Null});
    }

    if !running {
        return json!({"ok": false, "error": "内核未运行"});
    }
    if let Err(e) = clash::api_put(
        paths,
        "/proxies/proxy",
        &json!({"name": node}),
        api_port,
        6,
        None,
    ) {
        return json!({"ok": false, "error": format!("切换失败：{e}")});
    }
    let now = clash::api_get(paths, "/proxies/proxy", api_port, 6, None)
        .ok()
        .and_then(|v| v.get("now").and_then(|x| x.as_str()).map(|s| s.to_string()));
    if now.as_deref() != Some(node.as_str()) {
        let cur = now.unwrap_or_else(|| "None".to_string());
        return json!({"ok": false, "error": format!("切换未生效：当前仍是 {cur}")});
    }
    let mut ov = overrides(paths);
    if !ov.is_object() {
        ov = json!({});
    }
    ov["active"] = json!(node);
    let ov_path = paths.runtime_dir().join("overrides.json");
    let ov_text = serde_json::to_string(&ov).unwrap_or_else(|_| "{}".to_string());
    if let Err(e) = atomic_write(&ov_path, ov_text.as_bytes(), 0o600) {
        return json!({"ok": false, "error": format!("写入 overrides.json 失败：{e}")});
    }
    cfg["active"] = json!(node);
    if let Err(e) = save_cfg(paths, &cfg) {
        return json!({"ok": false, "error": format!("保存配置失败：{e}")});
    }
    patch_applied(paths, &cfg, &[], Some(&node));
    let server = n
        .as_ref()
        .and_then(|x| x.get("server"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let typ = n
        .as_ref()
        .and_then(|x| x.get("type"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            if node == "auto" {
                "urltest".to_string()
            } else {
                String::new()
            }
        });
    json!({
        "ok": true,
        "group": "proxy",
        "node": node,
        "server": server,
        "type": typ,
        "delay": Value::Null,
    })
}

fn tool_mode(paths: &Paths, args: Option<&Map<String, Value>>) -> Value {
    if running_pid(paths, &SystemRunner).is_none() {
        return json!({"ok": false, "mode": Value::Null, "error": "内核未运行"});
    }
    let cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "mode": Value::Null, "error": e.to_string()}),
    };
    let api_port = Some(eff_api_port(paths, &cfg));
    let target = args
        .and_then(|m| m.get("mode"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !target.is_empty() {
        let canon = match target.to_lowercase().as_str() {
            "rule" => "Rule",
            "global" => "Global",
            "direct" => "Direct",
            _ => {
                return json!({
                    "ok": false,
                    "mode": Value::Null,
                    "error": format!("未知分流模式：{target}（可选：rule / global / direct）")
                })
            }
        };
        if let Err(e) = clash::api_patch(
            paths,
            "/configs",
            &json!({"mode": canon}),
            api_port,
            6,
            None,
        ) {
            return json!({"ok": false, "mode": Value::Null, "error": e.to_string()});
        }
    }
    match clash::api_get(paths, "/configs", api_port, 6, None) {
        Ok(v) => {
            let cur = v
                .get("mode")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Rule");
            json!({"ok": true, "mode": cur})
        }
        Err(e) => json!({"ok": false, "mode": Value::Null, "error": e.to_string()}),
    }
}

fn tool_connections(paths: &Paths, args: Option<&Map<String, Value>>) -> Value {
    let limit_arg = args.and_then(|m| m.get("limit"));
    let truthy_arg = limit_arg.map(|v| truthy(Some(v))).unwrap_or(false);
    let raw_limit = if truthy_arg {
        match limit_arg.unwrap() {
            Value::Number(n) => n
                .as_i64()
                .or_else(|| n.as_f64().map(|f| f as i64))
                .unwrap_or(30),
            Value::String(s) => s.trim().parse::<i64>().unwrap_or(30),
            Value::Bool(_) => 1,
            _ => 30,
        }
    } else {
        30
    };
    let limit = raw_limit.clamp(1, 100) as usize;
    if running_pid(paths, &SystemRunner).is_none() {
        return json!({"ok": true, "running": false, "connections": []});
    }
    let cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let api_port = Some(eff_api_port(paths, &cfg));
    let data = match clash::get_connections(paths, api_port) {
        Ok(d) => d,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let all = data
        .get("connections")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let total = all.len();
    let mut conns = Vec::new();
    for c in all.iter().take(limit) {
        let md = c.get("metadata");
        let host = md
            .and_then(|m| m.get("host"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                md.and_then(|m| m.get("destinationIP"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("");
        let ip = md
            .and_then(|m| m.get("destinationIP"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let port = match md.and_then(|m| m.get("destinationPort")) {
            Some(v) if truthy(Some(v)) => v.clone(),
            _ => json!(""),
        };
        let network = md
            .and_then(|m| m.get("network"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let rule = c.get("rule").and_then(|v| v.as_str()).unwrap_or("");
        let chains = c
            .get("chains")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        conns.push(json!({
            "id": c.get("id").cloned().unwrap_or(Value::Null),
            "host": host,
            "ip": ip,
            "port": port,
            "network": network,
            "rule": rule,
            "chains": chains,
            "upload": or_zero(c.get("upload")),
            "download": or_zero(c.get("download")),
        }));
    }
    json!({
        "ok": true,
        "total": total,
        "download_total": or_zero(data.get("downloadTotal")),
        "upload_total": or_zero(data.get("uploadTotal")),
        "connections": conns,
    })
}

fn tool_advise(paths: &Paths) -> Value {
    let cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let conns = collect_live_connections(paths);
    let log_groups = log_errors(paths, 4000, 60);
    let report = analyze_suggestions(&cfg, &conns, &log_groups);
    serde_json::to_value(report).unwrap_or_else(|e| json!({"ok": false, "error": e.to_string()}))
}

fn tool_check_ai(paths: &Paths, args: Option<&Map<String, Value>>) -> Value {
    let cached = arg_truthy(args, "cached", true);
    if cached {
        return load_ai_check_cache(paths).unwrap_or_else(|| {
            json!({"ok": true, "checked_at": Value::Null, "recommended": Value::Null, "results": []})
        });
    }
    json!({
        "ok": false,
        "error": "实时 AI 检测请运行 CLI：proxyctl check-ai（MCP 工具仅读取缓存结果）"
    })
}

/// 调用单个 MCP 工具，返回与 Python `_capture_json` 对齐的 JSON 结果。
pub fn call_tool(paths: &Paths, name: &str, arguments: &Value) -> Value {
    let args = arguments.as_object();
    match name {
        "proxyctl_status" => tool_status(paths),
        "proxyctl_explain" => tool_explain(paths, args),
        "proxyctl_route_list" => tool_route_list(paths),
        "proxyctl_allow" => {
            let ai = arg_truthy(args, "ai", false);
            tool_domain_change(
                paths,
                args,
                if ai { "ai_domains" } else { "proxy_domains" },
                true,
            )
        }
        "proxyctl_deny" => tool_domain_change(paths, args, "direct_domains", false),
        "proxyctl_switch" => tool_switch(paths, args),
        "proxyctl_mode" => tool_mode(paths, args),
        "proxyctl_connections" => tool_connections(paths, args),
        "proxyctl_advise" => tool_advise(paths),
        "proxyctl_check_ai" => tool_check_ai(paths, args),
        other => json!({"ok": false, "error": format!("未知工具：{other}")}),
    }
}

/// 处理单条 JSON-RPC 2.0 消息；通知类消息返回 None。
pub fn handle_message(paths: &Paths, msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(|v| v.as_str());
    let req_id = msg.get("id").filter(|v| !v.is_null()).cloned();
    let params = msg.get("params");

    if method == Some("notifications/initialized") || (req_id.is_none() && method.is_some()) {
        return None;
    }
    let id = req_id.unwrap_or(Value::Null);

    match method {
        Some("initialize") => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "proxyctl", "version": proxyctl_core::VERSION},
            }
        })),
        Some("ping") => Some(json!({"jsonrpc": "2.0", "id": id, "result": {}})),
        Some("tools/list") => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"tools": tools_list()}
        })),
        Some("tools/call") => {
            let tname = params
                .and_then(|p| p.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let targs = params
                .and_then(|p| p.get("arguments"))
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                call_tool(paths, tname, &targs)
            }))
            .unwrap_or_else(|e| {
                let msg = if let Some(s) = e.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = e.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "工具执行异常".to_string()
                };
                json!({"ok": false, "error": msg})
            });
            let is_err = match res.get("ok") {
                None => false,
                Some(v) => !truthy(Some(v)),
            };
            let text = serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".to_string());
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{"type": "text", "text": text}],
                    "isError": is_err,
                }
            }))
        }
        other => {
            let name = match other {
                Some(m) => m.to_string(),
                None => "None".to_string(),
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("Method not found: {name}")}
            }))
        }
    }
}

/// stdio JSON-RPC 2.0 主循环（按行读写）。
pub fn serve(paths: &Paths) {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(line) {
            Ok(msg) => handle_message(paths, &msg),
            Err(e) => Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {"code": -32700, "message": format!("Parse error: {e}")}
            })),
        };
        if let Some(resp) = resp {
            if let Ok(text) = serde_json::to_string(&resp) {
                let _ = writeln!(out, "{text}");
                let _ = out.flush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let cfg = json!({
            "client": {
                "proxy_domains": ["example.org"],
                "direct_domains": ["foo.cn"],
                "ai_domains": ["openai.com"],
                "direct_processes": ["WeChat"],
                "proxy_processes": ["Cursor"],
                "apple_cn_direct": true,
                "ai_group": true,
                "ai_node": "",
                "auto_group": true
            },
            "nodes": [],
            "active": ""
        });
        std::fs::write(
            paths.nodes_json(),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
        (dir, paths)
    }

    fn tool_names() -> Vec<String> {
        tools_list()
            .iter()
            .map(|t| t["name"].as_str().unwrap_or("").to_string())
            .collect()
    }

    #[test]
    fn initialize_returns_server_info() {
        let (_dir, paths) = temp_paths();
        let resp = handle_message(
            &paths,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .expect("initialize 应有响应");
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(resp["result"]["serverInfo"]["name"], "proxyctl");
        assert!(resp["result"]["capabilities"]["tools"].is_object());

        let pong = handle_message(
            &paths,
            &json!({"jsonrpc": "2.0", "id": "p1", "method": "ping"}),
        )
        .unwrap();
        assert_eq!(pong["result"], json!({}));
    }

    #[test]
    fn tools_list_exposes_all_ten_tools_with_schemas() {
        let (_dir, paths) = temp_paths();
        let resp = handle_message(
            &paths,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .unwrap();
        let tools = resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 10);
        let names = tool_names();
        for expected in [
            "proxyctl_status",
            "proxyctl_explain",
            "proxyctl_route_list",
            "proxyctl_allow",
            "proxyctl_deny",
            "proxyctl_switch",
            "proxyctl_mode",
            "proxyctl_connections",
            "proxyctl_advise",
            "proxyctl_check_ai",
        ] {
            assert!(names.iter().any(|n| n == expected), "缺少工具 {expected}");
        }
        let find = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(
            find("proxyctl_status")["inputSchema"]["additionalProperties"],
            false
        );
        assert_eq!(
            find("proxyctl_explain")["inputSchema"]["required"],
            json!(["domains"])
        );
        assert_eq!(
            find("proxyctl_allow")["inputSchema"]["properties"]["ai"]["default"],
            false
        );
        assert_eq!(
            find("proxyctl_switch")["inputSchema"]["properties"]["group"]["enum"],
            json!(["proxy", "ai"])
        );
        assert_eq!(
            find("proxyctl_mode")["inputSchema"]["properties"]["mode"]["enum"],
            json!(["Rule", "Global", "Direct"])
        );
        assert_eq!(
            find("proxyctl_connections")["inputSchema"]["properties"]["limit"]["default"],
            30
        );
        assert_eq!(
            find("proxyctl_check_ai")["inputSchema"]["properties"]["cached"]["default"],
            true
        );
    }

    #[test]
    fn tools_call_route_list_returns_json_text() {
        let (_dir, paths) = temp_paths();
        let resp = handle_message(
            &paths,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "proxyctl_route_list", "arguments": {}}
            }),
        )
        .unwrap();
        assert_eq!(resp["id"], 3);
        assert_eq!(resp["result"]["isError"], false);
        let content = resp["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        let payload: Value =
            serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["proxy_domains"], json!(["example.org"]));
        assert_eq!(payload["direct_domains"], json!(["foo.cn"]));
        assert_eq!(payload["ai_domains"], json!(["openai.com"]));
        assert_eq!(payload["direct_processes"], json!(["WeChat"]));
        assert_eq!(payload["proxy_processes"], json!(["Cursor"]));
        assert_eq!(payload["ai_node"], "proxy");
        assert_eq!(payload["apple_cn_direct"], true);
        assert_eq!(payload["ai_group"], true);
        assert_eq!(payload["auto_group"], true);
    }

    #[test]
    fn notifications_return_none() {
        let (_dir, paths) = temp_paths();
        assert!(handle_message(
            &paths,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .is_none());
        assert!(handle_message(
            &paths,
            &json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {}})
        )
        .is_none());
        assert!(handle_message(
            &paths,
            &json!({"jsonrpc": "2.0", "id": null, "method": "notifications/progress"})
        )
        .is_none());
        assert!(handle_message(
            &paths,
            &json!({"jsonrpc": "2.0", "id": 9, "method": "notifications/initialized"})
        )
        .is_none());
    }

    #[test]
    fn unknown_method_and_tool_errors() {
        let (_dir, paths) = temp_paths();
        let resp = handle_message(
            &paths,
            &json!({"jsonrpc": "2.0", "id": 4, "method": "nope/unknown"}),
        )
        .unwrap();
        assert_eq!(resp["error"]["code"], -32601);
        assert!(resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Method not found"));

        let resp = handle_message(
            &paths,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {"name": "proxyctl_no_such_tool", "arguments": {}}
            }),
        )
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["ok"], false);
        assert!(payload["error"].as_str().unwrap().contains("未知工具"));

        let resp = handle_message(
            &paths,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {"name": "proxyctl_allow", "arguments": {"domains": []}}
            }),
        )
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
        let payload: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["ok"], false);
        assert_eq!(payload["error"], "domains 不能为空");
    }

    #[test]
    fn tools_call_advise_and_check_ai_cached() {
        let (_dir, paths) = temp_paths();
        let resp = handle_message(
            &paths,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {"name": "proxyctl_advise", "arguments": {}}
            }),
        )
        .unwrap();
        assert_eq!(resp["result"]["isError"], false);
        let payload: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["used_llm"], false);
        assert!(payload["suggestions"].is_array());

        let resp = handle_message(
            &paths,
            &json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {"name": "proxyctl_check_ai", "arguments": {}}
            }),
        )
        .unwrap();
        assert_eq!(resp["result"]["isError"], false);
        let payload: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["ok"], true);
        assert!(payload["results"].as_array().unwrap().is_empty());
    }
}
