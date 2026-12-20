//! 智能分流顾问：基于活动连接与内核日志的确定性启发式分析，可选 LLM 增强。

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use proxyctl_core::clash;
use proxyctl_core::config::{
    eff_port, is_ip, load_cfg, truthy_default, APPLE_CN_DIRECT_DOMAINS, APPLE_PROXY_EXCLUSIONS,
};
use proxyctl_core::log_parse::{log_errors, LogError};
use proxyctl_core::render::domains_of;
use proxyctl_core::routing::norm_domain;
use proxyctl_core::Paths;
use proxyctl_sys::platform::SystemRunner;
use proxyctl_sys::proc::running_pid;

use crate::config::effective_ai_cfg;
use crate::llm::{call_llm, extract_json_block};

/// 已知海外 AI 服务域名（与 ai_tools.py 保持一致）。
pub const KNOWN_OVERSEAS_AI: &[&str] = &[
    "openai.com",
    "chatgpt.com",
    "oaistatic.com",
    "oaiusercontent.com",
    "anthropic.com",
    "claude.ai",
    "claude.com",
    "gemini.google.com",
    "generativelanguage.googleapis.com",
    "aistudio.google.com",
    "grok.com",
    "x.ai",
    "perplexity.ai",
    "cursor.sh",
    "cursor.com",
    "copilot.github.com",
    "api.githubcopilot.com",
    "poe.com",
    "groq.com",
    "openrouter.ai",
    "arena.ai",
    "lmarena.ai",
    "mistral.ai",
    "cohere.com",
    "together.ai",
    "fireworks.ai",
    "replicate.com",
    "midjourney.com",
    "v0.dev",
    "windsurf.com",
    "codeium.com",
    "t3.codes",
    "huggingface.co",
];

/// 已知国内 AI / 研发服务域名（误走代理时应建议直连）。
pub const KNOWN_CN_AI: &[&str] = &[
    "bigmodel.cn",
    "chatglm.site",
    "zhipuai.cn",
    "z.ai",
    "zcode-ai.com",
    "opencode.ai",
    "deepseek.com",
    "moonshot.cn",
    "kimi.ai",
    "qwen.ai",
    "tongyi.aliyun.com",
    "dashscope.aliyuncs.com",
    "doubao.com",
    "volces.com",
    "minimax.chat",
    "minimaxi.com",
    "siliconflow.cn",
    "baichuan-ai.com",
    "workbuddy.ai",
    "lingyiwanwu.com",
    "sensetime.com",
    "xfyun.cn",
];

/// 国内 TLD / 云厂商后缀。
pub const KNOWN_CN_SUFFIXES: &[&str] = &[
    ".cn",
    ".com.cn",
    ".net.cn",
    ".org.cn",
    ".gov.cn",
    ".edu.cn",
    ".aliyuncs.com",
    ".alicdn.com",
    ".myqcloud.com",
    ".qcloud.com",
    ".bcebos.com",
    ".bdstatic.com",
    ".byteimg.com",
    ".bytedance.com",
    ".volcengine.com",
    ".huaweicloud.com",
    ".jdcloud.com",
    ".ksyun.com",
    ".bilibili.com",
    ".bilivideo.com",
    ".qq.com",
    ".wechat.com",
    ".weixin.com",
    ".taobao.com",
    ".tmall.com",
    ".jd.com",
    ".163.com",
    ".126.net",
    ".zhihu.com",
    ".feishu.cn",
    ".dingtalk.com",
];

/// 已知海外研发服务域名（高频 final 连接优先归入代理）。
pub const KNOWN_OVERSEAS_DEV: &[&str] = &[
    "github.com",
    "githubusercontent.com",
    "npmjs.org",
    "pypi.org",
    "docker.io",
    "docker.com",
    "crates.io",
    "golang.org",
    "google.com",
    "googleapis.com",
    "gstatic.com",
    "cloudflare.com",
    "vercel.com",
    "vercel.app",
    "netlify.app",
    "aws.amazon.com",
    "stripe.com",
];

/// `advise` 子命令参数。
#[derive(Debug, Clone, Default)]
pub struct AdviseArgs {
    pub llm: bool,
    pub json: bool,
}

/// 单条分流优化建议。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdviseSuggestion {
    pub id: String,
    pub domain: String,
    pub recommended_action: String,
    pub reason: String,
    pub confidence: String,
    pub current_rule: String,
    pub current_chain: String,
    pub count: u64,
    pub bytes: u64,
    pub source: String,
}

/// `advise --json` 的输出结构（与 Python 版字段完全对齐）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdviseReport {
    pub ok: bool,
    pub used_llm: bool,
    pub total_connections: u64,
    pub final_connections: u64,
    pub diagnostics: Vec<String>,
    pub suggestions: Vec<AdviseSuggestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llm_error: Option<String>,
}

/// 把子域名收敛到便于建规则的根域（例如 a.b.example.com -> example.com，保留 .com.cn 等双级后缀）。
pub fn base_domain(host: &str) -> String {
    let h = host.trim().to_lowercase();
    let h = h.trim_end_matches('.');
    if h.is_empty() || is_ip(h) {
        return String::new();
    }
    let parts: Vec<&str> = h.split('.').collect();
    if parts.len() <= 2 {
        return h.to_string();
    }
    let two = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    const TWO_LEVEL: &[&str] = &[
        "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn", "co.jp", "co.uk", "com.hk", "com.tw",
    ];
    if TWO_LEVEL.contains(&two.as_str()) {
        if parts.len() >= 3 {
            return parts[parts.len() - 3..].join(".");
        }
        return h.to_string();
    }
    // 对 googleapis.com / github.com 等保持精准子域（避免把整个 googleapis.com 或 aliyuncs.com 误归类）
    const KEEP_SUBDOMAIN: &[&str] = &[
        "googleapis.com",
        "github.com",
        "apple.com",
        "icloud.com",
        "aliyuncs.com",
        "myqcloud.com",
    ];
    if KEEP_SUBDOMAIN.contains(&two.as_str()) {
        return h.to_string();
    }
    two
}

/// 判断 host 是否命中域名集合（等于集合内某域或其子域）。
pub fn domain_in_set<'a, I>(host: &str, domain_set: I) -> bool
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let h_raw = host.trim().to_lowercase();
    let h = h_raw.trim_end_matches('.');
    if h.is_empty() {
        return false;
    }
    for d in domain_set {
        let d_raw = d.as_ref().trim().to_lowercase();
        let d = d_raw.trim_end_matches('.');
        if d.is_empty() {
            continue;
        }
        if h == d || h.ends_with(&format!(".{d}")) {
            return true;
        }
    }
    false
}

/// 读取当前活动连接；内核未运行或 API 不可用时返回空列表。
pub fn collect_live_connections(paths: &Paths) -> Vec<Value> {
    if running_pid(paths, &SystemRunner).is_none() {
        return Vec::new();
    }
    match clash::get_connections(paths, None) {
        Ok(data) => data
            .get("connections")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

#[derive(Default)]
struct HostAgg {
    count: u64,
    bytes: u64,
    rules: HashSet<String>,
    chains: HashSet<String>,
}

struct ExistingDomains {
    proxy: HashSet<String>,
    direct: HashSet<String>,
    ai: HashSet<String>,
}

fn num_u64(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_i64().map(|x| x.max(0) as u64))
            .or_else(|| n.as_f64().map(|f| if f > 0.0 { f as u64 } else { 0 }))
            .unwrap_or(0),
        Some(Value::String(s)) => {
            let t = s.trim();
            t.parse::<u64>()
                .unwrap_or_else(|_| t.parse::<f64>().map(|f| f.max(0.0) as u64).unwrap_or(0))
        }
        _ => 0,
    }
}

fn sorted_join(set: &HashSet<String>) -> String {
    let mut v: Vec<&str> = set.iter().map(|s| s.as_str()).collect();
    v.sort();
    v.join(", ")
}

#[allow(clippy::too_many_arguments)]
fn push_suggestion(
    suggestions: &mut Vec<AdviseSuggestion>,
    seen: &mut HashSet<(String, String)>,
    existing: &ExistingDomains,
    domain: &str,
    action: &str,
    reason: &str,
    confidence: &str,
    info: Option<&HostAgg>,
    source: &str,
) {
    let dom = norm_domain(domain);
    if dom.is_empty() || seen.contains(&(dom.clone(), action.to_string())) {
        return;
    }
    let already = match action {
        "direct" => domain_in_set(&dom, &existing.direct),
        "proxy" => domain_in_set(&dom, &existing.proxy),
        "ai" => domain_in_set(&dom, &existing.ai),
        _ => false,
    };
    if already {
        return;
    }
    seen.insert((dom.clone(), action.to_string()));
    let rules = info.map(|i| sorted_join(&i.rules)).unwrap_or_default();
    let chains = info.map(|i| sorted_join(&i.chains)).unwrap_or_default();
    suggestions.push(AdviseSuggestion {
        id: format!("{action}:{dom}"),
        domain: dom,
        recommended_action: action.to_string(),
        reason: reason.to_string(),
        confidence: confidence.to_string(),
        current_rule: if rules.is_empty() {
            "final".to_string()
        } else {
            rules
        },
        current_chain: if chains.is_empty() {
            "proxy".to_string()
        } else {
            chains
        },
        count: info.map(|i| i.count).unwrap_or(0),
        bytes: info.map(|i| i.bytes).unwrap_or(0),
        source: source.to_string(),
    });
}

/// 纯确定性启发式分析（可直接用于离线单测与无 API Key 场景）。
pub fn analyze_suggestions(cfg: &Value, conns: &[Value], log_groups: &[LogError]) -> AdviseReport {
    let c = cfg.get("client").cloned().unwrap_or_else(|| json!({}));
    let existing = ExistingDomains {
        proxy: domains_of(cfg, "proxy_domains").into_iter().collect(),
        direct: domains_of(cfg, "direct_domains").into_iter().collect(),
        ai: domains_of(cfg, "ai_domains").into_iter().collect(),
    };
    let mut node_ips: HashSet<String> = HashSet::new();
    if let Some(nodes) = cfg.get("nodes").and_then(|v| v.as_array()) {
        for n in nodes {
            if let Some(s) = n.get("server").and_then(|v| v.as_str()) {
                if !s.is_empty() {
                    node_ips.insert(s.to_string());
                }
            }
        }
    }

    // 按 host 聚合活动连接
    let mut by_host: HashMap<String, HostAgg> = HashMap::new();
    let mut final_count: u64 = 0;
    let mut node_loop_count: u64 = 0;
    for conn in conns {
        let md = conn.get("metadata");
        let host_raw = md
            .and_then(|m| m.get("host"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        let host = host_raw.trim_end_matches('.');
        let ip = md
            .and_then(|m| m.get("destinationIP"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let rule = conn
            .get("rule")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let chains: Vec<String> = conn
            .get("chains")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let chain = chains.first().cloned().unwrap_or_default();

        if rule == "final" {
            final_count += 1;
        }
        if !ip.is_empty() && node_ips.contains(ip) && !chains.iter().any(|x| x == "direct") {
            node_loop_count += 1;
        }
        if host.is_empty() || is_ip(host) {
            continue;
        }
        let item = by_host.entry(host.to_string()).or_default();
        item.count += 1;
        item.bytes += num_u64(conn.get("upload")) + num_u64(conn.get("download"));
        if !rule.is_empty() {
            item.rules.insert(rule.to_string());
        }
        if !chain.is_empty() {
            item.chains.insert(chain);
        }
    }

    let mut suggestions: Vec<AdviseSuggestion> = Vec::new();
    let mut seen_targets: HashSet<(String, String)> = HashSet::new();
    let ai_group = truthy_default(c.get("ai_group"), true);

    // 1. 分析实时连接
    let mut hosts: Vec<(&String, &HostAgg)> = by_host.iter().collect();
    hosts.sort_by(|a, b| {
        b.1.count
            .cmp(&a.1.count)
            .then_with(|| b.1.bytes.cmp(&a.1.bytes))
            .then_with(|| a.0.cmp(b.0))
    });
    for (host_key, info) in hosts {
        let host: &str = host_key.as_str();
        let is_direct = info.chains.contains("direct");
        let hit_final = info.rules.contains("final");
        let base = base_domain(host);
        let base = if base.is_empty() {
            host.to_string()
        } else {
            base
        };

        // 国内 AI / 研发服务误走代理
        if !is_direct && domain_in_set(host, KNOWN_CN_AI) {
            push_suggestion(
                &mut suggestions,
                &mut seen_targets,
                &existing,
                &base,
                "direct",
                "国内 AI/研发服务当前在走代理，建议直连降低延迟并节省节点流量",
                "high",
                Some(info),
                "heuristic",
            );
            continue;
        }

        // 海外 AI 域名未进 AI 策略组
        if ai_group && domain_in_set(host, KNOWN_OVERSEAS_AI) && !domain_in_set(host, &existing.ai)
        {
            push_suggestion(
                &mut suggestions,
                &mut seen_targets,
                &existing,
                &base,
                "ai",
                "海外 AI 服务建议归入独立 AI 策略组，可绑定纯净节点防止风控/403",
                "high",
                Some(info),
                "heuristic",
            );
            continue;
        }

        // Apple / iCloud CDN 还在走代理（说明未启用 apple_cn_direct 或尚未重启）
        if !is_direct
            && domain_in_set(host, APPLE_CN_DIRECT_DOMAINS)
            && !domain_in_set(host, APPLE_PROXY_EXCLUSIONS)
        {
            push_suggestion(
                &mut suggestions,
                &mut seen_targets,
                &existing,
                &base,
                "direct",
                "Apple / iCloud 国内 CDN 服务被远程 DNS 拉去海外，建议直连（或重启内核启用 apple_cn_direct）",
                "high",
                Some(info),
                "heuristic",
            );
            continue;
        }

        // 国内 TLD / 云厂商后缀落入 final -> proxy
        if !is_direct
            && hit_final
            && KNOWN_CN_SUFFIXES
                .iter()
                .any(|s| host == s.trim_start_matches('.') || host.ends_with(s))
        {
            push_suggestion(
                &mut suggestions,
                &mut seen_targets,
                &existing,
                &base,
                "direct",
                "国内域名/云服务未命中 geosite-cn 而落入默认代理，建议加入直连",
                "high",
                Some(info),
                "heuristic",
            );
            continue;
        }

        // 已命中 geoip-cn 直连，但域名不在 geosite-cn，意味着每次 DNS 都要绕美解析
        if is_direct && info.rules.iter().any(|r| r.contains("geoip-cn")) {
            push_suggestion(
                &mut suggestions,
                &mut seen_targets,
                &existing,
                &base,
                "direct",
                "目标 IP 位于国内（命中 geoip-cn），但域名未在 geosite-cn 中，加入直连名单可避免 DNS 绕美解析（省 400ms+）",
                "medium",
                Some(info),
                "heuristic",
            );
            continue;
        }

        // 高频未分类 final 域名提醒用户确认
        if !is_direct && hit_final && info.count >= 4 {
            let action = if domain_in_set(host, KNOWN_OVERSEAS_DEV) {
                "proxy"
            } else {
                "direct"
            };
            let reason = format!(
                "高频访问域名（当前 {} 条连接落入默认 final），建议显式归类以稳定 DNS 与分流",
                info.count
            );
            push_suggestion(
                &mut suggestions,
                &mut seen_targets,
                &existing,
                &base,
                action,
                &reason,
                "low",
                Some(info),
                "heuristic",
            );
        }
    }

    // 2. 扫描内核日志里的 DNS/连接失败域名
    static LOG_DOMAIN_RE: OnceLock<Regex> = OnceLock::new();
    let re = LOG_DOMAIN_RE.get_or_init(|| {
        Regex::new(r"(?i)exchange failed for\s+([a-z0-9.-]+\.[a-z]{2,})").unwrap()
    });
    for err in log_groups {
        if err.noise {
            continue;
        }
        if let Some(caps) = re.captures(&err.signature) {
            if let Some(m) = caps.get(1) {
                let dom = base_domain(m.as_str());
                if !dom.is_empty() && !domain_in_set(&dom, &existing.proxy) {
                    push_suggestion(
                        &mut suggestions,
                        &mut seen_targets,
                        &existing,
                        &dom,
                        "proxy",
                        "近期内核日志出现该域名 DNS 解析失败，建议加入代理名单走远程 DoH",
                        "medium",
                        None,
                        "heuristic",
                    );
                }
            }
        }
    }

    let mut diagnostics: Vec<String> = Vec::new();
    if node_loop_count > 0 {
        diagnostics.push(format!(
            "检测到 {node_loop_count} 条发往节点服务器 IP 的连接正在被主代理套娃转发，建议重启内核启用节点自绕过规则"
        ));
    }
    let total = conns.len();
    if total > 0 && (final_count as f64) / (total.max(1) as f64) >= 0.5 {
        diagnostics.push(format!(
            "当前 {final_count}/{total} 条活动连接落入兜底 final，建议更新规则集或将高频国内/CDN 域名加入直连"
        ));
    }
    if matches!(c.get("block_quic"), Some(Value::Bool(false))) {
        let udp443 = conns
            .iter()
            .filter(|x| {
                let md = x.get("metadata");
                let is_udp = md
                    .and_then(|m| m.get("network"))
                    .and_then(|v| v.as_str())
                    == Some("udp");
                let port = md.and_then(|m| m.get("destinationPort"));
                let is_443 = port.and_then(|p| p.as_str()) == Some("443")
                    || port.and_then(|p| p.as_i64()) == Some(443);
                is_udp && is_443
            })
            .count();
        if udp443 >= 3 {
            diagnostics.push(format!(
                "检测到 {udp443} 条 UDP:443（QUIC）连接走代理，在 Hysteria2 下易触发双重拥塞控制，建议开启 block_quic"
            ));
        }
    }

    if suggestions.len() > 20 {
        suggestions.truncate(20);
    }

    AdviseReport {
        ok: true,
        used_llm: false,
        total_connections: conns.len() as u64,
        final_connections: final_count,
        diagnostics,
        suggestions,
        llm_error: None,
    }
}

/// 执行 `proxyctl advise`。
pub fn cmd_advise(paths: &Paths, args: &AdviseArgs) -> i32 {
    let cfg = match load_cfg(paths, true) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("✘ {e}");
            return 1;
        }
    };
    let conns = collect_live_connections(paths);
    let log_groups = log_errors(paths, 4000, 60);
    let mut report = analyze_suggestions(&cfg, &conns, &log_groups);

    if args.llm {
        let eff = effective_ai_cfg(&cfg);
        if eff.configured {
            // 严格脱敏：只发域名、命中规则、计数、报错摘要，绝不发节点凭据
            let mut host_summary: Vec<Value> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            for conn in conns.iter().take(60) {
                let md = conn.get("metadata");
                let h = md
                    .and_then(|m| m.get("host"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_lowercase();
                if h.is_empty() || seen.contains(&h) || is_ip(&h) {
                    continue;
                }
                seen.insert(h.clone());
                let chain = conn
                    .get("chains")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                host_summary.push(json!({
                    "host": h,
                    "rule": conn.get("rule").and_then(|v| v.as_str()).unwrap_or(""),
                    "chain": chain,
                }));
            }
            let sys_p = "你是网络代理分流专家。基于给定的连接摘要，找出最值得调整的域名分流规则。严格只返回 JSON 对象：{\"suggestions\":[{\"domain\":\"example.com\",\"action\":\"direct|proxy|ai\",\"reason\":\"简短中文理由\",\"confidence\":\"high|medium\"}]}。不要重复已有建议，最多 6 条。";
            let c = cfg.get("client").cloned().unwrap_or_else(|| json!({}));
            let user_payload = json!({
                "connections": host_summary.iter().take(40).cloned().collect::<Vec<_>>(),
                "existing_direct": c.get("direct_domains").cloned().unwrap_or_else(|| json!([])),
                "existing_proxy": c.get("proxy_domains").cloned().unwrap_or_else(|| json!([])),
                "existing_ai": c.get("ai_domains").cloned().unwrap_or_else(|| json!([])),
            });
            let user_p =
                serde_json::to_string(&user_payload).unwrap_or_else(|_| "{}".to_string());
            let proxy_port = if running_pid(paths, &SystemRunner).is_some() {
                Some(eff_port(paths, &cfg))
            } else {
                None
            };
            match call_llm(&eff, sys_p, &user_p, 35, proxy_port) {
                Ok(txt) => {
                    if let Some(parsed) = extract_json_block(&txt) {
                        if let Some(arr) = parsed.get("suggestions").and_then(|v| v.as_array()) {
                            report.used_llm = true;
                            let mut existing_ids: HashSet<String> =
                                report.suggestions.iter().map(|s| s.id.clone()).collect();
                            for item in arr {
                                let dom = norm_domain(
                                    item.get("domain")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or(""),
                                );
                                let act = item
                                    .get("action")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_lowercase();
                                if dom.is_empty()
                                    || !matches!(act.as_str(), "direct" | "proxy" | "ai")
                                {
                                    continue;
                                }
                                let id = format!("{act}:{dom}");
                                if existing_ids.contains(&id) {
                                    continue;
                                }
                                let reason = item
                                    .get("reason")
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("LLM 分流建议")
                                    .to_string();
                                let confidence = item
                                    .get("confidence")
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("medium")
                                    .to_string();
                                report.suggestions.push(AdviseSuggestion {
                                    id: id.clone(),
                                    domain: dom,
                                    recommended_action: act,
                                    reason,
                                    confidence,
                                    current_rule: "llm".to_string(),
                                    current_chain: String::new(),
                                    count: 0,
                                    bytes: 0,
                                    source: "llm".to_string(),
                                });
                                existing_ids.insert(id);
                            }
                        }
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    if !msg.is_empty() {
                        report.llm_error = Some(msg);
                    }
                }
            }
        }
    }

    if args.json {
        println!(
            "{}",
            serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string())
        );
        return 0;
    }

    println!(
        "\n智能分流顾问（活动连接 {} 条，兜底 final {} 条）",
        report.total_connections, report.final_connections
    );
    for d in &report.diagnostics {
        println!("! {d}");
    }
    if report.suggestions.is_empty() {
        println!("✔ 当前连接分流状态良好，暂无待优化建议");
        return 0;
    }
    for s in &report.suggestions {
        let label = match s.recommended_action.as_str() {
            "direct" => "建议直连",
            "proxy" => "建议代理",
            "ai" => "建议归入 AI 组",
            other => other,
        };
        println!(
            "  [{:<6}] {}  {}  — {}",
            s.confidence, label, s.domain, s.reason
        );
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_cfg() -> Value {
        json!({
            "client": {
                "direct_domains": [],
                "proxy_domains": [],
                "ai_domains": [],
                "ai_group": true,
                "block_quic": true
            },
            "nodes": [{"name": "n1", "server": "203.0.113.10"}]
        })
    }

    fn conn(host: &str, ip: &str, rule: &str, chains: &[&str]) -> Value {
        json!({
            "metadata": {
                "host": host,
                "destinationIP": ip,
                "destinationPort": "443",
                "network": "tcp"
            },
            "rule": rule,
            "chains": chains,
            "upload": 100,
            "download": 200
        })
    }

    #[test]
    fn base_domain_and_domain_in_set() {
        assert_eq!(base_domain("a.b.example.com"), "example.com");
        assert_eq!(base_domain("foo.com.cn"), "foo.com.cn");
        assert_eq!(base_domain("a.b.foo.com.cn"), "foo.com.cn");
        assert_eq!(base_domain("api.openai.com"), "openai.com");
        assert_eq!(base_domain("a.googleapis.com"), "a.googleapis.com");
        assert_eq!(base_domain("203.0.113.10"), "");
        assert_eq!(base_domain(""), "");

        assert!(domain_in_set("api.openai.com", &["openai.com"]));
        assert!(domain_in_set("openai.com", &["openai.com"]));
        assert!(!domain_in_set("notopenai.com", &["openai.com"]));
        let owned: HashSet<String> = ["t3.codes".to_string()].into_iter().collect();
        assert!(domain_in_set("relay.t3.codes", &owned));
    }

    #[test]
    fn suggest_direct_for_cn_ai_domain_over_proxy() {
        let cfg = base_cfg();
        let conns = vec![conn(
            "workbuddy.ai",
            "203.0.113.50",
            "rule_set=geosite-gfw",
            &["proxy"],
        )];
        let report = analyze_suggestions(&cfg, &conns, &[]);
        let sug = report
            .suggestions
            .iter()
            .find(|s| s.domain == "workbuddy.ai")
            .expect("应给出国内 AI 域名直连建议");
        assert_eq!(sug.id, "direct:workbuddy.ai");
        assert_eq!(sug.recommended_action, "direct");
        assert_eq!(sug.confidence, "high");
        assert_eq!(sug.source, "heuristic");
        assert_eq!(sug.count, 1);
        assert_eq!(sug.bytes, 300);
        assert_eq!(sug.current_chain, "proxy");
    }

    #[test]
    fn suggest_ai_group_for_overseas_ai_domain() {
        let cfg = base_cfg();
        let conns = vec![conn(
            "relay.t3.codes",
            "203.0.113.51",
            "rule_set=geosite-gfw",
            &["proxy"],
        )];
        let report = analyze_suggestions(&cfg, &conns, &[]);
        let sug = report
            .suggestions
            .iter()
            .find(|s| s.domain == "t3.codes")
            .expect("应给出海外 AI 域名归入 AI 组建议");
        assert_eq!(sug.id, "ai:t3.codes");
        assert_eq!(sug.recommended_action, "ai");
        assert_eq!(sug.confidence, "high");
    }

    #[test]
    fn suggest_direct_for_geoip_cn_dns_detour() {
        let cfg = base_cfg();
        let conns = vec![conn(
            "crm.lhhyt.com",
            "203.0.113.52",
            "rule_set=geoip-cn",
            &["direct"],
        )];
        let report = analyze_suggestions(&cfg, &conns, &[]);
        let sug = report
            .suggestions
            .iter()
            .find(|s| s.domain == "lhhyt.com")
            .expect("应给出 geoip-cn 域名直连建议");
        assert_eq!(sug.id, "direct:lhhyt.com");
        assert_eq!(sug.recommended_action, "direct");
        assert_eq!(sug.confidence, "medium");
        assert!(sug.reason.contains("geoip-cn"));
    }

    #[test]
    fn diagnose_node_ip_nesting() {
        let cfg = base_cfg();
        let conns = vec![json!({
            "metadata": {"host": "", "destinationIP": "203.0.113.10", "destinationPort": "20000", "network": "tcp"},
            "rule": "final",
            "chains": ["proxy"],
            "upload": 0,
            "download": 0
        })];
        let report = analyze_suggestions(&cfg, &conns, &[]);
        assert!(
            report.diagnostics.iter().any(|d| d.contains("套娃")),
            "应产生节点 IP 套娃诊断，实际：{:?}",
            report.diagnostics
        );
        assert_eq!(report.total_connections, 1);
        assert_eq!(report.final_connections, 1);
    }

    #[test]
    fn skip_existing_direct_and_scan_log_errors() {
        let mut cfg = base_cfg();
        cfg["client"]["direct_domains"] = json!(["workbuddy.ai"]);
        let conns = vec![conn(
            "workbuddy.ai",
            "203.0.113.50",
            "rule_set=geosite-gfw",
            &["proxy"],
        )];
        let log_groups = vec![LogError {
            count: 2,
            signature: "dns: exchange failed for api.blocked.example: context deadline exceeded"
                .to_string(),
            noise: false,
        }];
        let report = analyze_suggestions(&cfg, &conns, &log_groups);
        assert!(!report.suggestions.iter().any(|s| s.domain == "workbuddy.ai"));
        assert!(report
            .suggestions
            .iter()
            .any(|s| s.domain == "blocked.example" && s.recommended_action == "proxy"));
    }

    #[test]
    fn report_serializes_expected_fields() {
        let report = AdviseReport {
            ok: true,
            used_llm: false,
            total_connections: 0,
            final_connections: 0,
            diagnostics: vec![],
            suggestions: vec![],
            llm_error: None,
        };
        let v = serde_json::to_value(&report).unwrap();
        assert_eq!(v["ok"], true);
        assert!(v.get("llm_error").is_none());
        assert!(v["suggestions"].as_array().unwrap().is_empty());
    }
}
