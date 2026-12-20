//! 生命周期与系统命令：up / down / restart / apply / reload / status / sysproxy / dns / repair / agent / autostart / helper。

use serde_json::{json, Value};

use proxyctl_core::apply::{
    self, applied_status, apply_core, ApplyEnv, ApplyLock, ApplyOptions, ApplyResult,
    PostStartOptions, RestartOptions,
};
use proxyctl_core::clash;
use proxyctl_core::config::{
    active_node, core_path, eff_api_port, eff_port, eff_port_with, enabled_nodes, load_cfg,
    node_by_name, overrides, save_cfg, truthy, truthy_default, tun_configured, value_to_string,
};
use proxyctl_core::io_utils::secure_write;
use proxyctl_core::paths::Paths;
use proxyctl_core::render;
use proxyctl_sys::helperd;
use proxyctl_sys::platform::{have_root, CmdRunner, SystemRunner};
use proxyctl_sys::proc::{self, StartCoreOptions, StopCoreOptions};
use proxyctl_sys::service::{self, AutostartDecision};
use proxyctl_sys::sysproxy;
use proxyctl_sys::tun_dns;

use crate::cli::{
    ApplyArgs, HelperArgs, ReloadArgs, UpArgs,
};
use crate::env::{set_tun_enabled, SysEnv};
use crate::output::{self, err_msg, info, ok, out, warn, QuietGuard};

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

fn is_root() -> bool {
    have_root()
}

/// 设置嵌套路径的值（中间缺失或不是对象时自动补对象）。
pub fn set_nested(cfg: &mut Value, path: &[&str], value: Value) {
    let Some(root) = cfg.as_object_mut() else {
        return;
    };
    if path.is_empty() {
        return;
    }
    let mut cur: &mut Value = root
        .entry(path[0].to_string())
        .or_insert_with(|| json!({}));
    for key in &path[1..path.len() - 1] {
        if !cur.is_object() {
            *cur = json!({});
        }
        cur = cur
            .as_object_mut()
            .unwrap()
            .entry((*key).to_string())
            .or_insert_with(|| json!({}));
    }
    let last = path[path.len() - 1];
    if !cur.is_object() {
        *cur = json!({});
    }
    cur.as_object_mut()
        .unwrap()
        .insert(last.to_string(), value);
}

/// 字符串字段读取：None/null → ""，其余按 Python 风格。
pub fn str_field(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => value_to_string(other),
    }
}

// --------------------------------------------------------------------------- up

pub fn cmd_up(paths: &Paths, args: &UpArgs) -> i32 {
    let mut cfg = load(paths);
    let core = core_path(paths, &cfg);
    if !core.exists() {
        output::die(&format!(
            "内核不存在：{}（跑 proxyctl setup）",
            core.display()
        ));
    }
    if proc::running_pid(paths, &SystemRunner).is_some() {
        output::die("已经在运行（proxyctl down / restart）");
    }
    let mut ov = overrides(paths);
    if let Some(p) = args.port {
        if p != 0 {
            ov["mixed_port"] = json!(p);
        }
    }
    if let Some(p) = args.api_port {
        if p != 0 {
            ov["api_port"] = json!(p);
        }
    }
    if let Some(node) = args.node.as_deref() {
        if node_by_name(&cfg, node).is_none() {
            output::die(&format!("没有节点 {node}"));
        }
        ov["active"] = json!(node);
    }
    let port = eff_port_with(&cfg, &ov);
    let pids = proc::listener_pids(port, &SystemRunner);
    if !pids.is_empty() {
        let first = pids[0].to_string();
        let o = proxyctl_core::io_utils::run_cmd(
            &[
                "ps".to_string(),
                "-o".to_string(),
                "comm=".to_string(),
                "-p".to_string(),
                first,
            ],
            5,
        )
        .1;
        let pids_s = format!("{pids:?}");
        output::die(&format!(
            "端口 {port} 已被占用：pid {pids_s} {o}\n  常见原因：v2rayN 在运行（退出它），或换端口 proxyctl up --port 10818"
        ));
    }
    if args.no_tun {
        if tun_configured(&cfg) && !is_root() {
            output::die(
                "退出 TUN 需要 root：要把系统 DNS 从 TUN 还原回原值\n  sudo proxyctl restart --no-tun",
            );
        }
        if tun_configured(&cfg) {
            let _ = output::with_stdout_silenced(true, || {
                tun_dns::dns_override_off(paths, &SystemRunner, true)
            });
            set_tun_enabled(&mut cfg, false);
            save(paths, &cfg);
        }
    }
    let want_tun = args.tun || tun_configured(&cfg);
    if want_tun && !is_root() {
        let hint = if tun_configured(&cfg) {
            "  （当前已经是 TUN 模式；sudo proxyctl restart --no-tun 可回到系统代理模式）"
        } else {
            "  （或去掉 --tun，用系统代理模式：proxyctl up）"
        };
        output::die(&format!(
            "TUN 模式需要 root：sudo proxyctl up --tun\n  root 内核 + 系统 DNS 指向 TUN 才能做到无泄漏全局接管\n{hint}"
        ));
    }
    let ov_path = paths.runtime_dir().join("overrides.json");
    if let Err(e) = secure_write(&ov_path, serde_json::to_string(&ov).unwrap_or_default().as_bytes()) {
        output::die(&format!("写入 overrides.json 失败：{e}"));
    }
    let was_tun = tun_configured(&cfg);
    if args.tun {
        set_tun_enabled(&mut cfg, true);
    }
    let cfgfile = match render::write_config(paths, &cfg) {
        Ok(p) => p,
        Err(e) => {
            if args.tun && !was_tun {
                set_tun_enabled(&mut cfg, false);
                save(paths, &cfg);
            }
            apply::clear_applied(paths);
            output::die(&format!("写配置失败：{e}"));
        }
    };
    let opts = StartCoreOptions {
        config_path: Some(cfgfile),
        ..Default::default()
    };
    let (started, detail) = proc::start_core_try_with(&cfg, paths, &SystemRunner, &opts);
    if !started {
        if args.tun && !was_tun {
            set_tun_enabled(&mut cfg, false);
            save(paths, &cfg);
        }
        apply::clear_applied(paths);
        output::die(&detail);
    }
    let env = SysEnv::new(paths.clone());
    apply::record_applied(paths, &cfg, Some(&paths.config_json()), &env);
    if args.tun && !was_tun {
        save(paths, &cfg);
    }
    if args.sysproxy && tun_configured(&cfg) {
        warn("TUN 模式下系统代理是多余的，已自动关闭");
    }
    let ps_opts = PostStartOptions {
        sysproxy: if args.no_sysproxy {
            "keep".to_string()
        } else {
            "auto".to_string()
        },
        do_test: !args.no_test,
        tun_strict: true,
        announce: true,
        port: None,
        api_port: None,
    };
    let _ = env.post_start(paths, &cfg, &ps_opts);
    0
}

// --------------------------------------------------------------------------- down

pub fn cmd_down(paths: &Paths, keep_sysproxy: bool) -> i32 {
    let mut cfg = load(paths);
    if tun_configured(&cfg) && !is_root() {
        output::die(
            "TUN 模式的内核是 root 起的，需要 root 才能 down：sudo proxyctl down\n  （已不做任何改动）",
        );
    }
    if let Err(e) = tun_dns::dns_override_off(paths, &SystemRunner, false) {
        if e.starts_with("读不到") {
            output::die(&e);
        }
    }
    if tun_configured(&cfg) {
        set_tun_enabled(&mut cfg, false);
        save(paths, &cfg);
        out("  已退出 TUN 模式（下次 up 只开系统代理；要 TUN 再 sudo up --tun）");
    }
    let sopts = StopCoreOptions {
        quiet: false,
        clear_active: true,
    };
    if let Err(e) = proc::stop_core_with(paths, &SystemRunner, &sopts) {
        output::die(&e);
    }
    if !keep_sysproxy {
        let _ = sysproxy::sysproxy_off(paths, &SystemRunner, false);
    }
    0
}

// --------------------------------------------------------------------------- restart

fn restore_ov(paths: &Paths, ov_changed: bool, ov_prev: &Value) {
    if !ov_changed {
        return;
    }
    let ov_path = paths.runtime_dir().join("overrides.json");
    let non_empty = ov_prev.as_object().map(|o| !o.is_empty()).unwrap_or(truthy(Some(ov_prev)));
    if non_empty {
        let _ = secure_write(&ov_path, serde_json::to_string(ov_prev).unwrap_or_default().as_bytes());
    } else {
        let _ = std::fs::remove_file(&ov_path);
    }
}

pub fn cmd_restart(paths: &Paths, args: &UpArgs) -> i32 {
    let mut cfg = load(paths);
    let old_tun_cfg = tun_configured(&cfg);
    let sysproxy_mode: Option<String> = if args.no_sysproxy {
        Some("off".to_string())
    } else if args.sysproxy {
        Some("on".to_string())
    } else {
        None
    };
    let tun_arg: Option<bool> = if args.tun {
        Some(true)
    } else if args.no_tun {
        Some(false)
    } else {
        None
    };
    if let Some(t) = tun_arg {
        set_tun_enabled(&mut cfg, t);
    }
    if let Some(p) = args.port {
        if p != 0 {
            set_nested(&mut cfg, &["client", "mixed_port"], json!(p));
        }
    }
    if let Some(p) = args.api_port {
        if p != 0 {
            set_nested(&mut cfg, &["client", "api_port"], json!(p));
        }
    }
    let mut node_name: Option<String> = None;
    if let Some(nm) = args.node.as_deref() {
        let Some(node) = node_by_name(&cfg, nm) else {
            output::die(&format!("没有节点 {nm}（proxyctl list）"));
        };
        let name = value_to_string(node.get("name").unwrap_or(&Value::Null));
        if let Some(o) = cfg.as_object_mut() {
            o.insert("active".to_string(), json!(name));
        }
        node_name = Some(name);
    }
    let ov_prev = overrides(paths);
    let mut ov = ov_prev.clone();
    if let Some(p) = args.port {
        if p != 0 {
            ov["mixed_port"] = json!(p);
        }
    }
    if let Some(p) = args.api_port {
        if p != 0 {
            ov["api_port"] = json!(p);
        }
    }
    if let Some(name) = node_name.as_deref() {
        ov["active"] = json!(name);
    }
    let ov_changed = ov != ov_prev;
    if ov_changed {
        let ov_path = paths.runtime_dir().join("overrides.json");
        if let Err(e) =
            secure_write(&ov_path, serde_json::to_string(&ov).unwrap_or_default().as_bytes())
        {
            output::die(&format!("写入 overrides.json 失败：{e}"));
        }
    }
    let utun_now = tun_dns::utun_ready(paths, &SystemRunner, None);
    if (tun_configured(&cfg) || old_tun_cfg || utun_now) && !is_root() {
        restore_ov(paths, ov_changed, &ov_prev);
        output::die("重启 TUN 内核需要 root：要先还原系统 DNS 再停内核\n  sudo proxyctl restart");
    }
    let _lock = match ApplyLock::acquire(paths, 10.0) {
        Ok(l) => l,
        Err(e) => {
            restore_ov(paths, ov_changed, &ov_prev);
            output::die(&e);
        }
    };
    let env = SysEnv::new(paths.clone());
    let ropts = RestartOptions {
        quiet: false,
        do_test: !args.no_test,
        pre_olds: None,
        sysproxy_mode,
    };
    let res = apply::prepared_restart_with_env(paths, &cfg, &ropts, &env);
    if res.ok {
        if tun_arg.is_some() && tun_configured(&cfg) != old_tun_cfg {
            save(paths, &cfg);
            if tun_arg == Some(false) {
                out("  已退出 TUN 模式（下次 up 只开系统代理；要 TUN 再 sudo up --tun）");
            }
        }
        let ms = res
            .downtime_ms
            .map(|v| v.to_string())
            .unwrap_or_else(|| "None".to_string());
        ok(&format!("内核已重启（停机 {ms} ms）"));
        return 0;
    }
    restore_ov(paths, ov_changed, &ov_prev);
    match res.state.as_str() {
        "rolled_back" => output::die_code(&res.detail, 4),
        "failed" => output::die_code(&res.detail, 5),
        _ => output::die(&res.detail),
    }
}

// --------------------------------------------------------------------------- apply / reload

pub fn apply_report(result: &ApplyResult, as_json: bool, reload_extra: bool) {
    if as_json {
        let mut v = serde_json::to_value(result).unwrap_or_else(|_| json!({}));
        if reload_extra {
            if let Some(o) = v.as_object_mut() {
                o.insert(
                    "reloaded".to_string(),
                    json!(!result.applied.is_empty() || result.restarted),
                );
                o.insert("reason".to_string(), json!(result.state));
            }
        }
        out(&serde_json::to_string(&v).unwrap_or_default());
        return;
    }
    let applied = &result.applied;
    let shown = applied
        .iter()
        .map(|t| {
            if t == "active" {
                "当前节点".to_string()
            } else {
                t.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("、");
    if !result.ok {
        if !applied.is_empty() {
            ok(&format!("已热生效（内核没重启）：{shown}"));
        }
        err_msg(if result.detail.is_empty() {
            "应用失败"
        } else {
            &result.detail
        });
        return;
    }
    if result.restarted {
        let ms = result
            .downtime_ms
            .map(|v| v.to_string())
            .unwrap_or_else(|| "None".to_string());
        ok(&format!("配置已生效（内核重启，停机 {ms} ms）"));
        return;
    }
    if !applied.is_empty() {
        ok(&format!("已热生效（内核没重启）：{shown}"));
    } else if !result.needs_restart {
        info(if result.detail.is_empty() {
            "配置已是最新"
        } else {
            &result.detail
        });
    }
    if result.needs_restart {
        let labels = result
            .cold
            .iter()
            .map(|c| c.label.clone())
            .collect::<Vec<_>>()
            .join("、");
        warn(&format!("以下改动必须重启内核才生效：{labels}"));
        if !result.detail.is_empty() && result.detail != "以下改动必须重启内核才生效" {
            out(&format!("  {}", result.detail));
        }
        info("跑 proxyctl apply --restart（或 App：菜单栏 →「重启内核」，不用 sudo）");
    }
}

pub fn run_apply_with_cfg(
    paths: &Paths,
    cfg: &Value,
    dry: bool,
    want_restart: bool,
    no_test: bool,
    as_json: bool,
) -> (ApplyResult, i32) {
    let mut result = ApplyResult::new(paths, cfg, dry);
    let opts = ApplyOptions {
        dry,
        want_restart,
        do_test: !no_test,
        quiet: as_json,
    };
    let env = SysEnv::new(paths.clone());
    let code = if as_json {
        let _q = QuietGuard::enter();
        output::with_stdout_silenced(true, || {
            apply_core(paths, cfg, &mut result, opts, &env)
        })
    } else {
        apply_core(paths, cfg, &mut result, opts, &env)
    };
    (result, code)
}

fn run_apply(
    paths: &Paths,
    dry: bool,
    want_restart: bool,
    no_test: bool,
    as_json: bool,
) -> (ApplyResult, i32) {
    let cfg = load(paths);
    run_apply_with_cfg(paths, &cfg, dry, want_restart, no_test, as_json)
}

pub fn cmd_apply(paths: &Paths, args: &ApplyArgs) -> i32 {
    let (result, code) = run_apply(paths, args.dry_run, args.restart, args.no_test, args.json);
    apply_report(&result, args.json, false);
    code
}

pub fn cmd_reload(paths: &Paths, args: &ReloadArgs) -> i32 {
    if !args.json {
        info("reload 已并入 apply：能热则热，必须重启的会列出来");
    }
    let (result, code) = run_apply(paths, args.dry_run, args.restart, args.no_test, args.json);
    apply_report(&result, args.json, true);
    code
}

// --------------------------------------------------------------------------- status

pub fn cmd_status(paths: &Paths, as_json: bool) -> i32 {
    let cfg = load(paths);
    let a = active_node(paths, &cfg).cloned();
    let pid = proc::running_pid(paths, &SystemRunner).map(|p| p as i64);
    let port = eff_port(paths, &cfg);
    let api = eff_api_port(paths, &cfg);
    let core = core_path(paths, &cfg);
    let env = SysEnv::new(paths.clone());
    if as_json {
        let st = sysproxy::sysproxy_state(&SystemRunner);
        let mut core_ver: Option<String> = None;
        let mut cur: Option<String> = None;
        let mut clash_mode = "Rule".to_string();
        let mut ai_cur = {
            let raw = str_field(cfg.get("client").and_then(|c| c.get("ai_node")));
            let t = raw.trim().to_string();
            if t.is_empty() {
                "proxy".to_string()
            } else {
                t
            }
        };
        if pid.is_some() {
            if let Ok(v) = clash::api_get(paths, "/version", Some(api), 4, None) {
                core_ver = v.get("version").and_then(|x| x.as_str()).map(|s| s.to_string());
            }
            if let Ok(v) = clash::api_get(paths, "/proxies/proxy", Some(api), 4, None) {
                cur = v.get("now").and_then(|x| x.as_str()).map(|s| s.to_string());
            }
            if let Ok(v) = clash::api_get(paths, "/configs", Some(api), 4, None) {
                if let Some(m) = v.get("mode").and_then(|x| x.as_str()) {
                    if !m.is_empty() {
                        clash_mode = m.to_string();
                    }
                }
            }
            if let Ok(v) = clash::api_get(paths, "/proxies/ai", Some(api), 4, None) {
                if let Some(n) = v.get("now").and_then(|x| x.as_str()) {
                    if !n.is_empty() {
                        ai_cur = n.to_string();
                    }
                }
            }
        }
        let active_val: Value = match cur {
            Some(c) => json!(c),
            None => a
                .as_ref()
                .and_then(|n| n.get("name"))
                .cloned()
                .unwrap_or(Value::Null),
        };
        let active_server = a
            .as_ref()
            .and_then(|n| n.get("server"))
            .cloned()
            .unwrap_or(Value::Null);
        let ai_group = truthy_default(cfg.get("client").and_then(|c| c.get("ai_group")), true);
        let tun_cfg = tun_configured(&cfg);
        let tun_ready = if tun_cfg {
            tun_dns::utun_ready(paths, &SystemRunner, None)
        } else {
            false
        };
        let dns_bad: Vec<String> = if pid.is_some() && tun_cfg {
            tun_dns::dns_misconfigured(&cfg, &SystemRunner)
        } else {
            Vec::new()
        };
        let applied_val: Value = if pid.is_some() {
            serde_json::to_value(applied_status(paths, &cfg, &env)).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let mut sp = serde_json::Map::new();
        for (s, v) in &st {
            sp.insert(
                s.clone(),
                json!({"enabled": v.enabled, "server": v.server, "port": v.port}),
            );
        }
        let mut payload = serde_json::Map::new();
        payload.insert("version".to_string(), json!(proxyctl_core::VERSION));
        payload.insert("core".to_string(), json!(core.to_string_lossy()));
        payload.insert("core_version".to_string(), json!(core_ver));
        payload.insert("running".to_string(), json!(pid.is_some()));
        payload.insert("pid".to_string(), json!(pid));
        payload.insert("port".to_string(), json!(port));
        payload.insert("api_port".to_string(), json!(api));
        payload.insert("active".to_string(), active_val);
        payload.insert("active_server".to_string(), active_server);
        payload.insert("clash_mode".to_string(), json!(clash_mode));
        payload.insert(
            "ai_node".to_string(),
            if ai_group { json!(ai_cur) } else { Value::Null },
        );
        payload.insert("tun_configured".to_string(), json!(tun_cfg));
        payload.insert("tun_ready".to_string(), json!(tun_ready));
        payload.insert("dns_misconfigured".to_string(), json!(dns_bad));
        payload.insert(
            "ad_block".to_string(),
            json!(truthy_default(cfg.get("client").and_then(|c| c.get("ad_block")), true)),
        );
        payload.insert("applied".to_string(), applied_val);
        payload.insert("sysproxy".to_string(), Value::Object(sp));
        out(&serde_json::to_string_pretty(&Value::Object(payload)).unwrap_or_default());
        return 0;
    }
    out(&format!(
        "{}proxyctl {}{}  内核 {}",
        output::c(output::C_DIM),
        proxyctl_core::VERSION,
        output::c(output::C_R),
        core.display()
    ));
    match pid {
        Some(p) => ok(&format!(
            "内核运行中 pid={p}  代理端口 {port}  API {api}"
        )),
        None => warn("内核未运行（proxyctl up）"),
    }
    let lp = proc::listener_pids(port, &SystemRunner);
    if !lp.is_empty() {
        let pids = lp
            .iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>()
            .join(",");
        info(&format!("端口 {port} 监听中 (pid {pids})"));
    }
    if pid.is_some() {
        match clash::api_get(paths, "/version", Some(api), 4, None) {
            Err(e) => warn(&format!("clash api 不可用：{e}")),
            Ok(v) => {
                info(&format!(
                    "内核版本 {}",
                    v.get("version").and_then(|x| x.as_str()).unwrap_or("?")
                ));
                let cur = clash::api_get(paths, "/proxies/proxy", Some(api), 4, None)
                    .ok()
                    .and_then(|v| v.get("now").and_then(|x| x.as_str()).map(|s| s.to_string()));
                let server_suffix = cur
                    .as_deref()
                    .and_then(|name| node_by_name(&cfg, name))
                    .and_then(|n| n.get("server"))
                    .map(|v| format!("  ({})", value_to_string(v)))
                    .unwrap_or_default();
                out(&format!(
                    "  当前出口：{}{}{}{}",
                    output::c(output::C_OK),
                    cur.clone().unwrap_or_else(|| "None".to_string()),
                    output::c(output::C_R),
                    server_suffix
                ));
                if let Ok(c) = clash::api_get(paths, "/configs", Some(api), 4, None) {
                    let mode_now = c
                        .get("mode")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Rule");
                    out(&format!("  分流模式：{mode_now}"));
                }
                if truthy_default(cfg.get("client").and_then(|c| c.get("ai_group")), true) {
                    if let Ok(v) = clash::api_get(paths, "/proxies/ai", Some(api), 4, None) {
                        if let Some(n) = v.get("now").and_then(|x| x.as_str()) {
                            if !n.is_empty() {
                                out(&format!("  AI 分组：{n}"));
                            }
                        }
                    }
                }
            }
        }
    }
    for (s, v) in sysproxy::sysproxy_state(&SystemRunner) {
        let line = if v.enabled {
            format!(
                "{}开启{} {}:{}",
                output::c(output::C_OK),
                output::c(output::C_R),
                v.server,
                v.port
            )
        } else {
            "关闭".to_string()
        };
        out(&format!("  系统代理 {s}: {line}"));
    }
    if tun_configured(&cfg) {
        let iface = tun_dns::utun_ready(paths, &SystemRunner, None);
        if iface {
            out(&format!(
                "  TUN 模式：{}已接管{} ({}, DNS {})",
                output::c(output::C_OK),
                output::c(output::C_R),
                proxyctl_core::config::tun_iface(),
                tun_dns::tun_dns_addr(&cfg)
            ));
        } else {
            out(&format!(
                "  TUN 模式：{}已配置但未生效{}（内核没起来或不是 root）",
                output::c(output::C_WARN),
                output::c(output::C_R)
            ));
        }
        let bad = tun_dns::dns_misconfigured(&cfg, &SystemRunner);
        if bad.is_empty() {
            out(&format!(
                "  系统 DNS：{}全部指向 TUN{}",
                output::c(output::C_OK),
                output::c(output::C_R)
            ));
        } else {
            out(&format!(
                "  系统 DNS：{}这些网卡没走 TUN: {}{}",
                output::c(output::C_WARN),
                bad.join(", "),
                output::c(output::C_R)
            ));
        }
    }
    if pid.is_some() {
        let st_ap = applied_status(paths, &cfg, &env);
        if !st_ap.cold.is_empty() {
            let labels = st_ap
                .cold
                .iter()
                .map(|c| c.label.clone())
                .collect::<Vec<_>>()
                .join("、");
            warn(&format!(
                "有改动还没生效：{labels}（apply --restart）"
            ));
        }
        if !st_ap.drift.is_empty() {
            warn(&format!(
                "运行时规则集与内核已载入的不一致：{}（proxyctl apply）",
                st_ap.drift.join("、")
            ));
        }
        if st_ap.cold.is_empty() && st_ap.drift.is_empty() && st_ap.at.is_some() {
            info(&format!(
                "配置已同步（{}）",
                st_ap.at.unwrap_or_default()
            ));
        }
    }
    let ad_on = truthy_default(cfg.get("client").and_then(|c| c.get("ad_block")), true);
    if ad_on {
        let has = render::rule_set_defs(paths, &cfg)
            .iter()
            .any(|d| d.get("tag").and_then(|v| v.as_str()) == Some("geosite-category-ads-all"));
        if has {
            out(&format!(
                "  广告拦截：{}开启{}（geosite-category-ads-all）",
                output::c(output::C_OK),
                output::c(output::C_R)
            ));
        } else {
            out(&format!(
                "  广告拦截：{}开启但规则集缺失{}（proxyctl rules update）",
                output::c(output::C_WARN),
                output::c(output::C_R)
            ));
        }
    } else {
        out("  广告拦截：关闭");
    }
    0
}

// --------------------------------------------------------------------------- sysproxy / dns / repair

pub fn cmd_sysproxy(paths: &Paths, state: &str) -> i32 {
    let cfg = load(paths);
    match state {
        "on" => {
            if tun_configured(&cfg) {
                output::die(
                    "TUN 模式不需要系统代理（流量已被 TUN 全局接管，开着只会绕开 TUN 的 DNS 劫持）\n  要开系统代理：先 sudo proxyctl down",
                );
            }
            if let Err(e) = sysproxy::sysproxy_on(&cfg, paths, &SystemRunner, None) {
                output::die(&e);
            }
        }
        "off" => {
            let _ = sysproxy::sysproxy_off(paths, &SystemRunner, false);
        }
        _ => {
            for (s, v) in sysproxy::sysproxy_state(&SystemRunner) {
                if v.enabled {
                    out(&format!("{s}: 开启 {}:{}", v.server, v.port));
                } else {
                    out(&format!("{s}: 关闭"));
                }
            }
        }
    }
    0
}

pub fn cmd_dns(paths: &Paths, state: &str) -> i32 {
    let cfg = load(paths);
    match state {
        "on" => {
            if let Err(e) = tun_dns::dns_override_on(&cfg, paths, &SystemRunner) {
                output::die(&e);
            }
        }
        "off" => {
            if let Err(e) = tun_dns::dns_override_off(paths, &SystemRunner, false) {
                if e.starts_with("读不到") {
                    output::die(&e);
                }
            }
        }
        _ => {
            let addr = tun_dns::tun_dns_addr(&cfg);
            for s in sysproxy::network_services(&SystemRunner) {
                let res = SystemRunner.sh(
                    &["networksetup", "-getdnsservers", s.as_str()],
                    std::time::Duration::from_secs(10),
                );
                let vals: Vec<String> = res
                    .combined()
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty() && !l.contains("aren't any"))
                    .collect();
                let mark = if vals.iter().any(|v| v == &addr) {
                    format!("{}→ TUN{}", output::c(output::C_OK), output::c(output::C_R))
                } else {
                    format!(
                        "{}系统默认{}",
                        output::c(output::C_DIM),
                        output::c(output::C_R)
                    )
                };
                let shown = if vals.is_empty() {
                    "（系统默认）".to_string()
                } else {
                    vals.join(", ")
                };
                out(&format!("  {s}: {shown}  {mark}"));
            }
        }
    }
    0
}

pub fn cmd_repair(paths: &Paths) -> i32 {
    let cfg = load(paths);
    let addr = tun_dns::tun_dns_addr(&cfg);
    let services = sysproxy::network_services(&SystemRunner);
    let stuck: Vec<String> = services
        .iter()
        .filter(|s| {
            let res = SystemRunner.sh(
                &["networksetup", "-getdnsservers", s.as_str()],
                std::time::Duration::from_secs(10),
            );
            res.combined().contains(&addr)
        })
        .cloned()
        .collect();
    if stuck.is_empty() {
        out("DNS 正常，无需修复");
        return 0;
    }
    if tun_dns::utun_ready(paths, &SystemRunner, None) {
        out(&format!(
            "TUN 在运行，DNS 指向 TUN 是正确状态（{} 个网卡），不动",
            stuck.len()
        ));
        return 0;
    }
    warn(&format!(
        "TUN 没运行但 DNS 指向 {addr}（{} 个网卡）→ 正在还原，否则整机无法解析",
        stuck.len()
    ));
    if paths.dns_backup().exists() {
        let _ = output::with_stdout_silenced(true, || {
            tun_dns::dns_override_off(paths, &SystemRunner, true)
        });
    } else {
        for s in &services {
            let _ = SystemRunner.sh(
                &["networksetup", "-setdnsservers", s.as_str(), "Empty"],
                std::time::Duration::from_secs(15),
            );
        }
    }
    ok("已还原 DNS");
    if tun_configured(&cfg) {
        info("TUN 模式仍开着；要恢复代理：sudo proxyctl up --tun");
    }
    0
}

// --------------------------------------------------------------------------- agent / autostart / helper

pub fn cmd_agent(paths: &Paths, action: &str) -> i32 {
    match action {
        "install" => {
            let template = paths
                .root()
                .join("launchd")
                .join("com.zc.proxyctl.autostart.plist");
            if !template.exists() {
                output::die(&format!("找不到模板：{}", template.display()));
            }
            match service::agent_install(paths, &SystemRunner) {
                Ok(p) => {
                    ok(&format!("已安装开机自启：{}", p.display()));
                    info("注意：TUN 模式需要 root，launchd 普通任务起不来；TUN 用户请用 sudo proxyctl up --tun，或把该任务装成 LaunchDaemon");
                }
                Err(e) => output::die(&e),
            }
        }
        "uninstall" => match service::agent_uninstall(&SystemRunner) {
            Ok(outcome) => {
                if outcome.removed_agent {
                    ok("已卸载开机自启");
                } else {
                    info("没有安装开机自启");
                }
                if outcome.removed_legacy {
                    ok("已清理历史遗留的 com.local.proxyctl");
                }
            }
            Err(e) => output::die(&e),
        },
        _ => {
            let st = service::agent_status(&SystemRunner);
            match st.loaded_line {
                Some(line) => out(&line),
                None => out("未安装"),
            }
            if st.legacy_present {
                warn("检测到历史遗留的 com.local.proxyctl，跑 proxyctl agent uninstall 清理");
            }
        }
    }
    0
}

pub fn cmd_autostart(paths: &Paths) -> i32 {
    let cfg = load(paths);
    match service::autostart_decision(&cfg, paths, &SystemRunner) {
        AutostartDecision::SkipRunning => {
            info("内核已在运行，跳过");
            0
        }
        AutostartDecision::SkipTunNeedsRoot => {
            warn("当前是 TUN 模式，需要 root 才能启动；跳过自动启动");
            warn("请手动执行：sudo proxyctl up --tun（或把本任务装成 LaunchDaemon）");
            0
        }
        AutostartDecision::RunTun => {
            let args = UpArgs {
                tun: true,
                no_test: true,
                ..Default::default()
            };
            cmd_up(paths, &args)
        }
        AutostartDecision::RunNormal => {
            let args = UpArgs {
                no_test: true,
                ..Default::default()
            };
            cmd_up(paths, &args)
        }
    }
}

pub fn cmd_helper(args: &HelperArgs) -> i32 {
    let action = args
        .action
        .clone()
        .unwrap_or_else(|| "status".to_string());
    let mut argv: Vec<String> = vec![action];
    if let Some(uid) = args.uid {
        argv.push("--uid".to_string());
        argv.push(uid.to_string());
    }
    if let Some(py) = args.python.as_deref() {
        if !py.is_empty() {
            argv.push("--python".to_string());
            argv.push(py.to_string());
        }
    }
    if args.json {
        argv.push("--json".to_string());
    }
    if args.root {
        argv.push("--root".to_string());
    }
    helperd::main(&argv)
}

// --------------------------------------------------------------------------- helpers re-export

#[allow(dead_code)]
fn _keep() {
    let _ = enabled_nodes;
    let _ = eff_port;
}
