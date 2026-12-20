mod common;

use common::{fake_core, fresh, sample_fixture};
use proxyctl_core::config::{
    active_node, api_secret, core_path, core_version_tuple, default_cfg, eff_api_port,
    eff_api_port_with, eff_port, eff_port_with, enabled_nodes, is_ip, is_ipv6, load_cfg,
    node_by_name, or_default_string, overrides, pretty_json, raw_vec, save_cfg, try_load_cfg,
    truthy, truthy_default, tun_configured, tun_iface, validate_node, value_strings, value_to_i64,
    value_to_string, APPLE_CN_DIRECT_DOMAINS, APPLE_PROXY_EXCLUSIONS, DEFAULT_AI_DOMAINS,
};
use proxyctl_core::render::dynamic_rule_sets;
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn mode_of(p: &Path) -> u32 {
    fs::metadata(p).expect("metadata").permissions().mode() & 0o777
}

#[test]
fn default_cfg_has_expected_shape() {
    let cfg = default_cfg();
    assert_eq!(cfg["client"]["mixed_port"], 10808);
    assert_eq!(cfg["client"]["api_port"], 10813);
    assert_eq!(cfg["client"]["listen"], "127.0.0.1");
    assert_eq!(cfg["client"]["log_level"], "warn");
    assert_eq!(cfg["client"]["log_max_mb"], 8);
    assert_eq!(cfg["client"]["cn_direct"], true);
    assert_eq!(cfg["client"]["apple_cn_direct"], true);
    assert_eq!(cfg["client"]["ad_block"], true);
    assert_eq!(cfg["client"]["block_quic"], true);
    assert_eq!(cfg["client"]["auto_group"], true);
    assert_eq!(cfg["client"]["ai_group"], true);
    assert_eq!(cfg["client"]["ai_node"], "");
    assert_eq!(cfg["client"]["tun"]["enabled"], false);
    assert_eq!(cfg["client"]["tun"]["dns_addr"], "172.19.0.2");
    assert_eq!(cfg["client"]["tun"]["block_ipv6"], true);
    assert_eq!(cfg["active"], "");
    assert_eq!(cfg["nodes"], json!([]));
    assert_eq!(cfg["core"]["path"], "bin/sing-box");
    assert_eq!(
        cfg["client"]["ai_domains"].as_array().unwrap().len(),
        DEFAULT_AI_DOMAINS.len()
    );
    assert!(DEFAULT_AI_DOMAINS.contains(&"openai.com"));
    assert!(APPLE_PROXY_EXCLUSIONS.contains(&"mask.icloud.com"));
    assert!(APPLE_CN_DIRECT_DOMAINS.contains(&"icloud.com"));
}

#[test]
fn truthy_matches_python_semantics() {
    assert!(!truthy(None));
    assert!(!truthy(Some(&Value::Null)));
    assert!(!truthy(Some(&json!(false))));
    assert!(!truthy(Some(&json!(0))));
    assert!(!truthy(Some(&json!(0.0))));
    assert!(!truthy(Some(&json!(""))));
    assert!(!truthy(Some(&json!([]))));
    assert!(!truthy(Some(&json!({}))));
    assert!(truthy(Some(&json!(true))));
    assert!(truthy(Some(&json!(1))));
    assert!(truthy(Some(&json!(-2.5))));
    assert!(truthy(Some(&json!("x"))));
    assert!(truthy(Some(&json!(["x"]))));
    assert!(truthy(Some(&json!({"a": 1}))));

    assert!(truthy_default(None, true));
    assert!(!truthy_default(None, false));
    // 键存在但值为 null 时按假值处理（不对齐 dict.get 的默认值）。
    assert!(!truthy_default(Some(&Value::Null), true));
    assert!(truthy_default(Some(&json!(1)), false));
}

#[test]
fn value_conversion_helpers() {
    assert_eq!(value_to_string(&json!("abc")), "abc");
    assert_eq!(value_to_string(&Value::Null), "None");
    assert_eq!(value_to_string(&json!(true)), "True");
    assert_eq!(value_to_string(&json!(false)), "False");
    assert_eq!(value_to_string(&json!(42)), "42");
    assert_eq!(value_to_string(&json!({"a": 1})), "{\"a\":1}");

    assert_eq!(or_default_string(Some(&json!("x")), "d"), "x");
    assert_eq!(or_default_string(Some(&json!("")), "d"), "d");
    assert_eq!(or_default_string(Some(&Value::Null), "d"), "d");
    assert_eq!(or_default_string(None, "d"), "d");

    assert_eq!(value_to_i64(&json!(7)), Some(7));
    assert_eq!(value_to_i64(&json!(" 12 ")), Some(12));
    assert_eq!(value_to_i64(&json!(true)), Some(1));
    assert_eq!(value_to_i64(&json!(false)), Some(0));
    assert_eq!(value_to_i64(&json!("abc")), None);
    assert_eq!(value_to_i64(&Value::Null), None);

    assert_eq!(
        value_strings(Some(&json!(["a", 1, "b"]))),
        vec!["a".to_string(), "b".to_string()]
    );
    assert!(value_strings(None).is_empty());
    assert_eq!(raw_vec(Some(&json!([1, "x"]))).len(), 2);
    assert!(raw_vec(None).is_empty());
}

#[test]
fn pretty_json_uses_two_spaces_and_trailing_newline() {
    let s = pretty_json(&json!({"b": 1, "a": [1, 2]}));
    assert!(s.ends_with('\n'));
    assert!(s.contains("\n  \"a\""));
    assert!(s.contains("\n  \"b\""));
}

#[test]
fn load_cfg_missing_requires_create() {
    let env = fresh();
    let paths = proxyctl_core::Paths::new(env._dir.path().join("missing-root"));
    let err = load_cfg(&paths, false).unwrap_err().to_string();
    assert!(err.contains("配置文件不存在"));
    assert!(err.contains("proxyctl setup"));
    assert!(!paths.nodes_json().exists());

    let cfg = load_cfg(&paths, true).expect("create default cfg");
    assert_eq!(cfg, default_cfg());
    assert!(paths.nodes_json().exists());
    assert_eq!(mode_of(&paths.nodes_json()), 0o600);
    assert!(!paths.root.join("nodes.json.tmp").exists());
}

#[test]
fn load_cfg_merges_defaults_and_preserves_unknown_fields() {
    let env = fresh();
    let mut fixture = sample_fixture();
    fixture["custom_field"] = json!({"keep": true});
    fixture["client"]["mixed_port"] = json!(12000);
    fs::write(
        env.paths.nodes_json(),
        serde_json::to_string_pretty(&fixture).unwrap(),
    )
    .unwrap();

    let cfg = load_cfg(&env.paths, false).unwrap();
    assert_eq!(cfg["custom_field"]["keep"], true);
    assert_eq!(cfg["client"]["mixed_port"], 12000);
    // 缺失的默认字段被补齐。
    assert_eq!(cfg["client"]["api_port"], 10813);
    assert_eq!(cfg["client"]["log_max_mb"], 8);
    assert_eq!(cfg["client"]["ai"]["provider"], "openai");
    assert_eq!(cfg["client"]["ai_domains"].as_array().unwrap().len(), DEFAULT_AI_DOMAINS.len());
    // 显式提供的字段覆盖默认值。
    assert_eq!(cfg["client"]["proxy_domains"], json!(["googleapis.cn", "gstatic.com"]));
}

#[test]
fn load_cfg_recovers_from_bak() {
    let env = fresh();
    fs::write(env.paths.nodes_json(), "{ broken json").unwrap();
    let bak = env.paths.root.join("nodes.json.bak");
    let mut backup = sample_fixture();
    backup["recovered"] = json!(true);
    fs::write(&bak, serde_json::to_string_pretty(&backup).unwrap()).unwrap();

    let cfg = load_cfg(&env.paths, false).expect("recover from bak");
    assert_eq!(cfg["recovered"], true);
    assert!(!bak.exists(), "bak 应被 rename 回 nodes.json");
    let fixed: Value =
        serde_json::from_str(&fs::read_to_string(env.paths.nodes_json()).unwrap()).unwrap();
    assert_eq!(fixed["recovered"], true);
}

#[test]
fn load_cfg_corrupt_without_bak_is_loud() {
    let env = fresh();
    fs::write(env.paths.nodes_json(), "{ broken json").unwrap();
    let err = load_cfg(&env.paths, false).unwrap_err().to_string();
    assert!(err.contains("配置文件损坏"));
    assert!(err.contains("也没有可用的备份"));
    assert!(err.contains("节点凭据只在这个文件里"));
    // 绝不静默清空文件。
    assert_eq!(fs::read_to_string(env.paths.nodes_json()).unwrap(), "{ broken json");
}

#[test]
fn load_cfg_rejects_non_object() {
    let env = fresh();
    fs::write(env.paths.nodes_json(), "[1, 2, 3]").unwrap();
    let err = load_cfg(&env.paths, false).unwrap_err().to_string();
    assert!(err.contains("配置文件损坏"));
    assert!(err.contains("顶层不是 JSON 对象"));
}

#[test]
fn save_cfg_backs_up_old_content_with_0600() {
    let env = fresh();
    let old_text = fs::read_to_string(env.paths.nodes_json()).unwrap();
    let mut cfg = env.cfg.clone();
    cfg["client"]["mixed_port"] = json!(10900);
    save_cfg(&env.paths, &cfg).unwrap();

    assert_eq!(mode_of(&env.paths.nodes_json()), 0o600);
    assert_eq!(mode_of(&env.paths.root.join("nodes.json.bak")), 0o600);
    assert_eq!(
        fs::read_to_string(env.paths.root.join("nodes.json.bak")).unwrap(),
        old_text
    );
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(env.paths.nodes_json()).unwrap()).unwrap();
    assert_eq!(saved["client"]["mixed_port"], 10900);
    assert!(!env.paths.root.join("nodes.json.tmp").exists());
}

#[test]
fn try_load_cfg_returns_none_when_missing_or_corrupt() {
    let env = fresh();
    let paths = proxyctl_core::Paths::new(env._dir.path().join("none"));
    assert!(try_load_cfg(&paths).is_none());
    fs::write(env.paths.nodes_json(), "not json").unwrap();
    assert!(try_load_cfg(&env.paths).is_none());
    fs::write(
        env.paths.nodes_json(),
        serde_json::to_string(&sample_fixture()).unwrap(),
    )
    .unwrap();
    assert!(try_load_cfg(&env.paths).is_some());
}

#[test]
fn overrides_and_effective_ports() {
    let env = fresh();
    assert_eq!(eff_port(&env.paths, &env.cfg), 10808);
    assert_eq!(eff_api_port(&env.paths, &env.cfg), 10813);

    let ov_dir = env.paths.runtime_dir();
    fs::create_dir_all(&ov_dir).unwrap();
    fs::write(ov_dir.join("overrides.json"), r#"{"mixed_port": 10999, "api_port": "10901"}"#)
        .unwrap();
    assert_eq!(overrides(&env.paths)["mixed_port"], 10999);
    assert_eq!(eff_port(&env.paths, &env.cfg), 10999);
    assert_eq!(eff_api_port(&env.paths, &env.cfg), 10901);

    // overrides 非对象/损坏时忽略。
    fs::write(ov_dir.join("overrides.json"), "[1]").unwrap();
    assert_eq!(overrides(&env.paths), json!({}));
    fs::write(ov_dir.join("overrides.json"), "{bad").unwrap();
    assert_eq!(overrides(&env.paths), json!({}));

    // null 回退到 cfg；越界 clamp；非数字回退默认。
    assert_eq!(eff_port_with(&env.cfg, &json!({"mixed_port": null})), 10808);
    assert_eq!(eff_port_with(&env.cfg, &json!({"mixed_port": 70000})), 65535);
    assert_eq!(eff_port_with(&env.cfg, &json!({"mixed_port": "abc"})), 10808);
    let mut cfg = env.cfg.clone();
    cfg["client"]["mixed_port"] = json!(12000);
    assert_eq!(eff_port_with(&cfg, &json!({})), 12000);
    assert_eq!(eff_api_port_with(&cfg, &json!({"api_port": 13000})), 13000);
}

#[test]
fn node_lookup_and_active_selection() {
    let env = fresh();
    assert_eq!(node_by_name(&env.cfg, "sample-ss").unwrap()["server"], "203.0.113.11");
    assert!(node_by_name(&env.cfg, "nope").is_none());
    assert_eq!(active_node(&env.paths, &env.cfg).unwrap()["name"], "sample-hy2");

    let mut cfg = env.cfg.clone();
    cfg["active"] = json!("sample-ss");
    assert_eq!(active_node(&env.paths, &cfg).unwrap()["name"], "sample-ss");

    fs::create_dir_all(env.paths.runtime_dir()).unwrap();
    fs::write(
        env.paths.runtime_dir().join("overrides.json"),
        r#"{"active": "sample-hy2"}"#,
    )
    .unwrap();
    assert_eq!(active_node(&env.paths, &cfg).unwrap()["name"], "sample-hy2");

    // 找不到指定节点时回退第一个节点。
    cfg["active"] = json!("ghost");
    fs::remove_file(env.paths.runtime_dir().join("overrides.json")).unwrap();
    assert_eq!(active_node(&env.paths, &cfg).unwrap()["name"], "sample-hy2");
}

#[test]
fn enabled_nodes_filters_truthy_disabled() {
    let env = fresh();
    let mut cfg = env.cfg.clone();
    cfg["nodes"][0]["disabled"] = json!(false);
    cfg["nodes"][1]["disabled"] = json!(true);
    let names: Vec<String> = enabled_nodes(&cfg)
        .iter()
        .map(|n| n["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, vec!["sample-hy2".to_string()]);
    cfg["nodes"][1]["disabled"] = json!(0);
    assert_eq!(enabled_nodes(&cfg).len(), 2);
    cfg["nodes"] = json!("not-array");
    assert!(enabled_nodes(&cfg).is_empty());
}

#[test]
fn ip_helpers() {
    assert!(is_ip("127.0.0.1"));
    assert!(is_ip("203.0.113.10"));
    assert!(is_ip("2001:db8::1"));
    assert!(!is_ip("example.com"));
    assert!(!is_ip(""));
    assert!(is_ipv6("2001:db8::1"));
    assert!(!is_ipv6("203.0.113.10"));
    assert!(!is_ipv6("example.com"));
}

#[test]
fn validate_node_matches_reference_rules() {
    assert!(validate_node(&json!({
        "name": "a", "type": "vless", "server": "1.2.3.4", "port": 443, "uuid": "u"
    }))
    .is_empty());
    assert!(validate_node(&json!({
        "name": "a", "type": "shadowsocks", "server": "1.2.3.4", "port": 8388, "password": "p"
    }))
    .is_empty());
    assert!(validate_node(&json!({
        "name": "a", "type": "ss", "server": "1.2.3.4", "port": 8388, "password": "p"
    }))
    .is_empty());
    assert!(validate_node(&json!({
        "name": "a", "type": "trojan", "server": "1.2.3.4", "port": 443, "password": "p"
    }))
    .is_empty());
    assert!(validate_node(&json!({
        "name": "a", "type": "vmess", "server": "1.2.3.4", "port": 443, "uuid": "u"
    }))
    .is_empty());
    assert!(validate_node(&json!({
        "name": "a", "type": common::HY2_TYPE, "server": "1.2.3.4", "port": 443, "password": "p"
    }))
    .is_empty());
    // 未知类型只检查基础字段。
    assert!(validate_node(&json!({
        "name": "a", "type": "socks", "server": "1.2.3.4", "port": 1080
    }))
    .is_empty());

    let problems = validate_node(&json!({"type": "vless"}));
    assert_eq!(
        problems,
        vec![
            "缺少 name".to_string(),
            "缺少 server".to_string(),
            "缺少 port".to_string(),
            "vless 缺少 uuid".to_string()
        ]
    );
    assert_eq!(
        validate_node(&json!({"name": "n", "type": "trojan", "server": "s", "port": 1})),
        vec!["trojan 缺少 password".to_string()]
    );
    assert_eq!(
        validate_node(&json!({"name": "n", "type": "ss", "server": "s", "port": 1})),
        vec!["shadowsocks 缺少 password".to_string()]
    );
    assert_eq!(
        validate_node(&json!({"name": "n", "type": "vmess", "server": "s", "port": 1})),
        vec!["vmess 缺少 uuid".to_string()]
    );
    assert_eq!(
        validate_node(&json!({"name": "n", "type": common::HY2_TYPE, "server": "s", "port": 1})),
        vec![format!("{} 缺少 password", common::HY2_TYPE)]
    );
}

#[test]
fn api_secret_generates_persists_and_respects_create_flag() {
    let env = fresh();
    assert_eq!(api_secret(&env.paths, false).unwrap(), "");
    assert!(!env.paths.api_secret_file().exists());

    let generated = api_secret(&env.paths, true).unwrap();
    assert_eq!(generated.len(), 48);
    assert!(generated.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(mode_of(&env.paths.api_secret_file()), 0o600);

    // 已存在时直接复用，即使 create=false。
    assert_eq!(api_secret(&env.paths, false).unwrap(), generated);
    assert_eq!(api_secret(&env.paths, true).unwrap(), generated);

    // 空文件会被重新生成。
    fs::write(env.paths.api_secret_file(), "\n").unwrap();
    let regenerated = api_secret(&env.paths, true).unwrap();
    assert_eq!(regenerated.len(), 48);
    assert_ne!(regenerated, generated);
}

#[test]
fn core_path_and_tun_helpers() {
    let env = fresh();
    assert_eq!(core_path(&env.paths, &env.cfg), env.paths.root.join("bin/sing-box"));
    let mut cfg = env.cfg.clone();
    cfg["core"]["path"] = json!("/opt/sing-box");
    assert_eq!(core_path(&env.paths, &cfg), std::path::PathBuf::from("/opt/sing-box"));

    assert!(!tun_configured(&env.cfg));
    cfg = env.cfg.clone();
    cfg["client"]["tun"]["enabled"] = json!(true);
    assert!(tun_configured(&cfg));
    cfg["client"]["tun"]["enabled"] = json!("yes");
    assert!(tun_configured(&cfg));
    assert_eq!(tun_iface(), if cfg!(target_os = "macos") { "utun9" } else { "proxyctl-tun" });
}

#[test]
fn core_version_tuple_and_dynamic_rule_sets() {
    let env = fresh();
    assert_eq!(core_version_tuple(&env.paths, &env.cfg), None);
    // 内核不存在时按支持动态规则集处理。
    assert!(dynamic_rule_sets(&env.paths, &env.cfg));

    let mut cfg = env.cfg.clone();
    let old_core = fake_core(&env.paths, "#!/bin/sh\necho 'sing-box version 1.10.9'\n");
    cfg["core"]["path"] = json!(old_core.to_string_lossy());
    assert_eq!(core_version_tuple(&env.paths, &cfg), Some((1, 10, 9)));
    assert!(!dynamic_rule_sets(&env.paths, &cfg));

    let new_core = env.paths.root.join("fake-sing-box-2");
    fs::write(&new_core, "#!/bin/sh\necho 'sing-box version v1.11.0'\n").unwrap();
    fs::set_permissions(&new_core, fs::Permissions::from_mode(0o755)).unwrap();
    cfg["core"]["path"] = json!(new_core.to_string_lossy());
    assert_eq!(core_version_tuple(&env.paths, &cfg), Some((1, 11, 0)));
    assert!(dynamic_rule_sets(&env.paths, &cfg));

    // 只有 major.minor 时 patch 默认 0。
    let short_core = env.paths.root.join("fake-sing-box-3");
    fs::write(&short_core, "#!/bin/sh\necho 'sing-box version 1.12'\n").unwrap();
    fs::set_permissions(&short_core, fs::Permissions::from_mode(0o755)).unwrap();
    cfg["core"]["path"] = json!(short_core.to_string_lossy());
    assert_eq!(core_version_tuple(&env.paths, &cfg), Some((1, 12, 0)));

    // 输出不是版本信息时返回 None。
    let bad_core = env.paths.root.join("fake-sing-box-4");
    fs::write(&bad_core, "#!/bin/sh\necho 'hello'\n").unwrap();
    fs::set_permissions(&bad_core, fs::Permissions::from_mode(0o755)).unwrap();
    cfg["core"]["path"] = json!(bad_core.to_string_lossy());
    assert_eq!(core_version_tuple(&env.paths, &cfg), None);
}
