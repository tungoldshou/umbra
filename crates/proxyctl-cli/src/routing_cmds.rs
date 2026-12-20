//! 分流名单命令：allow / deny / route / process / explain。

use serde_json::{json, Value};

use proxyctl_core::config::{load_cfg, save_cfg, truthy_default, value_strings};
use proxyctl_core::paths::Paths;
use proxyctl_core::routing::{self, ExplainEntry, ExplainOutput};

use crate::cli::{AllowArgs, DenyArgs, ExplainArgs, ProcessArgs, RouteArgs};
use crate::lifecycle::run_apply_with_cfg;
use crate::lifecycle::apply_report;
use crate::output::{self, info, ok, out};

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

fn client_list(cfg: &Value, key: &str) -> Vec<String> {
    value_strings(cfg.get("client").and_then(|c| c.get(key)))
}

fn set_client_list(cfg: &mut Value, key: &str, list: &[String]) {
    if let Some(c) = cfg.get_mut("client").and_then(|c| c.as_object_mut()) {
        c.insert(key.to_string(), json!(list));
    }
}

// --------------------------------------------------------------------------- after change

#[derive(Clone, Debug)]
struct ChangeSummary {
    ok: bool,
    hot: bool,
    needs_restart: bool,
    hot_tags: Vec<String>,
    cold_keys: Vec<String>,
    restarted: bool,
    detail: String,
    code: i32,
}

impl Default for ChangeSummary {
    fn default() -> Self {
        Self {
            ok: true,
            hot: false,
            needs_restart: false,
            hot_tags: Vec::new(),
            cold_keys: Vec::new(),
            restarted: false,
            detail: String::new(),
            code: 0,
        }
    }
}

fn after_domain_change(
    paths: &Paths,
    cfg: &Value,
    no_gen: bool,
    restart: bool,
    as_json: bool,
) -> ChangeSummary {
    let mut summary = ChangeSummary::default();
    if no_gen {
        return summary;
    }
    let (result, code) = run_apply_with_cfg(paths, cfg, false, restart, false, as_json);
    summary.ok = code == 0 || code == 3;
    summary.hot = !result.applied.is_empty();
    summary.needs_restart = !result.cold_keys.is_empty();
    summary.hot_tags = result.applied.clone();
    summary.cold_keys = result.cold_keys.clone();
    summary.restarted = result.restarted;
    summary.detail = result.detail.clone();
    summary.code = code;
    if !as_json {
        apply_report(&result, false, false);
    }
    summary
}

// --------------------------------------------------------------------------- allow / deny

fn run_domain_change(
    paths: &Paths,
    raw_domains: &[String],
    to_proxy: bool,
    target_key: &str,
    no_gen: bool,
    restart: bool,
    as_json: bool,
) -> i32 {
    let mut cfg = load(paths);
    let domains: Vec<String> = raw_domains
        .iter()
        .map(|d| routing::norm_domain(d))
        .filter(|d| !d.is_empty())
        .collect();
    if domains.is_empty() {
        output::die("没有有效域名");
    }
    let changed = routing::apply_domain_change(&mut cfg, &domains, to_proxy, Some(target_key));
    let already: Vec<String> = domains
        .iter()
        .filter(|d| !changed.contains(d))
        .cloned()
        .collect();
    if !changed.is_empty() {
        save(paths, &cfg);
    }
    let extra = if !changed.is_empty() {
        after_domain_change(paths, &cfg, no_gen, restart, as_json)
    } else {
        ChangeSummary::default()
    };
    domain_change_reply(as_json, target_key, &changed, &already, &extra);
    if matches!(extra.code, 1 | 4 | 5) {
        return extra.code;
    }
    0
}

fn domain_change_reply(
    as_json: bool,
    target_key: &str,
    changed: &[String],
    already: &[String],
    extra: &ChangeSummary,
) {
    let label = match target_key {
        "proxy_domains" => "走代理",
        "direct_domains" => "直连",
        "ai_domains" => "AI 专用",
        other => other,
    };
    if as_json {
        out(&serde_json::to_string(&json!({
            "ok": extra.ok,
            "action": target_key,
            "changed": changed,
            "unchanged": already,
            "hot": extra.hot,
            "needs_restart": extra.needs_restart,
            "hot_tags": extra.hot_tags,
            "cold_keys": extra.cold_keys,
            "restarted": extra.restarted,
            "detail": extra.detail,
            "code": extra.code,
        }))
        .unwrap_or_default());
        return;
    }
    if changed.is_empty() {
        info(&format!("这些域名已经{label}了，无需改动"));
        return;
    }
    for d in changed {
        ok(&format!("{label}：{d}"));
    }
}

pub fn cmd_allow(paths: &Paths, args: &AllowArgs) -> i32 {
    let tkey = if args.ai {
        "ai_domains"
    } else {
        "proxy_domains"
    };
    run_domain_change(
        paths,
        &args.domain,
        true,
        tkey,
        args.no_gen,
        args.restart,
        args.json,
    )
}

pub fn cmd_deny(paths: &Paths, args: &DenyArgs) -> i32 {
    run_domain_change(
        paths,
        &args.domain,
        false,
        "direct_domains",
        args.no_gen,
        args.restart,
        args.json,
    )
}

// --------------------------------------------------------------------------- route

fn route_kind_keys(kind: &str) -> Vec<&'static str> {
    match kind {
        "proxy" => vec!["proxy_domains"],
        "direct" => vec!["direct_domains"],
        "ai" => vec!["ai_domains"],
        _ => vec!["proxy_domains", "direct_domains"],
    }
}

fn route_empty_reply(as_json: bool, action: &str, kind: &str, human: &str) -> i32 {
    if as_json {
        out(&serde_json::to_string(&json!({
            "ok": true,
            "action": action,
            "kind": kind,
            "removed": [],
            "hot": false,
            "needs_restart": false,
            "hot_tags": [],
            "cold_keys": [],
            "restarted": false,
            "detail": "",
            "code": 0,
        }))
        .unwrap_or_default());
    } else {
        info(human);
    }
    0
}

fn route_change_json(action: &str, kind: &str, removed: &[String], extra: &ChangeSummary) -> String {
    serde_json::to_string(&json!({
        "ok": extra.ok,
        "action": action,
        "kind": kind,
        "removed": removed,
        "hot": extra.hot,
        "needs_restart": extra.needs_restart,
        "hot_tags": extra.hot_tags,
        "cold_keys": extra.cold_keys,
        "restarted": extra.restarted,
        "detail": extra.detail,
        "code": extra.code,
    }))
    .unwrap_or_default()
}

pub fn cmd_route(paths: &Paths, args: &RouteArgs) -> i32 {
    let (action, domains_raw) = match args.parsed() {
        Ok(v) => v,
        Err(e) => output::die_code(&e, 2),
    };
    let mut cfg = load(paths);
    let as_json = args.json;
    let kind = if args.kind.is_empty() { "all" } else { args.kind.as_str() };
    if action == "clear" {
        let keys = route_kind_keys(kind);
        let mut removed: Vec<String> = Vec::new();
        for k in &keys {
            removed.extend(client_list(&cfg, k));
        }
        if removed.is_empty() {
            return route_empty_reply(as_json, "clear", kind, "显式分流名单已经是空的，无需改动");
        }
        for k in &keys {
            set_client_list(&mut cfg, k, &[]);
        }
        save(paths, &cfg);
        let extra = after_domain_change(paths, &cfg, args.no_gen, args.restart, as_json);
        if as_json {
            out(&route_change_json("clear", kind, &removed, &extra));
        } else {
            ok(&format!("已清空显式分流名单（{} 条）", removed.len()));
        }
        if matches!(extra.code, 1 | 4 | 5) {
            return extra.code;
        }
        return 0;
    }
    if action == "rm" {
        let domains: Vec<String> = domains_raw
            .iter()
            .map(|d| routing::norm_domain(d))
            .filter(|d| !d.is_empty())
            .collect();
        let rm_keys: Vec<&str> = if kind != "all" {
            route_kind_keys(kind)
        } else {
            vec!["proxy_domains", "direct_domains", "ai_domains"]
        };
        let mut removed: Vec<String> = Vec::new();
        for key in &rm_keys {
            let old = client_list(&cfg, key);
            let mut keep: Vec<String> = Vec::new();
            for x in old {
                if domains.contains(&x) {
                    removed.push(x);
                } else {
                    keep.push(x);
                }
            }
            set_client_list(&mut cfg, key, &keep);
        }
        if removed.is_empty() {
            return route_empty_reply(as_json, "rm", kind, "名单里没有这些域名");
        }
        save(paths, &cfg);
        let extra = after_domain_change(paths, &cfg, args.no_gen, args.restart, as_json);
        if as_json {
            out(&route_change_json("rm", kind, &removed, &extra));
        } else {
            for d in &removed {
                ok(&format!("已移除：{d}"));
            }
        }
        if matches!(extra.code, 1 | 4 | 5) {
            return extra.code;
        }
        return 0;
    }
    // list
    let proxy = client_list(&cfg, "proxy_domains");
    let direct = client_list(&cfg, "direct_domains");
    let ai_doms = client_list(&cfg, "ai_domains");
    let direct_procs = client_list(&cfg, "direct_processes");
    let proxy_procs = client_list(&cfg, "proxy_processes");
    let ai_node_raw = cfg
        .get("client")
        .and_then(|c| c.get("ai_node"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let ai_node = if ai_node_raw.is_empty() {
        "proxy".to_string()
    } else {
        ai_node_raw
    };
    let ai_group = truthy_default(cfg.get("client").and_then(|c| c.get("ai_group")), true);
    if as_json {
        out(&serde_json::to_string(&json!({
            "ok": true,
            "proxy_domains": proxy,
            "direct_domains": direct,
            "ai_domains": ai_doms,
            "direct_processes": direct_procs,
            "proxy_processes": proxy_procs,
            "apple_cn_direct": truthy_default(cfg.get("client").and_then(|c| c.get("apple_cn_direct")), true),
            "ai_group": ai_group,
            "ai_node": ai_node,
            "auto_group": truthy_default(cfg.get("client").and_then(|c| c.get("auto_group")), true),
        }))
        .unwrap_or_default());
        return 0;
    }
    let c_ok = output::c(output::C_OK);
    let c_r = output::c(output::C_R);
    out(&format!("\n{c_ok}走代理{c_r}（proxy_domains）："));
    for d in &proxy {
        out(&format!("  {d}"));
    }
    if proxy.is_empty() {
        info("  （空）");
    }
    out(&format!("\n{c_ok}直连{c_r}（direct_domains）："));
    for d in &direct {
        out(&format!("  {d}"));
    }
    if direct.is_empty() {
        info("  （空）");
    }
    if ai_group {
        let shown_node = cfg
            .get("client")
            .and_then(|c| c.get("ai_node"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("proxy");
        out(&format!(
            "\n{c_ok}AI 专用{c_r}（ai_domains → 出口 {shown_node}）："
        ));
        for d in &ai_doms {
            out(&format!("  {d}"));
        }
        if ai_doms.is_empty() {
            info("  （空）");
        }
    }
    if !proxy_procs.is_empty() || !direct_procs.is_empty() {
        out(&format!("\n{c_ok}按进程分流{c_r}："));
        if !proxy_procs.is_empty() {
            out(&format!("  代理：{}", proxy_procs.join(", ")));
        }
        if !direct_procs.is_empty() {
            out(&format!("  直连：{}", direct_procs.join(", ")));
        }
    }
    0
}

// --------------------------------------------------------------------------- process

fn process_change_json(
    action: &str,
    changed: &[String],
    unchanged: &[String],
    removed: &[String],
    extra: &ChangeSummary,
) -> String {
    serde_json::to_string(&json!({
        "ok": extra.ok,
        "action": action,
        "changed": changed,
        "unchanged": unchanged,
        "removed": removed,
        "hot": extra.hot,
        "needs_restart": extra.needs_restart,
        "hot_tags": extra.hot_tags,
        "cold_keys": extra.cold_keys,
        "restarted": extra.restarted,
        "detail": extra.detail,
        "code": extra.code,
    }))
    .unwrap_or_default()
}

pub fn cmd_process(paths: &Paths, args: &ProcessArgs) -> i32 {
    let (action, names_raw) = match args.parsed() {
        Ok(v) => v,
        Err(e) => output::die_code(&e, 2),
    };
    let mut cfg = load(paths);
    let as_json = args.json;
    if action == "list" {
        let pp = client_list(&cfg, "proxy_processes");
        let dp = client_list(&cfg, "direct_processes");
        if as_json {
            out(&serde_json::to_string(&json!({
                "ok": true,
                "proxy_processes": pp,
                "direct_processes": dp,
            }))
            .unwrap_or_default());
            return 0;
        }
        let c_ok = output::c(output::C_OK);
        let c_r = output::c(output::C_R);
        let pp_s = if pp.is_empty() {
            "（空）".to_string()
        } else {
            pp.join(", ")
        };
        let dp_s = if dp.is_empty() {
            "（空）".to_string()
        } else {
            dp.join(", ")
        };
        out(&format!("\n{c_ok}走代理进程{c_r}：{pp_s}"));
        out(&format!("{c_ok}直连进程{c_r}：{dp_s}"));
        return 0;
    }
    if action == "allow" || action == "deny" {
        let names: Vec<String> = names_raw
            .iter()
            .map(|p| routing::norm_process(p))
            .filter(|p| !p.is_empty())
            .collect();
        if names.is_empty() {
            output::die("没有有效的进程名");
        }
        let pact = if action == "allow" {
            routing::ProcessAction::Allow
        } else {
            routing::ProcessAction::Deny
        };
        let change = routing::apply_process_change(&mut cfg, &names, pact, None);
        if !change.changed.is_empty() {
            save(paths, &cfg);
        }
        let extra = if !change.changed.is_empty() {
            after_domain_change(paths, &cfg, args.no_gen, args.restart, as_json)
        } else {
            ChangeSummary::default()
        };
        if as_json {
            let act = if action == "allow" {
                "proxy_processes"
            } else {
                "direct_processes"
            };
            out(&process_change_json(
                act,
                &change.changed,
                &change.unchanged,
                &[],
                &extra,
            ));
            return 0;
        }
        let label = if action == "allow" { "走代理" } else { "直连" };
        for p in &change.changed {
            ok(&format!("进程{label}：{p}"));
        }
        if change.changed.is_empty() {
            info(&format!("这些进程已经{label}了，无需改动"));
        }
        return 0;
    }
    if action == "rm" {
        let names: Vec<String> = names_raw
            .iter()
            .map(|p| routing::norm_process(p))
            .filter(|p| !p.is_empty())
            .collect();
        let change = routing::apply_process_change(
            &mut cfg,
            &names,
            routing::ProcessAction::Remove,
            None,
        );
        if !change.removed.is_empty() {
            save(paths, &cfg);
        }
        let extra = if !change.removed.is_empty() {
            after_domain_change(paths, &cfg, args.no_gen, args.restart, as_json)
        } else {
            ChangeSummary::default()
        };
        if as_json {
            out(&process_change_json("rm", &[], &[], &change.removed, &extra));
            return 0;
        }
        for p in &change.removed {
            ok(&format!("已移除进程规则：{p}"));
        }
        if change.removed.is_empty() {
            info("名单里没有这些进程");
        }
        return 0;
    }
    // clear
    let kind = if args.kind.is_empty() {
        "all"
    } else {
        args.kind.as_str()
    };
    let kind_opt = Some(kind);
    let change = routing::apply_process_change(
        &mut cfg,
        &[],
        routing::ProcessAction::Clear,
        kind_opt,
    );
    if !change.removed.is_empty() {
        save(paths, &cfg);
    }
    let extra = if !change.removed.is_empty() {
        after_domain_change(paths, &cfg, args.no_gen, args.restart, as_json)
    } else {
        ChangeSummary::default()
    };
    if as_json {
        out(&process_change_json("clear", &[], &[], &change.removed, &extra));
        return 0;
    }
    ok(&format!("已清空进程分流名单（{} 条）", change.removed.len()));
    0
}

// --------------------------------------------------------------------------- explain

fn colored_verdict(entry: &ExplainEntry, exit_desc: &str) -> String {
    let c_ok = output::c(output::C_OK);
    let c_err = output::c(output::C_ERR);
    let c_r = output::c(output::C_R);
    if entry.action == "reject" {
        return format!("{c_err}{}{c_r}", entry.verdict);
    }
    match entry.outbound.as_str() {
        "ai" => {
            let ai_exit = entry
                .exit
                .strip_prefix("ai → ")
                .unwrap_or(&entry.exit);
            format!("{c_ok}AI 分组{c_r} → {ai_exit}")
        }
        "proxy" => format!("{c_ok}走代理{c_r} → {exit_desc}"),
        "direct" => format!("{c_ok}直连{c_r}（不走代理）"),
        _ => entry.verdict.clone(),
    }
}

fn print_explain_text(entry: &ExplainEntry, exit_desc: &str) {
    let c_ok = output::c(output::C_OK);
    let c_r = output::c(output::C_R);
    out(&format!("\n=== {} ===", entry.domain));
    let resolved = if entry.resolved_ips.is_empty() {
        String::new()
    } else {
        format!("  解析：{}", entry.resolved_ips.join(", "))
    };
    out(&format!(
        "  DNS：{}（{}）{resolved}",
        entry.dns_server, entry.dns_reason
    ));
    if entry.matched {
        let idx = entry.rule_index.map(|i| i.to_string()).unwrap_or_default();
        out(&format!("  命中规则 #{idx}：{}", entry.reason));
        out(&format!("  判定：{}", colored_verdict(entry, exit_desc)));
    } else {
        out(&format!(
            "  没有命中任何域名/IP 规则 → 走 {c_ok}默认 final{c_r} → {exit_desc}"
        ));
    }
}

pub fn cmd_explain(paths: &Paths, args: &ExplainArgs) -> i32 {
    let cfg = load(paths);
    let result: ExplainOutput = routing::explain_domain(paths, &cfg, &args.domain, args.no_dns);
    if args.json {
        out(&serde_json::to_string(&result).unwrap_or_default());
        return 0;
    }
    let exit_desc = result.exit.clone();
    for entry in &result.results {
        print_explain_text(entry, &exit_desc);
    }
    0
}
