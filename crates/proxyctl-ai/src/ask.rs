//! 自然语言排障与规则助手：本地确定性规则引擎 + 可选 LLM 增强 + 白名单安全动作执行。

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use proxyctl_core::apply::{apply_core, patch_applied, ApplyOptions, ApplyResult, RealEnv};
use proxyctl_core::clash;
use proxyctl_core::config::{eff_api_port, eff_port, enabled_nodes, load_cfg, save_cfg};
use proxyctl_core::log_parse::log_errors;
use proxyctl_core::paths::Paths;
use proxyctl_core::routing::{apply_domain_change, explain_domain, norm_domain};
use proxyctl_sys::platform::SystemRunner;
use proxyctl_sys::proc::running_pid;

use crate::advise::{analyze_suggestions, collect_live_connections, AdviseReport};
use crate::config::effective_ai_cfg;
use crate::llm::{call_llm, extract_json_block};

/// `ask` 子命令参数。
#[derive(Debug, Clone, Default)]
pub struct AskArgs {
    pub question: Vec<String>,
    pub apply: bool,
    pub no_llm: bool,
    pub json: bool,
}

/// 可执行的安全动作（白名单：allow/deny/ai_domain/switch/switch_ai/mode）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskAction {
    #[serde(rename = "type")]
    pub kind: String,
    pub target: String,
    pub label: String,
    pub reason: String,
}

/// 已执行动作的结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutedAction {
    pub ok: bool,
    pub action: AskAction,
    pub detail: String,
}

/// `ask --json` 的输出结构（与 Python 版字段对齐）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskResult {
    pub ok: bool,
    pub answer: String,
    pub actions: Vec<AskAction>,
    pub used_llm: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llm_error: Option<String>,
    #[serde(default)]
    pub executed: Vec<ExecutedAction>,
}

/// 单个域名的 DNS / 路由判定证据。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExplainInfo {
    pub dns_server: String,
    pub dns_reason: String,
    pub resolved_ips: Vec<String>,
    pub matched: bool,
    pub reason: String,
    pub action: String,
    pub outbound: String,
    pub verdict: String,
}

/// 传给本地规则引擎 / LLM 的实测上下文（严格脱敏，不含任何节点凭据或密钥）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskContext {
    pub running: bool,
    pub active: String,
    pub clash_mode: String,
    pub ai_node: String,
    pub nodes: Vec<String>,
    #[serde(default)]
    pub real_errors: Vec<(usize, String)>,
    #[serde(default)]
    pub explains: HashMap<String, ExplainInfo>,
    pub advise: AdviseReport,
    #[serde(default)]
    pub ai_check: Option<Value>,
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

/// 从自然语言文本中提取并规范化域名（最多 6 个，保持出现顺序、去重）。
pub fn extract_domains_from_text(text: &str) -> Vec<String> {
    static DOMAIN_RE: OnceLock<Regex> = OnceLock::new();
    let re = DOMAIN_RE.get_or_init(|| {
        Regex::new(r"(?:https?://)?[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+(?:/[^\s]*)?")
            .expect("valid domain regex")
    });
    let mut out: Vec<String> = Vec::new();
    for m in re.find_iter(text) {
        let d = norm_domain(m.as_str());
        if !d.is_empty() && d.contains('.') && !out.contains(&d) {
            out.push(d);
            if out.len() >= 6 {
                break;
            }
        }
    }
    out
}

/// 无外部 LLM API Key 时的本地确定性规则与排障引擎。
pub fn local_ask(question: &str, cfg: &Value, ctx: &AskContext) -> AskResult {
    let q = question.trim();
    let ql = q.to_lowercase();
    let domains = extract_domains_from_text(q);
    let mut actions: Vec<AskAction> = Vec::new();
    let mut lines: Vec<String> = Vec::new();

    // 意图 1：模式切换
    if contains_any(
        &ql,
        &["全局模式", "global模式", "切到全局", "switch global", "global mode"],
    ) {
        actions.push(AskAction {
            kind: "mode".to_string(),
            target: "Global".to_string(),
            label: "切换到全局模式（Global）".to_string(),
            reason: "除局域网和节点自身 IP 外所有流量走代理".to_string(),
        });
        lines.push("已识别为分流模式切换请求：建议切换到 **Global（全局模式）**。".to_string());
    } else if contains_any(
        &ql,
        &["直连模式", "direct模式", "切到直连", "direct mode"],
    ) {
        actions.push(AskAction {
            kind: "mode".to_string(),
            target: "Direct".to_string(),
            label: "切换到直连模式（Direct）".to_string(),
            reason: "全部流量直接走本地网络".to_string(),
        });
        lines.push("已识别为分流模式切换请求：建议切换到 **Direct（直连模式）**。".to_string());
    } else if contains_any(
        &ql,
        &["规则模式", "智能分流模式", "rule模式", "rule mode"],
    ) {
        actions.push(AskAction {
            kind: "mode".to_string(),
            target: "Rule".to_string(),
            label: "切换到智能分流模式（Rule）".to_string(),
            reason: "按规则集与显式名单自动分流".to_string(),
        });
        lines.push("已识别为分流模式切换请求：建议切换到 **Rule（智能分流模式）**。".to_string());
    }

    // 意图 2：节点切换（检测问题中是否提到某个节点名）
    if let Some(nodes) = cfg.get("nodes").and_then(|v| v.as_array()) {
        for n in nodes {
            let name = n.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            if ql.contains(&name.to_lowercase())
                && contains_any(&ql, &["切", "换", "绑定", "走", "用", "switch"])
            {
                if contains_any(&ql, &["ai", "claude", "openai", "gpt", "gemini"]) {
                    actions.push(AskAction {
                        kind: "switch_ai".to_string(),
                        target: name.to_string(),
                        label: format!("将 AI 分组绑定到 {name}"),
                        reason: "让 AI 域名单独走该节点，不影响日常代理出口".to_string(),
                    });
                    lines.push(format!(
                        "可以将 **AI 策略组** 出口切换到 `{name}`（热生效，不重启内核）。"
                    ));
                } else {
                    actions.push(AskAction {
                        kind: "switch".to_string(),
                        target: name.to_string(),
                        label: format!("主出口切换到 {name}"),
                        reason: "热切换 proxy 策略组默认节点".to_string(),
                    });
                    lines.push(format!(
                        "可以将主出口切换到 `{name}`（热切换，不断现有连接）。"
                    ));
                }
            }
        }
    }

    // 意图 3：域名直连 / 代理 / AI 归类
    if !domains.is_empty() {
        let want_direct = contains_any(&ql, &["直连", "不走代理", "放行", "deny", "direct"]);
        let want_ai = contains_any(&ql, &["ai组", "ai分组", "走ai", "ai 组", "ai 专用"]);
        let want_proxy = contains_any(&ql, &["走代理", "代理", "翻墙", "allow", "proxy"])
            && !want_direct;
        let want_explain = contains_any(
            &ql,
            &["为什么", "怎么", "慢", "打不开", "查", "走哪", "explain", "why", "?", "？"],
        );

        for d in &domains {
            let ex = ctx.explains.get(d);
            if let Some(ex) = ex {
                let hit = if ex.reason.is_empty() {
                    String::new()
                } else {
                    format!("（命中 `{}`）", ex.reason)
                };
                lines.push(format!(
                    "- `{d}`：DNS 走 `{}`（{}），路由判定 **{}**{}",
                    ex.dns_server, ex.dns_reason, ex.verdict, hit
                ));
            }
            if want_direct {
                actions.push(AskAction {
                    kind: "deny".to_string(),
                    target: d.clone(),
                    label: format!("将 {d} 加入直连"),
                    reason: "热写入 pc-direct-domains.json，零重启生效".to_string(),
                });
            } else if want_ai {
                actions.push(AskAction {
                    kind: "ai_domain".to_string(),
                    target: d.clone(),
                    label: format!("将 {d} 加入 AI 专用组"),
                    reason: "热写入 pc-ai-domains.json，走独立 AI 出口".to_string(),
                });
            } else if want_proxy {
                actions.push(AskAction {
                    kind: "allow".to_string(),
                    target: d.clone(),
                    label: format!("将 {d} 加入代理"),
                    reason: "热写入 pc-proxy-domains.json，用远程 DoH 解析并走代理".to_string(),
                });
            } else if want_explain {
                if let Some(ex) = ex {
                    // 排障建议
                    if ex.outbound == "direct" {
                        actions.push(AskAction {
                            kind: "allow".to_string(),
                            target: d.clone(),
                            label: format!("尝试改走代理：{d}"),
                            reason: "如果直连慢或打不开，可切换为走代理".to_string(),
                        });
                    } else if ex.action == "reject" {
                        actions.push(AskAction {
                            kind: "deny".to_string(),
                            target: d.clone(),
                            label: format!("放行误杀域名（直连）：{d}"),
                            reason: "当前被广告规则拦截，加入显式名单即可放行".to_string(),
                        });
                    } else {
                        actions.push(AskAction {
                            kind: "deny".to_string(),
                            target: d.clone(),
                            label: format!("尝试改走直连：{d}"),
                            reason: "若是国内站被误判走代理，改直连可显著降延迟".to_string(),
                        });
                    }
                }
            }
        }
    }

    // 意图 4：健康 / 报错 / 为什么慢 / 默认汇总
    if lines.is_empty() {
        let adv = &ctx.advise;
        let running_txt = if ctx.running { "运行中" } else { "未运行" };
        let active = if ctx.active.is_empty() {
            "-"
        } else {
            ctx.active.as_str()
        };
        let mode = if ctx.clash_mode.is_empty() {
            "Rule"
        } else {
            ctx.clash_mode.as_str()
        };
        lines.push(format!(
            "当前内核{running_txt}，出口 `{active}`，分流模式 `{mode}`，活动连接 {} 条（其中 {} 条落入兜底 final）。",
            adv.total_connections, adv.final_connections
        ));
        if !ctx.real_errors.is_empty() {
            lines.push("近期内核真实报错：".to_string());
            for (cnt, sample) in ctx.real_errors.iter().take(4) {
                lines.push(format!("- {cnt}× `{sample}`"));
            }
        } else {
            lines.push("最近 60 分钟内核无真实报错。".to_string());
        }
        for diag in &adv.diagnostics {
            lines.push(format!("- 诊断：{diag}"));
        }
        for sug in adv.suggestions.iter().take(4) {
            let (kind, label_prefix) = match sug.recommended_action.as_str() {
                "direct" => ("deny", "直连"),
                "ai" => ("ai_domain", "AI 组"),
                "proxy" => ("allow", "代理"),
                _ => ("deny", "代理"),
            };
            actions.push(AskAction {
                kind: kind.to_string(),
                target: sug.domain.clone(),
                label: format!("{label_prefix}：{}", sug.domain),
                reason: sug.reason.clone(),
            });
        }
    }

    if actions.len() > 6 {
        actions.truncate(6);
    }

    AskResult {
        ok: true,
        answer: lines.join("\n"),
        actions,
        used_llm: false,
        llm_error: None,
        executed: Vec::new(),
    }
}

fn is_running(paths: &Paths) -> bool {
    running_pid(paths, &SystemRunner).is_some()
}

fn fail(action: &AskAction, detail: impl Into<String>) -> ExecutedAction {
    ExecutedAction {
        ok: false,
        action: action.clone(),
        detail: detail.into(),
    }
}

/// 执行白名单内的安全动作（绝不拼接 shell，不碰 root 特权命令）。
pub fn execute_safe_action(action: &AskAction, paths: &Paths) -> ExecutedAction {
    let atype = action.kind.trim();
    let target = action.target.trim();
    let mut cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => return fail(action, format!("加载配置失败：{e}")),
    };

    if matches!(atype, "allow" | "deny" | "ai_domain") {
        let d = norm_domain(target);
        if d.is_empty() {
            return fail(action, format!("非法域名：{target}"));
        }
        let tkey = match atype {
            "allow" => "proxy_domains",
            "deny" => "direct_domains",
            _ => "ai_domains",
        };
        let changed = apply_domain_change(
            &mut cfg,
            std::slice::from_ref(&d),
            atype != "deny",
            Some(tkey),
        );
        if changed.is_empty() {
            return ExecutedAction {
                ok: true,
                action: action.clone(),
                detail: format!("{d} 已在目标名单中"),
            };
        }
        if let Err(e) = save_cfg(paths, &cfg) {
            return fail(action, format!("保存配置失败：{e}"));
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
        let hot = !res.applied.is_empty();
        return ExecutedAction {
            ok: matches!(code, 0 | 3),
            action: action.clone(),
            detail: format!(
                "已更新 {d}（{}）",
                if hot { "热生效" } else { "已写盘" }
            ),
        };
    }

    if atype == "mode" {
        let val = match target.to_lowercase().as_str() {
            "rule" => "Rule",
            "global" => "Global",
            "direct" => "Direct",
            _ => return fail(action, format!("未知模式：{target}")),
        };
        if !is_running(paths) {
            return fail(action, "内核未运行");
        }
        let api_port = Some(eff_api_port(paths, &cfg));
        return match clash::api_patch(
            paths,
            "/configs",
            &json!({"mode": val}),
            api_port,
            6,
            None,
        ) {
            Ok(_) => ExecutedAction {
                ok: true,
                action: action.clone(),
                detail: format!("分流模式已切到 {val}"),
            },
            Err(e) => fail(action, format!("切换分流模式失败：{e}")),
        };
    }

    if matches!(atype, "switch" | "switch_ai") {
        let api_port = Some(eff_api_port(paths, &cfg));
        if atype == "switch_ai" {
            if !cfg.get("client").map(|v| v.is_object()).unwrap_or(false) {
                cfg["client"] = json!({});
            }
            let ai_val = if target == "proxy" { "" } else { target };
            cfg["client"]["ai_node"] = json!(ai_val);
            if let Err(e) = save_cfg(paths, &cfg) {
                return fail(action, format!("保存配置失败：{e}"));
            }
            if is_running(paths) {
                if let Err(e) = clash::api_put(
                    paths,
                    "/proxies/ai",
                    &json!({"name": target}),
                    api_port,
                    6,
                    None,
                ) {
                    return fail(action, format!("AI 分组切换失败：{e}"));
                }
            }
            return ExecutedAction {
                ok: true,
                action: action.clone(),
                detail: format!("AI 分组已切到 {target}"),
            };
        }
        if !is_running(paths) {
            return fail(action, "内核未运行");
        }
        if let Err(e) = clash::api_put(
            paths,
            "/proxies/proxy",
            &json!({"name": target}),
            api_port,
            6,
            None,
        ) {
            return fail(action, format!("切换失败：{e}"));
        }
        cfg["active"] = json!(target);
        if let Err(e) = save_cfg(paths, &cfg) {
            return fail(action, format!("保存配置失败：{e}"));
        }
        patch_applied(paths, &cfg, &[], Some(target));
        return ExecutedAction {
            ok: true,
            action: action.clone(),
            detail: format!("主出口已切到 {target}"),
        };
    }

    fail(action, format!("不支持的动作类型：{atype}"))
}

/// 读取 AI 可用性检测缓存；不存在或损坏返回 None。
pub fn load_ai_check_cache(paths: &Paths) -> Option<Value> {
    let raw = std::fs::read_to_string(paths.ai_check_cache()).ok()?;
    serde_json::from_str::<Value>(&raw).ok()
}

/// 执行 `proxyctl ask`。
pub fn cmd_ask(paths: &Paths, args: &AskArgs) -> i32 {
    let question = args.question.join(" ").trim().to_string();
    if question.is_empty() {
        eprintln!("✘ 请输入要询问的问题，例如：proxyctl ask '为什么 icloud.com 走代理'");
        return 1;
    }
    let cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("✘ {e}");
            return 1;
        }
    };
    let conns = collect_live_connections(paths);
    let log_groups = log_errors(paths, 4000, 60);
    let real_errors: Vec<(usize, String)> = log_groups
        .iter()
        .filter(|e| !e.noise)
        .map(|e| (e.count, e.signature.clone()))
        .collect();
    let adv = analyze_suggestions(&cfg, &conns, &log_groups);

    // 收集问题中提到的域名的 explain 证据
    let mut explains: HashMap<String, ExplainInfo> = HashMap::new();
    for d in extract_domains_from_text(&question) {
        let out = explain_domain(paths, &cfg, std::slice::from_ref(&d), false);
        if let Some(entry) = out.results.into_iter().next() {
            explains.insert(
                d,
                ExplainInfo {
                    dns_server: entry.dns_server,
                    dns_reason: entry.dns_reason,
                    resolved_ips: entry.resolved_ips,
                    matched: entry.matched,
                    reason: entry.reason,
                    action: entry.action,
                    outbound: entry.outbound,
                    verdict: entry.verdict,
                },
            );
        }
    }

    let running = is_running(paths);
    let mut clash_mode = "Rule".to_string();
    let mut active = cfg
        .get("active")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if running {
        let api_port = Some(eff_api_port(paths, &cfg));
        if let Ok(v) = clash::api_get(paths, "/configs", api_port, 6, None) {
            if let Some(m) = v
                .get("mode")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
            {
                clash_mode = m.to_string();
            }
        }
        if let Ok(v) = clash::api_get(paths, "/proxies/proxy", api_port, 6, None) {
            if let Some(now) = v
                .get("now")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
            {
                active = now.to_string();
            }
        }
    }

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
    let nodes: Vec<String> = enabled_nodes(&cfg)
        .iter()
        .filter_map(|n| {
            n.get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .collect();
    let ctx = AskContext {
        running,
        active,
        clash_mode,
        ai_node,
        nodes,
        real_errors: real_errors.iter().take(6).cloned().collect(),
        explains,
        advise: adv,
        ai_check: load_ai_check_cache(paths),
    };

    let eff = effective_ai_cfg(&cfg);
    let mut result: Option<AskResult> = None;
    let mut llm_err = String::new();
    if eff.configured && !args.no_llm {
        let sys_p = "你是 proxyctl（sing-box 客户端）的本地分流排障与规则助手。必须严格依据给定的实测上下文回答，不要编造不存在的节点或规则。只返回 JSON：{\"answer\":\"简洁清晰的中文回答（可用 Markdown 列表）\",\"actions\":[{\"type\":\"allow|deny|ai_domain|switch|switch_ai|mode\",\"target\":\"域名/节点名/Rule|Global|Direct\",\"label\":\"按钮文案\",\"reason\":\"简短理由\"}]}。";
        // 严格脱敏：ctx 不含任何节点凭据或密钥
        let user_payload = json!({"question": question, "context": ctx});
        let user_p =
            serde_json::to_string(&user_payload).unwrap_or_else(|_| "{}".to_string());
        let proxy_port = if running {
            Some(eff_port(paths, &cfg))
        } else {
            None
        };
        match call_llm(&eff, sys_p, &user_p, 35, proxy_port) {
            Ok(txt) => {
                if let Some(parsed) = extract_json_block(&txt) {
                    if let Some(answer) = parsed
                        .get("answer")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        let mut safe_actions: Vec<AskAction> = Vec::new();
                        if let Some(arr) = parsed.get("actions").and_then(|v| v.as_array()) {
                            for a in arr {
                                let t = a.get("type").and_then(|v| v.as_str()).unwrap_or("");
                                let target =
                                    a.get("target").and_then(|v| v.as_str()).unwrap_or("");
                                if matches!(
                                    t,
                                    "allow"
                                        | "deny"
                                        | "ai_domain"
                                        | "switch"
                                        | "switch_ai"
                                        | "mode"
                                ) && !target.is_empty()
                                {
                                    let label = a
                                        .get("label")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                        .map(|s| s.to_string())
                                        .unwrap_or_else(|| format!("{t} {target}"));
                                    let reason = a
                                        .get("reason")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    safe_actions.push(AskAction {
                                        kind: t.to_string(),
                                        target: target.to_string(),
                                        label,
                                        reason,
                                    });
                                }
                            }
                        }
                        if safe_actions.len() > 6 {
                            safe_actions.truncate(6);
                        }
                        result = Some(AskResult {
                            ok: true,
                            answer: answer.to_string(),
                            actions: safe_actions,
                            used_llm: true,
                            llm_error: None,
                            executed: Vec::new(),
                        });
                    }
                }
            }
            Err(e) => {
                llm_err = e.to_string();
            }
        }
    }

    let mut result = match result {
        Some(r) => r,
        None => {
            let mut r = local_ask(&question, &cfg, &ctx);
            if !llm_err.is_empty() {
                r.llm_error = Some(llm_err);
            }
            r
        }
    };

    let mut executed: Vec<ExecutedAction> = Vec::new();
    if args.apply && !result.actions.is_empty() {
        let actions = result.actions.clone();
        for act in &actions {
            executed.push(execute_safe_action(act, paths));
        }
    }
    result.ok = true;
    result.executed = executed;

    if args.json {
        println!(
            "{}",
            serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_string())
        );
        return 0;
    }

    println!("\n{}", result.answer);
    if !result.actions.is_empty() && result.executed.is_empty() {
        println!("\n可执行建议（加 --apply 自动执行）：");
        for a in &result.actions {
            let suffix = if a.reason.is_empty() {
                String::new()
            } else {
                format!(" — {}", a.reason)
            };
            println!("  · [{}] {}{}", a.kind, a.label, suffix);
        }
    }
    for ex in &result.executed {
        if ex.ok {
            println!("✔ {}", ex.detail);
        } else {
            eprintln!("✘ {}", ex.detail);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cfg() -> Value {
        json!({
            "client": {"ai_node": "", "ai_group": true},
            "nodes": [
                {"name": "hk-01", "server": "203.0.113.20"},
                {"name": "us-ai", "server": "203.0.113.21"}
            ],
            "active": "hk-01"
        })
    }

    #[test]
    fn extract_domains_from_text_works() {
        let ds = extract_domains_from_text("把 foo.cn 直连");
        assert_eq!(ds, vec!["foo.cn".to_string()]);

        let ds = extract_domains_from_text(
            "https://api.openai.com/v1/chat 和 foo.cn 以及 foo.cn 还有 a.b.example.com",
        );
        assert_eq!(
            ds,
            vec![
                "api.openai.com".to_string(),
                "foo.cn".to_string(),
                "a.b.example.com".to_string()
            ]
        );

        // 最多 6 个
        let many = "a.com b.com c.com d.com e.com f.com g.com";
        assert_eq!(extract_domains_from_text(many).len(), 6);
        assert!(extract_domains_from_text("为什么慢").is_empty());
    }

    #[test]
    fn local_ask_parses_direct_domain_into_safe_action() {
        let cfg = sample_cfg();
        let ctx = AskContext::default();
        let res = local_ask("把 foo.cn 直连", &cfg, &ctx);
        assert!(res.ok);
        assert!(!res.used_llm);
        assert!(res.executed.is_empty());
        let act = res
            .actions
            .iter()
            .find(|a| a.kind == "deny" && a.target == "foo.cn")
            .expect("应产出 deny foo.cn 安全动作");
        assert_eq!(act.label, "将 foo.cn 加入直连");
        assert!(act.reason.contains("pc-direct-domains.json"));
        let json = serde_json::to_value(&res).unwrap();
        assert_eq!(json["actions"][0]["type"], "deny");
        assert_eq!(json["actions"][0]["target"], "foo.cn");
    }

    #[test]
    fn local_ask_parses_ai_group_domain() {
        let cfg = sample_cfg();
        let ctx = AskContext::default();
        let res = local_ask("让 openai.com 走 AI 组", &cfg, &ctx);
        let act = res
            .actions
            .iter()
            .find(|a| a.kind == "ai_domain" && a.target == "openai.com")
            .expect("应产出 ai_domain 动作");
        assert_eq!(act.label, "将 openai.com 加入 AI 专用组");
    }

    #[test]
    fn local_ask_mode_and_node_switch() {
        let cfg = sample_cfg();
        let ctx = AskContext::default();

        let res = local_ask("切到全局模式", &cfg, &ctx);
        assert_eq!(res.actions[0].kind, "mode");
        assert_eq!(res.actions[0].target, "Global");

        let res = local_ask("把主出口切到 hk-01", &cfg, &ctx);
        assert_eq!(res.actions[0].kind, "switch");
        assert_eq!(res.actions[0].target, "hk-01");

        let res = local_ask("把 AI 绑定到 us-ai", &cfg, &ctx);
        assert_eq!(res.actions[0].kind, "switch_ai");
        assert_eq!(res.actions[0].target, "us-ai");
    }

    #[test]
    fn local_ask_explains_troubleshooting() {
        let cfg = sample_cfg();
        let mut explains = HashMap::new();
        explains.insert(
            "foo.cn".to_string(),
            ExplainInfo {
                dns_server: "remote".to_string(),
                dns_reason: "final".to_string(),
                resolved_ips: vec!["203.0.113.60".to_string()],
                matched: true,
                reason: "rule_set=geosite-cn".to_string(),
                action: "route".to_string(),
                outbound: "direct".to_string(),
                verdict: "直连（不走代理）".to_string(),
            },
        );
        let ctx = AskContext {
            running: true,
            active: "hk-01".to_string(),
            clash_mode: "Rule".to_string(),
            explains,
            ..Default::default()
        };
        let res = local_ask("为什么 foo.cn 打不开", &cfg, &ctx);
        assert!(res.answer.contains("DNS 走 `remote`"));
        assert!(res.answer.contains("直连（不走代理）"));
        let act = res
            .actions
            .iter()
            .find(|a| a.kind == "allow" && a.target == "foo.cn")
            .expect("直连域名排障应建议改走代理");
        assert!(act.label.contains("尝试改走代理"));
    }

    #[test]
    fn local_ask_default_summary_uses_advise() {
        let cfg = sample_cfg();
        let ctx = AskContext {
            running: false,
            active: "".to_string(),
            clash_mode: "".to_string(),
            real_errors: vec![(3, "dns: exchange failed for foo.cn".to_string())],
            advise: AdviseReport {
                ok: true,
                used_llm: false,
                total_connections: 5,
                final_connections: 4,
                diagnostics: vec!["检测到套娃".to_string()],
                suggestions: vec![crate::advise::AdviseSuggestion {
                    id: "direct:foo.cn".to_string(),
                    domain: "foo.cn".to_string(),
                    recommended_action: "direct".to_string(),
                    reason: "测试理由".to_string(),
                    confidence: "high".to_string(),
                    current_rule: "final".to_string(),
                    current_chain: "proxy".to_string(),
                    count: 2,
                    bytes: 100,
                    source: "heuristic".to_string(),
                }],
                llm_error: None,
            },
            ..Default::default()
        };
        let res = local_ask("现在怎么样", &cfg, &ctx);
        assert!(res.answer.contains("当前内核未运行"));
        assert!(res.answer.contains("活动连接 5 条"));
        assert!(res.answer.contains("3×"));
        assert!(res.answer.contains("诊断：检测到套娃"));
        assert_eq!(res.actions[0].kind, "deny");
        assert_eq!(res.actions[0].target, "foo.cn");
    }

    #[test]
    fn execute_safe_action_rejects_unknown_and_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let cfg = json!({
            "client": {"proxy_domains": [], "direct_domains": [], "ai_domains": []},
            "nodes": [],
            "active": ""
        });
        std::fs::write(paths.nodes_json(), serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        let bad_kind = AskAction {
            kind: "shell".to_string(),
            target: "rm -rf /".to_string(),
            label: String::new(),
            reason: String::new(),
        };
        let ex = execute_safe_action(&bad_kind, &paths);
        assert!(!ex.ok);
        assert!(ex.detail.contains("不支持的动作类型"));

        let bad_domain = AskAction {
            kind: "deny".to_string(),
            target: "not a domain".to_string(),
            label: String::new(),
            reason: String::new(),
        };
        let ex = execute_safe_action(&bad_domain, &paths);
        assert!(!ex.ok);
        assert!(ex.detail.contains("非法域名"));

        let bad_mode = AskAction {
            kind: "mode".to_string(),
            target: "bogus".to_string(),
            label: String::new(),
            reason: String::new(),
        };
        let ex = execute_safe_action(&bad_mode, &paths);
        assert!(!ex.ok);
        assert!(ex.detail.contains("未知模式"));
    }
}
