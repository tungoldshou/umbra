//! 节点/查看/日志/切换等基础子命令实现。

use serde_json::{json, Map, Value};

use umbra_core::clash;
use umbra_core::config::{
    active_node, eff_api_port, load_cfg, node_by_name, overrides, save_cfg, truthy,
    value_to_string,
};
use umbra_core::io_utils::secure_write;
use umbra_core::log_parse;
use umbra_core::paths::Paths;
use umbra_core::render;
use umbra_sys::platform::SystemRunner;

use crate::cli::{
    LogArgs, LogTrimArgs, ModeArgs, SwitchArgs,
};
use crate::output::{self, ok, out, warn};

const NODE_JSON_KEYS: [&str; 8] = [
    "name", "type", "server", "port", "disabled", "up_mbps", "down_mbps", "remark",
];

fn load(paths: &Paths) -> Value {
    match load_cfg(paths, false) {
        Ok(c) => c,
        Err(e) => output::die(&format!("{e}")),
    }
}

fn save(paths: &Paths, cfg: &Value) {
    if let Err(e) = save_cfg(paths, cfg) {
        output::die(&format!("保存配置失败：{e}"));
    }
}

// --------------------------------------------------------------------------- list / show

fn fmt_node(n: &Value, active: &str) -> String {
    let name = n.get("name").map(value_to_string).unwrap_or_default();
    let mark = if name == active {
        "▶"
    } else if truthy(n.get("disabled")) {
        "x"
    } else {
        " "
    };
    let typ = n.get("type").map(value_to_string).unwrap_or_default();
    let bw = if typ == "hysteria2" {
        format!(
            "  {}/{} Mbps",
            n.get("up_mbps")
                .map(value_to_string)
                .unwrap_or_else(|| "-".to_string()),
            n.get("down_mbps")
                .map(value_to_string)
                .unwrap_or_else(|| "-".to_string())
        )
    } else {
        String::new()
    };
    let mut extra: Vec<String> = Vec::new();
    if truthy(n.get("obfs")) {
        extra.push(format!(
            "obfs={}",
            n.get("obfs").map(value_to_string).unwrap_or_default()
        ));
    }
    if truthy(n.get("public_key")) {
        extra.push("reality".to_string());
    }
    if truthy(n.get("tuned")) {
        let at = n
            .get("tuned")
            .and_then(|t| t.get("at"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let at10: String = at.chars().take(10).collect();
        extra.push(format!("tuned@{at10}"));
    }
    let server = n.get("server").map(value_to_string).unwrap_or_default();
    let port = n.get("port").map(value_to_string).unwrap_or_default();
    format!(
        " {mark} {name:<12} {typ:<12} {server}:{port}{bw}  {}",
        extra.join(" ")
    )
}

pub fn cmd_list(paths: &Paths, as_json: bool) -> i32 {
    let cfg = load(paths);
    let nodes: Vec<Value> = cfg
        .get("nodes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if as_json {
        let act = active_node(paths, &cfg);
        let active = act
            .and_then(|n| n.get("name"))
            .cloned()
            .unwrap_or(Value::Null);
        let items: Vec<Value> = nodes
            .iter()
            .map(|n| {
                let mut m = Map::new();
                for k in NODE_JSON_KEYS {
                    m.insert(k.to_string(), n.get(k).cloned().unwrap_or(Value::Null));
                }
                Value::Object(m)
            })
            .collect();
        let payload = json!({"active": active, "nodes": items});
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        return 0;
    }
    let act = active_node(paths, &cfg);
    if nodes.is_empty() {
        out("（没有节点，跑 umbra import 从 v2rayN 导入）");
        return 0;
    }
    let active_name = act
        .and_then(|n| n.get("name"))
        .map(value_to_string)
        .unwrap_or_default();
    out(&format!("节点（{} 个，▶ = 当前）：", nodes.len()));
    for n in &nodes {
        out(&fmt_node(n, &active_name));
    }
    0
}

pub fn cmd_show(paths: &Paths, node: Option<&str>) -> i32 {
    let cfg = load(paths);
    let n = node
        .and_then(|name| node_by_name(&cfg, name))
        .or_else(|| active_node(paths, &cfg));
    let Some(n) = n else {
        output::die("没有这个节点");
    };
    let mut red = n.clone();
    if let Some(obj) = red.as_object_mut() {
        for k in [
            "password",
            "uuid",
            "obfs_password",
            "public_key",
        ] {
            if let Some(v) = obj.get(k) {
                let len = value_to_string(v).chars().count();
                obj.insert(k.to_string(), json!(format!("<{len} chars>")));
            }
        }
    }
    out(&serde_json::to_string_pretty(&red).unwrap_or_default());
    0
}

// --------------------------------------------------------------------------- disable / enable / rm

pub fn cmd_toggle(paths: &Paths, node: &str, disabled: bool) -> i32 {
    let mut cfg = load(paths);
    let Some(n) = node_by_name(&cfg, node) else {
        output::die(&format!("没有节点 {node}"));
    };
    let name = n.get("name").map(value_to_string).unwrap_or_default();
    if let Some(obj) = n.as_object() {
        let _ = obj;
    }
    // 设置 disabled 字段
    if let Some(nodes) = cfg.get_mut("nodes").and_then(|v| v.as_array_mut()) {
        for item in nodes.iter_mut() {
            if item.get("name").map(value_to_string).as_deref() == Some(node) {
                if let Some(o) = item.as_object_mut() {
                    o.insert("disabled".to_string(), json!(disabled));
                }
            }
        }
    }
    if disabled && cfg.get("active").map(value_to_string).as_deref() == Some(name.as_str()) {
        let rest: Vec<String> = umbra_core::config::enabled_nodes(&cfg)
            .iter()
            .filter_map(|x| x.get("name").map(value_to_string))
            .filter(|n| n != &name)
            .collect();
        if let Some(o) = cfg.as_object_mut() {
            o.insert(
                "active".to_string(),
                json!(rest.first().cloned().unwrap_or_default()),
            );
        }
    }
    save(paths, &cfg);
    ok(&format!(
        "{} {name}",
        if disabled { "已停用" } else { "已启用" }
    ));
    0
}

pub fn cmd_rm(paths: &Paths, node: &str, yes: bool) -> i32 {
    let mut cfg = load(paths);
    let Some(n) = node_by_name(&cfg, node) else {
        output::die(&format!("没有节点 {node}"));
    };
    let name = n.get("name").map(value_to_string).unwrap_or_default();
    if !yes {
        output::die(&format!("确认删除 {name}？加 --yes"));
    }
    let removed_active = cfg.get("active").map(value_to_string).as_deref() == Some(name.as_str());
    let mut first_name = String::new();
    if let Some(nodes) = cfg.get_mut("nodes").and_then(|v| v.as_array_mut()) {
        nodes.retain(|x| x.get("name").map(value_to_string).as_deref() != Some(name.as_str()));
        if let Some(first) = nodes.first() {
            first_name = first.get("name").map(value_to_string).unwrap_or_default();
        }
    }
    if removed_active {
        if let Some(o) = cfg.as_object_mut() {
            o.insert("active".to_string(), json!(first_name));
        }
    }
    save(paths, &cfg);
    ok(&format!("已删除 {name}"));
    0
}

// --------------------------------------------------------------------------- gen

pub fn cmd_gen(paths: &Paths) -> i32 {
    let cfg = load(paths);
    let p = match render::write_config(paths, &cfg) {
        Ok(p) => p,
        Err(e) => output::die(&format!("写配置失败：{e}")),
    };
    ok(&format!("配置已生成：{}", p.display()));
    let (passed, o) = umbra_core::apply::check_config(paths, &cfg);
    if passed {
        ok("sing-box check 通过");
    } else {
        output::err_msg(&format!("check 失败：\n{o}"));
    }
    0
}

// --------------------------------------------------------------------------- switch / mode

pub fn cmd_switch(paths: &Paths, args: &SwitchArgs) -> i32 {
    let mut cfg = load(paths);
    let group = if args.group.is_empty() {
        "proxy"
    } else {
        args.group.as_str()
    };
    let target = &args.node;
    let n = node_by_name(&cfg, target).cloned();
    let special_ok = target == "auto" || (group == "ai" && target == "proxy");
    if n.is_none() && !special_ok {
        output::die(&format!("没有节点 {target}（umbra list）"));
    }
    let running = umbra_sys::proc::running_pid(paths, &SystemRunner).is_some();
    if group == "ai" {
        let new_val = if target == "proxy" { "" } else { target.as_str() };
        if let Some(o) = cfg
            .get_mut("client")
            .and_then(|c| c.as_object_mut())
        {
            o.insert("ai_node".to_string(), json!(new_val));
        }
        save(paths, &cfg);
        if running {
            let payload = json!({"name": target});
            let res = clash::api_put(
                paths,
                "/proxies/ai",
                &payload,
                Some(eff_api_port(paths, &cfg)),
                6,
                None,
            );
            if let Err(e) = res {
                let es = e.to_string();
                if args.json {
                    println!(
                        "{}",
                        serde_json::to_string(&json!({
                            "ok": false, "group": "ai", "node": target, "error": es
                        }))
                        .unwrap_or_default()
                    );
                    return 1;
                }
                warn(&format!(
                    "已写入 nodes.json，但运行中内核没有 ai 分组（重启内核后生效）：{es}"
                ));
                return 0;
            }
        }
        if args.json {
            let d: Option<i64> = if args.no_test || !running {
                None
            } else {
                n.as_ref().and_then(|node| {
                    let name = value_to_string(node.get("name").unwrap_or(&Value::Null));
                    clash::delay_test(paths, &name, Some(eff_api_port(paths, &cfg)), 6)
                })
            };
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "ok": true, "group": "ai", "node": target, "delay": d
                }))
                .unwrap_or_default()
            );
            return 0;
        }
        ok(&format!("AI 分组已切到 {target}"));
        return 0;
    }
    if !running {
        output::die("内核未运行");
    }
    let payload = json!({"name": target});
    if let Err(e) = clash::api_put(
        paths,
        "/proxies/proxy",
        &payload,
        Some(eff_api_port(paths, &cfg)),
        6,
        None,
    ) {
        output::die(&format!("切换失败：{e}"));
    }
    let now = clash::api_get(
        paths,
        "/proxies/proxy",
        Some(eff_api_port(paths, &cfg)),
        4,
        None,
    )
    .ok()
    .and_then(|v| v.get("now").map(value_to_string));
    if now.as_deref() != Some(target.as_str()) {
        output::die(&format!(
            "切换未生效：当前仍是 {}",
            now.unwrap_or_else(|| "None".to_string())
        ));
    }
    let mut ov = overrides(paths);
    if let Some(o) = ov.as_object_mut() {
        o.insert("active".to_string(), json!(target));
    }
    let ov_path = paths.runtime_dir().join("overrides.json");
    if let Err(e) = secure_write(&ov_path, serde_json::to_string(&ov).unwrap_or_default().as_bytes())
    {
        output::die(&format!("写入 overrides.json 失败：{e}"));
    }
    if let Some(o) = cfg.as_object_mut() {
        o.insert("active".to_string(), json!(target));
    }
    save(paths, &cfg);
    umbra_core::apply::patch_applied(paths, &cfg, &[], Some(target.as_str()));
    umbra_ops::watchdog::record_manual_preference(paths, target);
    if args.json {
        let d: Option<i64> = if args.no_test {
            None
        } else {
            n.as_ref().and_then(|node| {
                let name = value_to_string(node.get("name").unwrap_or(&Value::Null));
                clash::delay_test(paths, &name, Some(eff_api_port(paths, &cfg)), 6)
            })
        };
        let server = n
            .as_ref()
            .and_then(|node| node.get("server"))
            .cloned()
            .unwrap_or_else(|| json!(""));
        let typ = n
            .as_ref()
            .and_then(|node| node.get("type"))
            .cloned()
            .unwrap_or_else(|| json!(if target == "auto" { "urltest" } else { "" }));
        println!(
            "{}",
            serde_json::to_string(&json!({
                "ok": true, "group": "proxy", "node": target,
                "server": server, "type": typ, "delay": d
            }))
            .unwrap_or_default()
        );
        return 0;
    }
    match n.as_ref() {
        Some(node) => ok(&format!(
            "已切到 {target} ({})",
            node.get("server").map(value_to_string).unwrap_or_default()
        )),
        None => ok(&format!("已切到 {target}（自动择优）")),
    }
    if !args.no_test {
        if let Some(node) = n.as_ref() {
            let name = value_to_string(node.get("name").unwrap_or(&Value::Null));
            match clash::delay_test(paths, &name, Some(eff_api_port(paths, &cfg)), 6) {
                Some(d) => ok(&format!("延迟：{d} ms")),
                None => warn("延迟测试失败"),
            }
        }
    }
    0
}

pub fn cmd_mode(paths: &Paths, args: &ModeArgs) -> i32 {
    let cfg = load(paths);
    let running = umbra_sys::proc::running_pid(paths, &SystemRunner).is_some();
    let api_port = Some(eff_api_port(paths, &cfg));
    if !running {
        if args.json {
            println!(
                "{}",
                serde_json::to_string(&json!({"ok": false, "mode": null, "error": "内核未运行"}))
                    .unwrap_or_default()
            );
            return 1;
        }
        output::die("内核未运行，先 umbra up");
    }
    if let Some(target) = args.mode.as_deref() {
        let mode_val = match target.trim().to_lowercase().as_str() {
            "rule" => "Rule",
            "global" => "Global",
            "direct" => "Direct",
            _ => output::die(&format!(
                "未知分流模式：{target}（可选：rule / global / direct）"
            )),
        };
        if let Err(e) = clash::api_patch(
            paths,
            "/configs",
            &json!({"mode": mode_val}),
            api_port,
            6,
            None,
        ) {
            let es = e.to_string();
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({"ok": false, "mode": null, "error": es}))
                        .unwrap_or_default()
                );
                return 1;
            }
            output::die(&format!("切换模式失败：{es}"));
        }
    }
    let cur = match clash::api_get(paths, "/configs", api_port, 4, None) {
        Ok(v) => {
            let m = v.get("mode").map(value_to_string).unwrap_or_default();
            if m.is_empty() {
                "Rule".to_string()
            } else {
                m
            }
        }
        Err(e) => {
            let es = e.to_string();
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({"ok": false, "mode": null, "error": es}))
                        .unwrap_or_default()
                );
                return 1;
            }
            output::die(&format!("读取当前模式失败：{es}"));
        }
    };
    if args.json {
        println!(
            "{}",
            serde_json::to_string(&json!({"ok": true, "mode": cur})).unwrap_or_default()
        );
        return 0;
    }
    ok(&format!("当前分流模式：{cur}"));
    0
}

// --------------------------------------------------------------------------- log / log-trim

pub fn cmd_log(paths: &Paths, args: &LogArgs) -> i32 {
    let log_path = paths.singbox_log();
    if !log_path.exists() {
        output::die("没有日志");
    }
    if args.errors {
        let groups = log_parse::log_errors(paths, 4000, 0);
        if groups.is_empty() {
            ok("本次运行没有报错");
            return 0;
        }
        let real: Vec<&log_parse::LogError> = groups.iter().filter(|g| !g.noise).collect();
        let noise: Vec<&log_parse::LogError> = groups.iter().filter(|g| g.noise).collect();
        let c_dim = output::c(output::C_DIM);
        let c_err = output::c(output::C_ERR);
        let c_ok = output::c(output::C_OK);
        let c_r = output::c(output::C_R);
        out(&format!("{c_dim}本次运行（上次 up 之后）报错分类{c_r}"));
        for g in &real {
            out(&format!(
                "  {c_err}{:>5}×{c_r} {}",
                g.count, g.signature
            ));
            let known = log_parse::log_known(&g.signature);
            if !known.is_empty() {
                out(&format!("        {c_dim}↳ {known}{c_r}"));
            }
        }
        if !noise.is_empty() {
            let is_sniff = |s: &str| s.to_lowercase().contains("unpack request");
            let sniff: Vec<&&log_parse::LogError> = noise.iter().filter(|g| is_sniff(&g.signature)).collect();
            let other: Vec<&&log_parse::LogError> = noise.iter().filter(|g| !is_sniff(&g.signature)).collect();
            if !other.is_empty() {
                out(&format!(
                    "\n{c_dim}网络切换噪音（内核自愈，可忽略）{c_r}"
                ));
                for g in &other {
                    out(&format!("  {c_dim}{:>5}× {}{c_r}", g.count, g.signature));
                }
            }
            if !sniff.is_empty() {
                out(&format!(
                    "\n{c_dim}会话级 sniff 噪音（sing-box 按 UDP 会话标记协议，配置层面消不掉）{c_r}"
                ));
                for g in &sniff {
                    out(&format!("  {c_dim}{:>5}× {}{c_r}", g.count, g.signature));
                    let known = log_parse::log_known(&g.signature);
                    if !known.is_empty() {
                        out(&format!("        {c_dim}↳ {known}{c_r}"));
                    }
                }
            }
        }
        let noise_sum: usize = noise.iter().map(|g| g.count).sum();
        let real_sum: usize = real.iter().map(|g| g.count).sum();
        if !real.is_empty() {
            out(&format!(
                "\n{c_dim}真实报错 {real_sum} 条 / {} 类；噪音 {noise_sum} 条{c_r}",
                real.len()
            ));
        } else {
            out(&format!(
                "\n{c_ok}真实报错 0 条{c_r}（噪音 {noise_sum} 条，均为已知可忽略）"
            ));
        }
        return 0;
    }
    if args.follow {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new("tail")
            .arg("-n")
            .arg(args.lines.to_string())
            .arg("-f")
            .arg(&log_path)
            .exec();
        output::die(&format!("exec tail 失败：{err}"));
    }
    let text = match std::fs::read(&log_path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).to_string(),
        Err(e) => output::die(&format!("读取日志失败：{e}")),
    };
    let lines: Vec<&str> = text.lines().collect();
    let n = args.lines;
    let slice: Vec<&str> = if n > 0 {
        let start = lines.len().saturating_sub(n as usize);
        lines[start..].to_vec()
    } else if n == 0 {
        lines.clone()
    } else {
        let start = (n.unsigned_abs() as usize).min(lines.len());
        lines[start..].to_vec()
    };
    out(&slice.join("\n"));
    0
}

pub fn cmd_log_trim(paths: &Paths, args: &LogTrimArgs) -> i32 {
    let cfg = umbra_core::config::try_load_cfg(paths);
    let max_bytes = match args.max_mb {
        Some(v) if v != 0.0 => (v * 1_000_000.0) as u64,
        _ => log_parse::log_cap_bytes(cfg.as_ref()),
    };
    let log_path = paths.singbox_log();
    let before = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
    let dropped = log_parse::trim_log(paths, Some(max_bytes), cfg.as_ref(), true, args.dry_run);
    let after = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
    if args.json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "ok": true, "before": before, "size": after, "cap": max_bytes,
                "dropped": dropped, "dry_run": args.dry_run
            }))
            .unwrap_or_default()
        );
        return 0;
    }
    if args.quiet {
        return 0;
    }
    if dropped == 0 {
        output::info(&format!(
            "日志 {:.1} MB，没超上限 {:.0} MB，不动",
            before as f64 / 1_000_000.0,
            max_bytes as f64 / 1_000_000.0
        ));
    } else if args.dry_run {
        output::info(&format!(
            "能压掉 {:.1} MB（--dry-run 没动文件）",
            dropped as f64 / 1_000_000.0
        ));
    } else {
        ok(&format!(
            "日志已从 {:.1} MB 压到 {:.1} MB",
            before as f64 / 1_000_000.0,
            after as f64 / 1_000_000.0
        ));
    }
    0
}
