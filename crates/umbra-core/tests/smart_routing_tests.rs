mod common;

use common::{fake_core, fresh, seed_srss};
use umbra_core::log_parse::{log_errors, log_is_noise, log_known, log_signature, trim_log};
use umbra_core::render::{
    render_config, write_rule_files, RS_AI, RS_DIRECT, RS_DIRECT_PROC, RS_PROXY, RS_PROXY_PROC,
};
use umbra_core::routing::{
    apply_domain_change, apply_process_change, explain_domain, norm_domain, norm_process,
    ProcessAction,
};
use umbra_core::Paths;
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::MetadataExt;

#[test]
fn render_config_emits_full_outbounds_groups_dns_and_rules() {
    let env = fresh();
    seed_srss(
        &env.paths,
        &[
            "geosite-private",
            "geosite-gfw",
            "geosite-cn",
            "geoip-cn",
            "geosite-category-ads-all",
        ],
    );
    let mut cfg = env.cfg.clone();
    cfg["client"]["direct_processes"] = json!(["/Applications/WeChat.app/Contents/MacOS/WeChat"]);
    cfg["client"]["proxy_processes"] = json!(["Cursor"]);

    let conf = render_config(&env.paths, &cfg).expect("render_config");

    // log / inbounds
    assert_eq!(conf["log"]["level"], "warn");
    assert_eq!(conf["log"]["timestamp"], true);
    let inbounds = conf["inbounds"].as_array().unwrap();
    assert_eq!(inbounds.len(), 1);
    assert_eq!(inbounds[0]["type"], "mixed");
    assert_eq!(inbounds[0]["listen"], "127.0.0.1");
    assert_eq!(inbounds[0]["listen_port"], 10808);

    // outbounds：proxy selector / auto urltest / ai selector / 节点 / direct
    let outbounds = conf["outbounds"].as_array().unwrap();
    let by_tag = |tag: &str| -> &Value {
        outbounds
            .iter()
            .find(|o| o["tag"] == tag)
            .unwrap_or_else(|| panic!("missing outbound {tag}"))
    };
    let proxy = by_tag("proxy");
    assert_eq!(proxy["type"], "selector");
    assert_eq!(
        proxy["outbounds"],
        json!(["auto", "sample-hy2", "sample-ss"])
    );
    assert_eq!(proxy["default"], "sample-hy2");
    let auto = by_tag("auto");
    assert_eq!(auto["type"], "urltest");
    assert_eq!(auto["outbounds"], json!(["sample-hy2", "sample-ss"]));
    assert_eq!(auto["url"], "https://www.gstatic.com/generate_204");
    let ai = by_tag("ai");
    assert_eq!(ai["type"], "selector");
    assert_eq!(
        ai["outbounds"],
        json!(["proxy", "auto", "sample-hy2", "sample-ss"])
    );
    assert_eq!(ai["default"], "proxy");
    let hy2 = by_tag("sample-hy2");
    assert_eq!(hy2["type"], common::HY2_TYPE);
    assert_eq!(hy2["server"], "203.0.113.10");
    assert_eq!(hy2["server_port"], 20000);
    let ss = by_tag("sample-ss");
    assert_eq!(ss["type"], "shadowsocks");
    assert_eq!(ss["server"], "203.0.113.11");
    assert_eq!(ss["server_port"], 8388);
    assert_eq!(by_tag("direct")["type"], "direct");

    // dns：servers + rules
    let dns = &conf["dns"];
    assert_eq!(dns["final"], "remote");
    assert_eq!(dns["independent_cache"], true);
    let servers = dns["servers"].as_array().unwrap();
    let server_tags: Vec<&str> = servers
        .iter()
        .map(|s| s["tag"].as_str().unwrap())
        .collect();
    assert_eq!(server_tags, vec!["bootstrap", "remote", "direct", "hosts"]);
    let server = |tag: &str| -> &Value {
        servers
            .iter()
            .find(|s| s["tag"] == tag)
            .unwrap_or_else(|| panic!("missing dns server {tag}"))
    };
    assert_eq!(server("bootstrap")["server"], "doh.pub");
    let remote = server("remote");
    assert_eq!(remote["type"], "https");
    assert_eq!(remote["server"], "cloudflare-dns.com");
    assert_eq!(remote["detour"], "proxy");
    let direct = server("direct");
    assert_eq!(direct["server"], "dns.alidns.com");
    assert!(direct.get("detour").is_none());
    assert_eq!(server("hosts")["type"], "hosts");

    let dns_rules = dns["rules"].as_array().unwrap();
    assert!(dns_rules
        .iter()
        .any(|r| r["server"] == "hosts" && r["ip_accept_any"] == true));
    assert!(dns_rules
        .iter()
        .any(|r| r["clash_mode"] == "Direct" && r["server"] == "direct"));
    assert!(dns_rules
        .iter()
        .any(|r| r["clash_mode"] == "Global" && r["server"] == "remote"));
    assert!(dns_rules
        .iter()
        .any(|r| r["rule_set"] == json!([RS_PROXY]) && r["server"] == "remote"));
    assert!(dns_rules
        .iter()
        .any(|r| r["rule_set"] == json!([RS_DIRECT]) && r["server"] == "direct"));
    assert!(dns_rules
        .iter()
        .any(|r| r["rule_set"] == json!([RS_AI]) && r["server"] == "remote"));
    let has_domain = |r: &Value, d: &str| -> bool {
        r["domain"]
            .as_array()
            .map(|a| a.contains(&json!(d)))
            .unwrap_or(false)
    };
    let dns_excl = dns_rules
        .iter()
        .position(|r| has_domain(r, "mask.icloud.com"))
        .expect("dns apple exclusion");
    let dns_apple = dns_rules
        .iter()
        .position(|r| has_domain(r, "icloud.com"))
        .expect("dns apple direct");
    assert!(dns_excl < dns_apple);
    assert_eq!(dns_rules[dns_excl]["server"], "remote");
    assert_eq!(dns_rules[dns_apple]["server"], "direct");

    // route：rule_set 定义 + rules 顺序
    let route = &conf["route"];
    assert_eq!(route["final"], "proxy");
    assert_eq!(
        route["default_domain_resolver"],
        json!({"server": "direct"})
    );
    let rs_tags: Vec<&str> = route["rule_set"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["tag"].as_str().unwrap())
        .collect();
    for tag in [
        "geosite-private",
        "geosite-gfw",
        "geosite-cn",
        "geoip-cn",
        "geosite-category-ads-all",
        RS_PROXY,
        RS_DIRECT,
        RS_AI,
        RS_PROXY_PROC,
        RS_DIRECT_PROC,
    ] {
        assert!(rs_tags.contains(&tag), "missing rule_set {tag}");
    }

    let rules = route["rules"].as_array().unwrap();
    assert_eq!(rules[0], json!({"action": "sniff"}));
    assert!(rules
        .iter()
        .any(|r| r["protocol"] == json!(["dns"]) && r["action"] == "hijack-dns"));
    assert!(rules
        .iter()
        .any(|r| r["outbound"] == "direct" && r["ip_is_private"] == true));
    assert!(rules
        .iter()
        .any(|r| r["outbound"] == "direct" && r["ip_cidr"] == json!(["203.0.113.10/32", "203.0.113.11/32"])));
    assert!(rules
        .iter()
        .any(|r| r["rule_set"] == json!([RS_PROXY]) && r["outbound"] == "proxy"));
    assert!(rules
        .iter()
        .any(|r| r["rule_set"] == json!([RS_DIRECT]) && r["outbound"] == "direct"));
    assert!(rules
        .iter()
        .any(|r| r["rule_set"] == json!([RS_AI]) && r["outbound"] == "ai"));
    assert!(rules
        .iter()
        .any(|r| r["rule_set"] == json!([RS_PROXY_PROC]) && r["outbound"] == "proxy"));
    assert!(rules
        .iter()
        .any(|r| r["rule_set"] == json!([RS_DIRECT_PROC]) && r["outbound"] == "direct"));
    assert!(rules
        .iter()
        .any(|r| r["rule_set"] == json!(["geosite-category-ads-all"]) && r["action"] == "reject"));
    assert!(rules
        .iter()
        .any(|r| r["outbound"] == "direct" && r["rule_set"] == json!(["geosite-private"])));

    // 显式直连名单在广告拦截 reject 之前（STUN/IPv6 安全拦截优先于一切分流）
    let direct_i = rules
        .iter()
        .position(|r| r["rule_set"] == json!([RS_DIRECT]))
        .unwrap();
    let reject_i = rules
        .iter()
        .position(|r| r["action"] == "reject" && r.get("rule_set").is_some())
        .unwrap();
    assert!(direct_i < reject_i);

    // Apple 排除规则在 Apple CN 直连之前
    let gfw_i = rules
        .iter()
        .position(|r| r["rule_set"] == json!(["geosite-gfw"]))
        .unwrap();
    let excl_i = rules
        .iter()
        .position(|r| has_domain(r, "mask.icloud.com") && r["outbound"] == "proxy")
        .expect("route apple exclusion");
    let apple_i = rules
        .iter()
        .position(|r| has_domain(r, "icloud.com") && r["outbound"] == "direct")
        .expect("route apple direct");
    assert!(gfw_i < excl_i && excl_i < apple_i);

    // geosite-cn < mixed resolve < geoip-cn
    let cn_i = rules
        .iter()
        .position(|r| r["rule_set"] == json!(["geosite-cn"]))
        .unwrap();
    let resolve_i = rules
        .iter()
        .position(|r| r["action"] == "resolve" && r["inbound"] == json!(["mixed"]))
        .expect("mixed resolve rule");
    let geoip_i = rules
        .iter()
        .position(|r| r["rule_set"] == json!(["geoip-cn"]))
        .unwrap();
    assert!(cn_i < resolve_i && resolve_i < geoip_i);

    // experimental
    assert_eq!(
        conf["experimental"]["clash_api"]["external_controller"],
        "127.0.0.1:10813"
    );
    let secret = conf["experimental"]["clash_api"]["secret"]
        .as_str()
        .expect("api secret");
    assert_eq!(secret.len(), 48);
    assert!(secret.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(conf["experimental"]["cache_file"]["enabled"], true);

    // 无节点 / 全部停用报错
    let mut empty = cfg.clone();
    empty["nodes"] = json!([]);
    assert!(render_config(&env.paths, &empty)
        .unwrap_err()
        .to_string()
        .contains("没有节点"));
    let mut disabled = cfg.clone();
    disabled["nodes"][0]["disabled"] = json!(true);
    disabled["nodes"][1]["disabled"] = json!(true);
    assert!(render_config(&env.paths, &disabled)
        .unwrap_err()
        .to_string()
        .contains("停用"));
}

#[test]
fn norm_domain_and_norm_process_sanitize_inputs() {
    assert_eq!(
        norm_domain("  HTTPS://Example.COM:443/path?q=1  "),
        "example.com"
    );
    assert_eq!(norm_domain(".foo.bar."), "foo.bar");
    assert_eq!(norm_domain("user@host.tld"), "host.tld");
    assert_eq!(norm_domain("https://api.openai.com/v1/chat"), "api.openai.com");
    assert_eq!(norm_domain("sub.domain.com:8443"), "sub.domain.com");
    assert_eq!(norm_domain("*.example.com"), "");
    assert_eq!(norm_domain("bad domain.com"), "");
    assert_eq!(norm_domain("2001:db8::1"), "");

    assert_eq!(
        norm_process("  /Applications/WeChat.app/Contents/MacOS/WeChat  "),
        "WeChat"
    );
    assert_eq!(norm_process(r"C:\Program Files\App\app.exe"), "app.exe");
    assert_eq!(norm_process("   "), "");
    assert_eq!(norm_process("a\u{7}b"), "");
}

#[test]
fn apply_domain_change_allow_deny_ai_and_mutual_exclusion() {
    let env = fresh();
    let mut cfg = env.cfg.clone();

    // allow -> proxy_domains
    let changed = apply_domain_change(&mut cfg, &["example.com".to_string()], true, None);
    assert_eq!(changed, vec!["example.com"]);
    assert!(cfg["client"]["proxy_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("example.com")));
    assert!(!cfg["client"]["direct_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("example.com")));

    // 重复 allow 不产生重复项
    assert!(apply_domain_change(&mut cfg, &["example.com".to_string()], true, None).is_empty());
    assert_eq!(
        cfg["client"]["proxy_domains"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| **d == json!("example.com"))
            .count(),
        1
    );

    // deny -> direct_domains，并从 proxy_domains 移除
    let changed = apply_domain_change(&mut cfg, &["example.com".to_string()], false, None);
    assert_eq!(changed, vec!["example.com"]);
    assert!(cfg["client"]["direct_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("example.com")));
    assert!(!cfg["client"]["proxy_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("example.com")));

    // allow --ai：从 direct 移到 ai_domains
    let changed = apply_domain_change(&mut cfg, &["z.ai".to_string()], true, Some("ai_domains"));
    assert_eq!(changed, vec!["z.ai"]);
    assert!(cfg["client"]["ai_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("z.ai")));
    assert!(!cfg["client"]["direct_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("z.ai")));
    assert!(!cfg["client"]["proxy_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("z.ai")));

    // allow --ai 会互斥清理 proxy_domains
    apply_domain_change(&mut cfg, &["gstatic.com".to_string()], true, Some("ai_domains"));
    assert!(cfg["client"]["ai_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("gstatic.com")));
    assert!(!cfg["client"]["proxy_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("gstatic.com")));

    // deny 会互斥清理 ai_domains
    let changed = apply_domain_change(&mut cfg, &["gstatic.com".to_string()], false, None);
    assert_eq!(changed, vec!["gstatic.com"]);
    assert!(cfg["client"]["direct_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("gstatic.com")));
    assert!(!cfg["client"]["ai_domains"]
        .as_array()
        .unwrap()
        .contains(&json!("gstatic.com")));

    // 空列表是 no-op
    let before = cfg.clone();
    assert!(apply_domain_change(&mut cfg, &[], true, None).is_empty());
    assert_eq!(cfg, before);
}

#[test]
fn apply_process_change_normalizes_paths_and_manages_lists() {
    let env = fresh();
    let mut cfg = env.cfg.clone();

    // allow 路径归一化为进程名
    let out = apply_process_change(
        &mut cfg,
        &["/Applications/Cursor.app/Contents/MacOS/Cursor".to_string()],
        ProcessAction::Allow,
        None,
    );
    assert_eq!(out.names, vec!["Cursor"]);
    assert_eq!(out.changed, vec!["Cursor"]);
    assert!(out.unchanged.is_empty());
    assert_eq!(cfg["client"]["proxy_processes"], json!(["Cursor"]));
    assert_eq!(cfg["client"]["direct_processes"], json!([]));

    // 重复 allow 归入 unchanged
    let out = apply_process_change(
        &mut cfg,
        &["Cursor".to_string()],
        ProcessAction::Allow,
        None,
    );
    assert!(out.changed.is_empty());
    assert_eq!(out.unchanged, vec!["Cursor"]);

    // deny 走 direct_processes 并互斥移除 proxy
    let out = apply_process_change(
        &mut cfg,
        &["Cursor".to_string()],
        ProcessAction::Deny,
        None,
    );
    assert_eq!(out.changed, vec!["Cursor"]);
    assert_eq!(cfg["client"]["proxy_processes"], json!([]));
    assert_eq!(cfg["client"]["direct_processes"], json!(["Cursor"]));

    // Windows 反斜杠路径同样归一化
    let out = apply_process_change(
        &mut cfg,
        &[r"C:\Apps\WeChat\WeChat.exe".to_string()],
        ProcessAction::Deny,
        None,
    );
    assert_eq!(out.names, vec!["WeChat.exe"]);
    assert_eq!(
        cfg["client"]["direct_processes"],
        json!(["Cursor", "WeChat.exe"])
    );

    // route rm：从两个名单都移除
    let out = apply_process_change(
        &mut cfg,
        &["Cursor".to_string()],
        ProcessAction::Remove,
        None,
    );
    assert_eq!(out.removed, vec!["Cursor"]);
    assert_eq!(cfg["client"]["direct_processes"], json!(["WeChat.exe"]));
    assert_eq!(cfg["client"]["proxy_processes"], json!([]));

    // route clear --kind proxy 只清 proxy_processes
    apply_process_change(
        &mut cfg,
        &["/usr/local/bin/git".to_string()],
        ProcessAction::Allow,
        None,
    );
    assert_eq!(cfg["client"]["proxy_processes"], json!(["git"]));
    let out = apply_process_change(&mut cfg, &[], ProcessAction::Clear, Some("proxy"));
    assert_eq!(out.removed, vec!["git"]);
    assert_eq!(cfg["client"]["proxy_processes"], json!([]));
    assert_eq!(
        cfg["client"]["direct_processes"],
        json!(["WeChat.exe"]),
        "clear --kind proxy 不误伤 direct_processes"
    );

    // route clear（全部）
    apply_process_change(
        &mut cfg,
        &["WeChat.exe".to_string()],
        ProcessAction::Allow,
        None,
    );
    let out = apply_process_change(&mut cfg, &[], ProcessAction::Clear, None);
    assert!(out.removed.contains(&"WeChat.exe".to_string()));
    assert_eq!(cfg["client"]["proxy_processes"], json!([]));
    assert_eq!(cfg["client"]["direct_processes"], json!([]));

    // 非法输入归一化为空，不写入
    let out = apply_process_change(
        &mut cfg,
        &["   ".to_string(), "bad\nname".to_string()],
        ProcessAction::Allow,
        None,
    );
    assert!(out.names.is_empty());
    assert!(out.changed.is_empty());
    assert_eq!(cfg["client"]["proxy_processes"], json!([]));
}

#[test]
fn explain_domain_normalizes_urls_and_classifies_dns_and_route() {
    let env = fresh();
    let mut cfg = env.cfg.clone();

    // 假内核：只回答 version 与 rule-set match，不触碰真实内核/网络
    let script = r#"#!/bin/sh
if [ "$1" = "version" ]; then
  echo "sing-box version 1.11.0"
  exit 0
fi
if [ "$1" = "rule-set" ] && [ "$2" = "match" ]; then
  path="$5"
  domain="$6"
  case "$path" in
    *pc-ai-domains.json)
      case "$domain" in
        openai.com|*.openai.com) echo "match rules."; exit 0;;
      esac;;
    *pc-direct-domains.json)
      case "$domain" in
        opencode.ai|*.opencode.ai) echo "match rules."; exit 0;;
      esac;;
    *pc-proxy-domains.json)
      case "$domain" in
        gstatic.com|*.gstatic.com) echo "match rules."; exit 0;;
      esac;;
  esac
fi
exit 1
"#;
    let core = fake_core(&env.paths, script);
    cfg["core"]["path"] = json!(core.to_string_lossy());
    write_rule_files(&env.paths, &cfg, false).expect("write rule files");

    let inputs: Vec<String> = vec![
        "https://api.openai.com/v1/chat".to_string(),
        "icloud.com".to_string(),
        "mask.icloud.com".to_string(),
    ];
    let out = explain_domain(&env.paths, &cfg, &inputs, true);
    assert!(out.ok);
    assert!(out.exit.contains("sample-hy2"));
    assert_eq!(out.results.len(), 3);
    let by_domain = |d: &str| -> &umbra_core::routing::ExplainEntry {
        out.results
            .iter()
            .find(|r| r.domain == d)
            .unwrap_or_else(|| panic!("missing result for {d}"))
    };

    // URL 归一化 + 远程 DNS + AI 分组
    let openai = by_domain("api.openai.com");
    assert!(openai.matched);
    assert_eq!(openai.dns_server, "remote");
    assert!(openai.dns_reason.contains("pc-ai-domains"));
    assert_eq!(openai.outbound, "ai");
    assert_eq!(openai.reason, "rule_set=pc-ai-domains");
    assert!(openai.verdict.contains("AI 分组"));
    assert!(openai.exit.contains("ai → proxy"));
    assert!(openai.resolved_ips.is_empty());

    // icloud.com 直连
    let icloud = by_domain("icloud.com");
    assert!(icloud.matched);
    assert_eq!(icloud.dns_server, "direct");
    assert!(icloud.dns_reason.contains("domain=icloud.com"));
    assert_eq!(icloud.outbound, "direct");
    assert_eq!(icloud.reason, "domain=icloud.com");
    assert!(icloud.verdict.contains("直连"));

    // mask.icloud.com 仍走代理与远程 DNS
    let mask = by_domain("mask.icloud.com");
    assert!(mask.matched);
    assert_eq!(mask.dns_server, "remote");
    assert!(mask.dns_reason.contains("domain=mask.icloud.com"));
    assert_eq!(mask.outbound, "proxy");
    assert_eq!(mask.reason, "domain=mask.icloud.com");
    assert!(mask.verdict.contains("走代理"));
}

#[test]
fn trim_log_truncates_in_place_and_preserves_inode() {
    let env = fresh();
    fs::create_dir_all(env.paths.runtime_dir()).unwrap();
    let log_path = env.paths.singbox_log();
    let mut body = String::new();
    for i in 0..400 {
        body.push_str(&format!("line {i:04} padding-padding-padding\n"));
    }
    fs::write(&log_path, &body).unwrap();
    let original_len = body.len() as u64;
    assert!(original_len > 2000);
    let ino_before = fs::metadata(&log_path).unwrap().ino();

    // dry_run 只计算，不改文件
    let dropped_dry = trim_log(&env.paths, Some(1000), None, true, true);
    assert!(dropped_dry > 0);
    assert_eq!(fs::metadata(&log_path).unwrap().len(), original_len);

    // 实际截断：原地截断，inode 不变
    let dropped = trim_log(&env.paths, Some(1000), None, true, false);
    assert!(dropped > 0);
    let meta = fs::metadata(&log_path).unwrap();
    assert_eq!(meta.ino(), ino_before, "原地截断应保留 inode");
    assert!(meta.len() < original_len);
    assert!(meta.len() <= 1200);
    let text = fs::read_to_string(&log_path).unwrap();
    assert!(text.contains("--- log trimmed"));
    assert!(text.ends_with("line 0399 padding-padding-padding\n"));
    assert!(!text.contains("line 0000"));

    // 未超限 / 上限为 0 / 文件不存在均返回 0
    assert_eq!(trim_log(&env.paths, Some(10_000), None, true, false), 0);
    assert_eq!(trim_log(&env.paths, Some(0), None, true, false), 0);
    let missing = Paths::new(env._dir.path().join("missing"));
    assert_eq!(trim_log(&missing, Some(100), None, true, false), 0);

    // cfg 中 log_max_mb=0 视为不限制
    let mut cfg = env.cfg.clone();
    cfg["client"]["log_max_mb"] = json!(0);
    assert_eq!(trim_log(&env.paths, None, Some(&cfg), true, false), 0);
}

#[test]
fn log_errors_aggregates_and_filters_noise() {
    let env = fresh();
    fs::create_dir_all(env.paths.runtime_dir()).unwrap();
    let log = env.paths.singbox_log();
    let lines = [
        "ERROR old error before up marker network is unreachable",
        "--- umbra up ---",
        "+0800 2026-12-20 16:00:00 ERROR [111] dial tcp 1.2.3.4:443: i/o timeout after 5s",
        "+0800 2026-12-20 16:00:01 ERROR [222] dial tcp 5.6.7.8:8443: i/o timeout after 10s",
        "+0800 2026-12-20 16:00:02 ERROR [333] dial tcp 9.9.9.9:80: i/o timeout after 1s",
        "+0800 2026-12-20 16:00:03 ERROR network is unreachable",
        "2026-12-20 16:00:05 INFO connection established",
        "+0800 2026-12-20 16:00:06 ERROR process dns packet: unpack request: bad question name: dns: buffer size too small",
        "+0800 2026-12-20 16:00:07 FATAL out of memory",
    ];
    fs::write(&log, lines.join("\n") + "\n").unwrap();

    // 签名归一化
    assert_eq!(
        log_signature(lines[2]),
        "dial tcp addr: i/o timeout after dur"
    );

    let errs = log_errors(&env.paths, 1000, 0);
    // 同类错误聚合计数 3，且排在最前
    let timeout = errs
        .iter()
        .find(|e| e.signature.contains("i/o timeout"))
        .expect("timeout group");
    assert_eq!(timeout.count, 3);
    assert!(!timeout.noise);
    assert_eq!(errs[0].signature, timeout.signature);
    assert_eq!(errs[0].count, 3);

    // 噪音标记
    let unreachable = errs
        .iter()
        .find(|e| e.signature.contains("network is unreachable"))
        .expect("unreachable noise group");
    assert!(unreachable.noise);
    assert_eq!(unreachable.count, 1);
    let unpack = errs
        .iter()
        .find(|e| e.signature.contains("unpack request"))
        .expect("dns noise group");
    assert!(unpack.noise);
    assert!(!log_known(&unpack.signature).is_empty());
    assert!(log_is_noise("Network is unreachable"));
    assert!(!log_is_noise("dial tcp addr: i/o timeout after dur"));

    // FATAL 也被计入；非报错行忽略；up 标记之前的错误忽略
    assert!(errs.iter().any(|e| e.signature.contains("out of memory")));
    assert!(!errs
        .iter()
        .any(|e| e.signature.contains("connection established")));
    assert!(!errs
        .iter()
        .any(|e| e.signature.contains("before up marker")));

    // recent_min 时间窗口过滤
    let fresh_line = format!(
        "+0800 {} ERROR fresh failure",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    fs::write(
        &log,
        format!(
            "+0800 2020-01-01 00:00:00 ERROR stale failure\n{fresh_line}\n"
        ),
    )
    .unwrap();
    let recent = log_errors(&env.paths, 100, 60);
    assert!(recent.iter().any(|e| e.signature == "fresh failure"));
    assert!(!recent.iter().any(|e| e.signature == "stale failure"));

    let all = log_errors(&env.paths, 100, 0);
    assert!(all.iter().any(|e| e.signature == "stale failure"));
    assert!(all.iter().any(|e| e.signature == "fresh failure"));
}

#[test]
fn leak_guards_apply_even_in_global_mode() {
    let env = fresh();
    let mut cfg = env.cfg.clone();
    cfg["client"]["tun"]["enabled"] = serde_json::json!(true);
    cfg["client"]["tun"]["block_ipv6"] = serde_json::json!(true);
    cfg["client"]["listen"] = serde_json::json!("0.0.0.0");
    let conf = render_config(&env.paths, &cfg).unwrap();

    assert_eq!(conf["inbounds"][0]["listen"], "127.0.0.1");
    assert!(conf["experimental"]["clash_api"]["external_controller"]
        .as_str()
        .unwrap()
        .starts_with("127.0.0.1:"));

    let mut loopback = cfg.clone();
    loopback["client"]["listen"] = serde_json::json!("::1");
    assert_eq!(
        render_config(&env.paths, &loopback).unwrap()["inbounds"][0]["listen"],
        "::1"
    );

    let mut lan_ip = cfg.clone();
    lan_ip["client"]["listen"] = serde_json::json!("192.168.1.10");
    assert_eq!(
        render_config(&env.paths, &lan_ip).unwrap()["inbounds"][0]["listen"],
        "127.0.0.1"
    );

    let mut allow_lan = cfg.clone();
    allow_lan["client"]["allow_lan"] = serde_json::json!(true);
    assert_eq!(
        render_config(&env.paths, &allow_lan).unwrap()["inbounds"][0]["listen"],
        "0.0.0.0"
    );

    let rules = conf["route"]["rules"].as_array().unwrap();
    let global_i = rules.iter().position(|r| r["clash_mode"] == "Global").unwrap();
    let v6_i = rules.iter().position(|r| r["ip_version"] == 6 && r["action"] == "reject").unwrap();
    let stun_i = rules.iter().position(|r| r["protocol"] == serde_json::json!(["stun"])).unwrap();
    assert!(v6_i < global_i, "ipv6 reject must precede Global");
    assert!(stun_i < global_i, "stun reject must precede Global");
    assert_eq!(rules[stun_i]["action"], "reject");

    let rendered = umbra_core::render::render_outbound(&json!({
        "name": "vless-test", "type": "vless", "server": "1.2.3.4", "port": 443, "uuid": "u"
    }))
    .unwrap();
    assert_eq!(rendered["tls"]["utls"]["enabled"], true);
    assert_eq!(rendered["tls"]["utls"]["fingerprint"], "chrome");
    let none_fp = umbra_core::render::render_outbound(&json!({
        "name": "vless-test2", "type": "vless", "server": "1.2.3.4", "port": 443, "uuid": "u", "fingerprint": "none"
    }))
    .unwrap();
    assert!(none_fp["tls"].get("utls").is_none());
}
