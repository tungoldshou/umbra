mod common;

use common::{fresh, mock_env, MockEnv, TestEnv};
use proxyctl_core::apply::{
    applied_config, applied_status, apply_core, clear_applied, diff_plan, hot_apply, load_applied,
    prepared_restart_with_env, record_applied, ApplyOptions, ApplyResult,
    RestartOptions,
};
use proxyctl_core::io_utils::sha256_text;
use proxyctl_core::render::{
    render_rule_files, write_config, write_rule_files, RS_AI, RS_DIRECT, RS_DIRECT_PROC, RS_PROXY,
    RS_PROXY_PROC,
};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const RULE_TAGS: [&str; 5] = [RS_PROXY, RS_DIRECT, RS_AI, RS_PROXY_PROC, RS_DIRECT_PROC];

fn mode_of(p: &Path) -> u32 {
    fs::metadata(p).expect("metadata").permissions().mode() & 0o777
}

fn rule_path(env: &TestEnv, tag: &str) -> std::path::PathBuf {
    env.paths.ruleset_dir().join(format!("{tag}.json"))
}

/// 写入 `runtime/config.json` 并记录应用快照。
fn seed_snapshot(env: &TestEnv, mock: &MockEnv) -> Value {
    let conf_path = write_config(&env.paths, &env.cfg).expect("write_config");
    record_applied(&env.paths, &env.cfg, Some(&conf_path), mock).expect("record_applied")
}

#[test]
fn render_and_write_rule_files_cover_five_sets_and_preserve_mtime() {
    let env = fresh();
    let files = render_rule_files(&env.paths, &env.cfg);
    assert_eq!(files.len(), 5);
    for tag in RULE_TAGS {
        let (path, text) = files.get(tag).unwrap_or_else(|| panic!("missing {tag}"));
        assert_eq!(path, &rule_path(&env, tag));
        let v: Value = serde_json::from_str(text).unwrap();
        assert_eq!(v["version"], 3, "{tag} version");
        assert!(v["rules"].is_array(), "{tag} rules");
    }

    // domain 精确 + 带点 domain_suffix
    let proxy: Value = serde_json::from_str(&files[RS_PROXY].1).unwrap();
    assert_eq!(
        proxy["rules"][0]["domain"],
        json!(["googleapis.cn", "gstatic.com"])
    );
    assert_eq!(
        proxy["rules"][0]["domain_suffix"],
        json!([".googleapis.cn", ".gstatic.com"])
    );
    let direct: Value = serde_json::from_str(&files[RS_DIRECT].1).unwrap();
    assert!(direct["rules"][0]["domain"]
        .as_array()
        .unwrap()
        .contains(&json!("opencode.ai")));
    assert!(direct["rules"][0]["domain_suffix"]
        .as_array()
        .unwrap()
        .contains(&json!(".opencode.ai")));

    // 空名单输出 rules: []
    let proc_empty: Value = serde_json::from_str(&files[RS_PROXY_PROC].1).unwrap();
    assert_eq!(proc_empty["rules"], json!([]));
    assert_eq!(proc_empty["version"], 3);
    let direct_proc_empty: Value = serde_json::from_str(&files[RS_DIRECT_PROC].1).unwrap();
    assert_eq!(direct_proc_empty["rules"], json!([]));

    // 进程名单归一化为进程名
    let mut cfg_proc = env.cfg.clone();
    cfg_proc["client"]["proxy_processes"] =
        json!(["/Applications/Cursor.app/Contents/MacOS/Cursor"]);
    let proc_files = render_rule_files(&env.paths, &cfg_proc);
    let p: Value = serde_json::from_str(&proc_files[RS_PROXY_PROC].1).unwrap();
    assert_eq!(p["rules"][0]["process_name"], json!(["Cursor"]));

    // 落盘：sha 对应实际内容，权限 0600
    let shas = write_rule_files(&env.paths, &env.cfg, false).unwrap();
    assert_eq!(shas.len(), 5);
    for tag in RULE_TAGS {
        let path = rule_path(&env, tag);
        assert_eq!(mode_of(&path), 0o600, "{tag} mode");
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, files[tag].1);
        assert_eq!(shas[tag], sha256_text(&text));
    }

    // 未变不重写：把 mtime 拨回过去，再次写入应保持不变
    let old_time = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    for tag in RULE_TAGS {
        let path = rule_path(&env, tag);
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), old_time);
    }
    let shas2 = write_rule_files(&env.paths, &env.cfg, false).unwrap();
    assert_eq!(shas, shas2);
    for tag in RULE_TAGS {
        let path = rule_path(&env, tag);
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            old_time,
            "未变的 {tag} 不应被重写"
        );
    }

    // force=true 会重写
    write_rule_files(&env.paths, &env.cfg, true).unwrap();
    for tag in RULE_TAGS {
        let path = rule_path(&env, tag);
        assert_ne!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            old_time,
            "force 应重写 {tag}"
        );
        assert_eq!(mode_of(&path), 0o600);
    }

    // 内容变化时重写并恢复 0600
    let proxy_path = rule_path(&env, RS_PROXY);
    fs::write(&proxy_path, "stale").unwrap();
    let shas3 = write_rule_files(&env.paths, &env.cfg, false).unwrap();
    assert_eq!(shas3, shas);
    assert_eq!(
        fs::read_to_string(&proxy_path).unwrap(),
        files[RS_PROXY].1
    );
    assert_eq!(mode_of(&proxy_path), 0o600);
}

#[test]
fn diff_plan_baseline_hot_and_cold_classification() {
    let env = fresh();
    let mock = mock_env();

    // 无快照 -> baseline
    let plan = diff_plan(&env.paths, &env.cfg, &mock);
    assert!(plan.baseline);
    assert!(plan.hot.is_empty());
    assert!(plan.cold.is_empty());
    assert!(plan.old.is_none());
    assert!(!plan.new.is_null());
    assert_eq!(plan.wanted_active, "sample-hy2");

    seed_snapshot(&env, &mock);

    // 无改动
    let plan0 = diff_plan(&env.paths, &env.cfg, &mock);
    assert!(!plan0.baseline);
    assert!(plan0.hot.is_empty(), "unexpected hot: {:?}", plan0.hot);
    assert!(plan0.cold.is_empty(), "unexpected cold: {:?}", plan0.cold);

    // 改名单仅 hot
    let mut cfg_hot = env.cfg.clone();
    cfg_hot["client"]["direct_domains"]
        .as_array_mut()
        .unwrap()
        .push(json!("example.org"));
    let plan_hot = diff_plan(&env.paths, &cfg_hot, &mock);
    assert!(!plan_hot.baseline);
    assert_eq!(plan_hot.hot, vec![RS_DIRECT.to_string()]);
    assert!(plan_hot.cold.is_empty(), "{:?}", plan_hot.cold);

    // 改 log_level -> cold=log
    let mut cfg_log = env.cfg.clone();
    cfg_log["client"]["log_level"] = json!("debug");
    let plan_log = diff_plan(&env.paths, &cfg_log, &mock);
    assert!(plan_log.hot.is_empty(), "{:?}", plan_log.hot);
    assert_eq!(
        plan_log.cold.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
        vec!["log"]
    );
    assert_eq!(plan_log.cold[0].label, "日志级别 / 格式");

    // 改端口 -> cold=inbounds
    let mut cfg_port = env.cfg.clone();
    cfg_port["client"]["mixed_port"] = json!(10999);
    let plan_port = diff_plan(&env.paths, &cfg_port, &mock);
    assert!(plan_port.hot.is_empty(), "{:?}", plan_port.hot);
    assert_eq!(
        plan_port.cold.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
        vec!["inbounds"]
    );
}

#[test]
fn record_clear_applied_and_applied_status() {
    let env = fresh();
    let mock = mock_env();

    // 无快照时 applied_status 报告 baseline
    let st = applied_status(&env.paths, &env.cfg, &mock);
    assert!(st.baseline);
    assert_eq!(st.cold.len(), 1);
    assert_eq!(st.cold[0].key, "baseline");
    assert!(st.at.is_none());
    assert!(load_applied(&env.paths).is_none());
    assert!(applied_config(&env.paths).is_none());

    // 记录快照
    let data = seed_snapshot(&env, &mock);
    assert_eq!(data["version"], 1);
    assert_eq!(data["active"], "sample-hy2");
    assert_eq!(data["mixed_port"], 10808);
    assert_eq!(data["api_port"], 10813);
    assert_eq!(data["listen"], "127.0.0.1");
    assert_eq!(data["tun"], false);
    assert_eq!(data["pid"], Value::Null);
    assert!(data["at"].as_str().unwrap().contains('T'));
    assert_eq!(data["rulesets"].as_object().unwrap().len(), 5);
    assert_eq!(data["config_sha"].as_str().unwrap().len(), 64);
    assert_eq!(mode_of(&env.paths.applied_json()), 0o600);
    assert_eq!(mode_of(&env.paths.applied_config_json()), 0o600);
    assert!(load_applied(&env.paths).is_some());
    let conf: Value =
        serde_json::from_str(&fs::read_to_string(env.paths.config_json()).unwrap()).unwrap();
    assert_eq!(applied_config(&env.paths).unwrap(), conf);

    let st2 = applied_status(&env.paths, &env.cfg, &mock);
    assert!(!st2.baseline);
    assert!(st2.at.is_some());
    assert!(st2.cold.is_empty(), "{:?}", st2.cold);
    assert!(st2.drift.is_empty(), "{:?}", st2.drift);
    assert_eq!(st2.pid, None);
    assert_eq!(st2.core_version, "");

    // 名单漂移只体现在 drift
    let mut cfg2 = env.cfg.clone();
    cfg2["client"]["proxy_domains"]
        .as_array_mut()
        .unwrap()
        .push(json!("drift.example"));
    let st3 = applied_status(&env.paths, &cfg2, &mock);
    assert!(!st3.baseline);
    assert!(st3.cold.is_empty(), "{:?}", st3.cold);
    assert_eq!(st3.drift, vec![RS_PROXY.to_string()]);

    // clear_applied 清空快照
    clear_applied(&env.paths);
    assert!(!env.paths.applied_json().exists());
    assert!(!env.paths.applied_config_json().exists());
    assert!(load_applied(&env.paths).is_none());
    assert!(applied_config(&env.paths).is_none());
    let st4 = applied_status(&env.paths, &env.cfg, &mock);
    assert!(st4.baseline);
    assert_eq!(st4.cold[0].key, "baseline");
}

#[test]
fn hot_apply_precheck_failure_and_runtime_rejection() {
    let env = fresh();
    let mock = mock_env();
    seed_snapshot(&env, &mock);
    let old_text = fs::read_to_string(rule_path(&env, RS_DIRECT)).unwrap();

    let mut cfg2 = env.cfg.clone();
    cfg2["client"]["direct_domains"]
        .as_array_mut()
        .unwrap()
        .push(json!("hot.example"));
    let plan = diff_plan(&env.paths, &cfg2, &mock);
    assert_eq!(plan.hot, vec![RS_DIRECT.to_string()]);

    // 预检失败：不落盘
    let mut fail_env = mock_env();
    fail_env.validate_fail = Some((RS_DIRECT.to_string(), "compile error".to_string()));
    let (ok, done, detail) = hot_apply(&env.paths, &cfg2, &plan, &fail_env);
    assert!(!ok);
    assert!(done.is_empty());
    assert!(detail.contains("预检失败") && detail.contains("compile error"));
    assert_eq!(fail_env.validate_calls.borrow().len(), 1);
    assert_eq!(fail_env.validate_calls.borrow()[0], RS_DIRECT);
    assert!(fail_env.wait_calls.borrow().is_empty());
    assert_eq!(
        fs::read_to_string(rule_path(&env, RS_DIRECT)).unwrap(),
        old_text
    );

    // 运行期拒收：恢复旧文件
    let mut reject_env = mock_env();
    reject_env
        .wait_errors
        .insert(RS_DIRECT.to_string(), "bad source".to_string());
    let (ok, done, detail) = hot_apply(&env.paths, &cfg2, &plan, &reject_env);
    assert!(!ok);
    assert!(done.is_empty());
    assert!(detail.contains("内核拒绝了规则集"));
    assert!(detail.contains("pc-direct-domains: bad source"));
    assert_eq!(reject_env.wait_calls.borrow().len(), 1);
    assert_eq!(
        fs::read_to_string(rule_path(&env, RS_DIRECT)).unwrap(),
        old_text,
        "拒收后应恢复旧规则集"
    );
}

#[test]
fn apply_core_hot_path_updates_applied_snapshot() {
    let env = fresh();
    let snap_env = mock_env();
    seed_snapshot(&env, &snap_env);

    let mut cfg2 = env.cfg.clone();
    cfg2["client"]["direct_domains"]
        .as_array_mut()
        .unwrap()
        .push(json!("hot2.example"));
    let plan = diff_plan(&env.paths, &cfg2, &snap_env);
    assert_eq!(plan.hot, vec![RS_DIRECT.to_string()]);

    let run_env = mock_env();
    *run_env.pid.borrow_mut() = Some(4242);
    *run_env.live_active.borrow_mut() = Some("sample-hy2".to_string());

    let mut result = ApplyResult::new(&env.paths, &cfg2, false);
    let code = apply_core(
        &env.paths,
        &cfg2,
        &mut result,
        ApplyOptions {
            dry: false,
            want_restart: false,
            do_test: false,
            quiet: true,
        },
        &run_env,
    );
    assert_eq!(code, 0);
    assert!(result.ok);
    assert_eq!(result.state, "ok");
    assert!(result.hot);
    assert!(!result.needs_restart);
    assert_eq!(result.applied, vec![RS_DIRECT.to_string()]);
    assert_eq!(run_env.validate_calls.borrow().len(), 1);
    assert_eq!(run_env.validate_calls.borrow()[0], RS_DIRECT);

    let new_text = fs::read_to_string(rule_path(&env, RS_DIRECT)).unwrap();
    assert!(new_text.contains("hot2.example"));
    let applied = load_applied(&env.paths).expect("snapshot valid after hot apply");
    assert_eq!(
        applied["rulesets"][RS_DIRECT]["sha"],
        json!(sha256_text(&new_text))
    );
    assert!(applied["hot_at"].is_string());
}

#[test]
fn prepared_restart_validation_failure_leaves_core_and_config_untouched() {
    let env = fresh();
    fs::create_dir_all(env.paths.runtime_dir()).unwrap();
    fs::write(env.paths.config_json(), "OLD CONFIG SENTINEL").unwrap();

    let mut mock = mock_env();
    *mock.pid.borrow_mut() = Some(4242);
    mock.check_rendered = Some((false, "invalid config: bad outbound".to_string()));

    let res = prepared_restart_with_env(&env.paths, &env.cfg, &RestartOptions::default(), &mock);
    assert!(!res.ok);
    assert_eq!(res.state, "error");
    assert!(res.detail.contains("配置校验失败"));
    assert!(res.detail.contains("内核没动"));
    assert_eq!(*mock.stop_calls.borrow(), 0);
    assert!(mock.start_calls.borrow().is_empty());
    assert_eq!(
        fs::read_to_string(env.paths.config_json()).unwrap(),
        "OLD CONFIG SENTINEL"
    );
}

#[test]
fn prepared_restart_rolls_back_when_new_config_start_fails() {
    let env = fresh();
    let mock = mock_env();
    seed_snapshot(&env, &mock);
    let old_conf_text = fs::read_to_string(env.paths.config_json()).unwrap();
    let old_rule_text = fs::read_to_string(rule_path(&env, RS_DIRECT)).unwrap();

    let mut new_cfg = env.cfg.clone();
    new_cfg["client"]["log_level"] = json!("debug");
    new_cfg["client"]["direct_domains"]
        .as_array_mut()
        .unwrap()
        .push(json!("rollback.example"));

    let env2 = mock_env();
    *env2.pid.borrow_mut() = Some(4242);
    // 第一次（新配置）启动失败，回滚（旧配置）启动成功
    *env2.start_results.borrow_mut() = vec![
        (false, "bind: address in use".to_string()),
        (true, "pid 4242".to_string()),
    ];

    let res = prepared_restart_with_env(&env.paths, &new_cfg, &RestartOptions::default(), &env2);
    assert!(!res.ok);
    assert_eq!(res.state, "rolled_back");
    assert!(res.detail.contains("已回滚到旧配置"));
    assert!(res.detail.contains("bind: address in use"));
    assert_eq!(env2.start_calls.borrow().len(), 2);
    assert_eq!(env2.start_calls.borrow()[0].0, env.paths.config_json());
    assert_eq!(
        env2.start_calls.borrow()[1].0,
        env.paths.runtime_dir().join("rollback-config.json")
    );
    assert_eq!(*env2.stop_calls.borrow(), 2);
    assert_eq!(
        fs::read_to_string(env.paths.config_json()).unwrap(),
        old_conf_text
    );
    assert_eq!(
        fs::read_to_string(rule_path(&env, RS_DIRECT)).unwrap(),
        old_rule_text
    );
    assert!(!env
        .paths
        .runtime_dir()
        .join("rollback-config.json")
        .exists());

    // 快照回到旧配置
    assert!(load_applied(&env.paths).is_some());
    let st = applied_status(&env.paths, &env.cfg, &env2);
    assert!(!st.baseline);
    assert!(st.cold.is_empty(), "{:?}", st.cold);
    assert!(st.drift.is_empty(), "{:?}", st.drift);
}

#[test]
fn prepared_restart_mismatch_stops_before_rollback() {
    let env = fresh();
    let mock = mock_env();
    seed_snapshot(&env, &mock);
    let old_conf_text = fs::read_to_string(env.paths.config_json()).unwrap();

    let mut new_cfg = env.cfg.clone();
    new_cfg["client"]["mixed_port"] = json!(10999);

    let mut env2 = mock_env();
    *env2.pid.borrow_mut() = Some(4242);
    env2.mismatch = Some("proxy 当前为 direct，期望 auto".to_string());
    *env2.start_results.borrow_mut() = vec![
        (true, "pid 4242".to_string()),
        (true, "pid 4242".to_string()),
    ];

    let res = prepared_restart_with_env(&env.paths, &new_cfg, &RestartOptions::default(), &env2);
    assert!(!res.ok);
    assert_eq!(res.state, "rolled_back");
    assert!(res.detail.contains("/proxies 与配置不一致"));
    // 停旧内核 -> 启新内核 -> 不一致先停 -> 回滚前停 -> 启旧配置
    assert_eq!(
        *env2.events.borrow(),
        vec!["stop", "start", "stop", "stop", "start"]
    );
    assert_eq!(*env2.stop_calls.borrow(), 3);
    assert_eq!(env2.start_calls.borrow().len(), 2);
    assert_eq!(
        env2.start_calls.borrow()[1].0,
        env.paths.runtime_dir().join("rollback-config.json")
    );
    assert_eq!(
        fs::read_to_string(env.paths.config_json()).unwrap(),
        old_conf_text
    );
    assert_eq!(env2.post_calls.borrow().len(), 1);
    assert!(!env2.post_calls.borrow()[0].1.do_test);
}

#[test]
fn prepared_restart_port_not_released_and_rollback_fails() {
    let env = fresh();
    let mock = mock_env();
    seed_snapshot(&env, &mock);

    let mut new_cfg = env.cfg.clone();
    new_cfg["client"]["log_level"] = json!("info");

    let env2 = mock_env();
    *env2.pid.borrow_mut() = Some(4242);
    *env2.wait_port_results.borrow_mut() = vec![false, false];
    *env2.start_results.borrow_mut() = vec![(false, "rollback start failed".to_string())];

    let res = prepared_restart_with_env(&env.paths, &new_cfg, &RestartOptions::default(), &env2);
    assert!(!res.ok);
    assert_eq!(res.state, "failed");
    assert!(res.detail.contains("端口 10808 没有释放"));
    assert!(res.detail.contains("回滚启动也失败"));
    assert!(res.detail.contains("系统代理已关"));
    assert_eq!(*env2.wait_port_calls.borrow(), 2);
    assert_eq!(*env2.stop_calls.borrow(), 2);
    assert_eq!(env2.start_calls.borrow().len(), 1);
    assert_eq!(
        env2.start_calls.borrow()[0].0,
        env.paths.runtime_dir().join("rollback-config.json")
    );
    assert_eq!(*env2.sysproxy_off_calls.borrow(), vec![true]);
    assert!(load_applied(&env.paths).is_none(), "failed rollback clears snapshot");
}

#[test]
fn prepared_restart_tun_requires_root_without_overwriting_config() {
    let env = fresh();
    fs::create_dir_all(env.paths.runtime_dir()).unwrap();
    fs::write(env.paths.config_json(), "OLD CONFIG SENTINEL").unwrap();

    let mut cfg = env.cfg.clone();
    cfg["client"]["tun"]["enabled"] = json!(true);

    let mut mock = mock_env();
    *mock.pid.borrow_mut() = Some(4242);
    mock.root = false;

    let res = prepared_restart_with_env(&env.paths, &cfg, &RestartOptions::default(), &mock);
    assert!(!res.ok);
    assert_eq!(res.state, "root");
    assert!(res.detail.contains("TUN 模式重启需要 root"));
    assert_eq!(
        fs::read_to_string(env.paths.config_json()).unwrap(),
        "OLD CONFIG SENTINEL"
    );
    assert_eq!(*mock.stop_calls.borrow(), 0);
    assert!(mock.start_calls.borrow().is_empty());
    assert!(mock.post_calls.borrow().is_empty());
}
