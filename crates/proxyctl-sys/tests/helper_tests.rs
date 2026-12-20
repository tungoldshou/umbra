//! helperd 集成测试（对应原 `tests/test_helper.py` F1~F8 核心场景）。
//!
//! 安全约束：所有服务器都绑定在 `tempfile::TempDir` 内的临时 Unix socket 上，
//! 配合假 `proxyctl` 脚本运行，绝不触碰 `/var/run/proxyctl-helper.sock`。

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use proxyctl_sys::helperd::{
    acquire_exec_lock, current_peer, process_request, save_state, HelperClient, HelperConfig,
    HelperReply, HelperServer, MAX_REQUEST, VERSION,
};
use serde_json::{json, Value};
use tempfile::TempDir;

/// 假 proxyctl：记录每次调用的 argv，并按 mode 文件决定行为。
const FAKE_SCRIPT: &str = r#"#!/bin/sh
root="$PROXYCTL_HOME"
printf '%s\n' "$*" >> "$root/calls.log"
mode="$(cat "$root/mode" 2>/dev/null || echo ok)"
case "$mode" in
  work)
    sleep 0.6
    ;;
  slow)
    sleep 30 &
    echo "$$ $!" >> "$root/pids.log"
    sleep 30
    ;;
esac
printf 'ran:%s\n' "$*"
exit 0
"#;

struct Sandbox {
    _dir: TempDir,
    cfg: HelperConfig,
}

/// 在 TempDir 中搭好沙箱配置与假可执行脚本。
fn sandbox(mode: &str) -> Sandbox {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = dir.path().join("data");
    fs::create_dir_all(&root).expect("create data root");
    let script = root.join("proxyctl");
    fs::write(&script, FAKE_SCRIPT).expect("write fake proxyctl");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))
        .expect("chmod fake proxyctl");
    fs::write(root.join("mode"), mode).expect("write mode");
    let cfg = HelperConfig::sandbox(dir.path(), &root);
    Sandbox { _dir: dir, cfg }
}

fn grant(cfg: &HelperConfig, uids: &[u32]) {
    let state = json!({
        "root": cfg.root.to_string_lossy(),
        "allowed_uids": uids,
    });
    save_state(cfg, &state).expect("save helper state");
}

struct RunningServer {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    socket: PathBuf,
}

impl RunningServer {
    fn start(cfg: HelperConfig) -> Self {
        let mut server = HelperServer::bind(cfg).expect("bind temp helper server");
        let stop = server.stop_flag();
        let socket = server.socket_path().to_path_buf();
        let handle = thread::spawn(move || server.serve_forever());
        Self {
            stop,
            handle: Some(handle),
            socket,
        }
    }

    fn client(&self) -> HelperClient {
        HelperClient::with_timeout(&self.socket, Duration::from_secs(10))
    }

    fn call(&self, cmd: &str, args: &[String]) -> HelperReply {
        self.client().call(cmd, args).expect("helper call")
    }

    fn call_raw(&self, data: &[u8]) -> HelperReply {
        self.client()
            .call_raw(data, Duration::from_secs(10))
            .expect("helper raw call")
            .expect("helper reply present")
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn expect_failure(reply: HelperReply, code: &str) -> String {
    match reply {
        HelperReply::Failure { code: actual, error } => {
            assert_eq!(actual, code, "error={error}");
            assert!(!error.is_empty(), "失败响应应带人类可读 error");
            error
        }
        other => panic!("expected failure `{code}`, got {other:?}"),
    }
}

fn expect_success(reply: HelperReply) -> (String, String) {
    match reply {
        HelperReply::Success {
            ok,
            code,
            out,
            err,
            ms,
            ..
        } => {
            assert!(ok, "expected ok=true, code={code}, err={err}");
            assert_eq!(code, 0, "err={err}");
            assert!(ms >= 0);
            (out, err)
        }
        other => panic!("expected success, got {other:?}"),
    }
}

fn expect_pong(reply: HelperReply) {
    match reply {
        HelperReply::Success {
            ok,
            code,
            out,
            err,
            ms,
            version,
        } => {
            assert!(ok);
            assert_eq!(code, 0);
            assert_eq!(out, "pong");
            assert!(err.is_empty());
            assert!(ms >= 0);
            assert_eq!(version.as_deref(), Some(VERSION));
        }
        other => panic!("expected ping success, got {other:?}"),
    }
}

fn wait_gone(pid: i32, group: bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let rc = unsafe {
            if group {
                libc::kill(-pid, 0)
            } else {
                libc::kill(pid, 0)
            }
        };
        if rc != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

// --------------------------------------------------------------------------- 场景

#[test]
fn f1_malformed_requests_are_invalid_and_do_not_execute() {
    let sb = sandbox("ok");
    let (uid, _) = current_peer();
    grant(&sb.cfg, &[uid]);
    let srv = RunningServer::start(sb.cfg.clone());

    expect_pong(srv.call("ping", &[]));

    let cases: &[(&[u8], &str)] = &[
        (b"not json\n", "非法 JSON"),
        (b"[1,2,3]\n", "JSON 数组"),
        (b"{\"cmd\":\"down\",\"args\":[]}\n", "缺 v"),
        (b"{\"v\":2,\"cmd\":\"down\",\"args\":[]}\n", "版本不对"),
        (b"{\"v\":1,\"args\":[]}\n", "缺 cmd"),
        (b"{\"v\":1,\"cmd\":\"down\",\"args\":\"--tun\"}\n", "args 不是数组"),
        (b"{\"v\":1,\"cmd\":\"down\",\"args\":[1]}\n", "args 含非字符串"),
        (b"{\"v\":1,\"cmd\":123,\"args\":[]}\n", "cmd 不是字符串"),
        (b"{\"v\":1,\"cmd\":\"\",\"args\":[]}\n", "空 cmd"),
    ];
    for (raw, why) in cases {
        let err = expect_failure(srv.call_raw(raw), "invalid");
        assert!(!err.is_empty(), "{why}: 应返回可读错误");
    }
    assert!(
        !sb.cfg.root.join("calls.log").exists(),
        "畸形请求不应执行命令"
    );
}

#[test]
fn f2_command_whitelist_rejects_bad_commands_and_args() {
    let sb = sandbox("ok");
    let (uid, _) = current_peer();
    grant(&sb.cfg, &[uid]);
    let srv = RunningServer::start(sb.cfg.clone());

    let bad: Vec<(Value, &str)> = vec![
        (json!({"v": 1, "cmd": "shell", "args": ["rm -rf /"]}), "未知命令"),
        (json!({"v": 1, "cmd": "up", "args": []}), "up 必须带 --tun"),
        (
            json!({"v": 1, "cmd": "up", "args": ["--tun", "--node", "x"]}),
            "up 多参数",
        ),
        (json!({"v": 1, "cmd": "dns", "args": ["state"]}), "dns 只接受 on/off"),
        (json!({"v": 1, "cmd": "doctor", "args": []}), "doctor 必须带 --fix"),
        (
            json!({"v": 1, "cmd": "up; rm -rf /", "args": []}),
            "命令名注入",
        ),
        (json!({"v": 1, "cmd": "down", "args": ["; ls"]}), "参数注入"),
        (json!({"v": 1, "cmd": "down", "args": ["--force"]}), "多余参数"),
        (
            json!({"v": 1, "cmd": "restart", "args": ["--tun", "--node", "x"]}),
            "restart 多余参数",
        ),
    ];
    for (req, why) in &bad {
        let mut raw = serde_json::to_vec(req).expect("serialize request");
        raw.push(b'\n');
        // 与 helperd.py 一致：命令/参数不在白名单返回 invalid（forbidden 专用于 uid 鉴权）。
        let err = expect_failure(srv.call_raw(&raw), "invalid");
        assert!(
            err.contains("白名单") || err.contains("不接受"),
            "{why} 的错误信息异常：{err}"
        );
    }
    assert!(
        !sb.cfg.root.join("calls.log").exists(),
        "被拒绝的请求一条都不应执行"
    );

    let good: &[(&str, &[&str])] = &[
        ("up", &["--tun"]),
        ("dns", &["on"]),
        ("doctor", &["--fix"]),
        ("restart", &["--tun"]),
        ("restart", &[]),
        ("down", &[]),
    ];
    let mut expected_lines = Vec::new();
    for &(cmd, args) in good {
        let args_vec: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let (out, err) = expect_success(srv.call(cmd, &args_vec));
        assert!(err.is_empty());
        let argv = if args.is_empty() {
            cmd.to_string()
        } else {
            format!("{cmd} {}", args.join(" "))
        };
        assert_eq!(out.trim_end(), format!("ran:{argv}"));
        expected_lines.push(argv);
    }
    let log = fs::read_to_string(sb.cfg.root.join("calls.log")).expect("calls.log");
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        expected_lines.iter().map(String::as_str).collect::<Vec<_>>(),
        "argv 应与白名单精确一致"
    );
}

#[test]
fn f3_peer_uid_whitelist() {
    let sb = sandbox("ok");
    let (uid, _gid) = current_peer();

    // 鉴权先于解析：非白名单 uid 即使发非法 JSON 也是 forbidden
    let reply = process_request(&sb.cfg, b"garbage", 424242, 424242);
    expect_failure(reply, "forbidden");

    let srv = RunningServer::start(sb.cfg.clone());

    if uid != 0 {
        // state 不存在：只放行 root，当前非 root uid 被拒
        let err = expect_failure(srv.call("ping", &[]), "forbidden");
        assert!(err.contains("白名单"), "error={err}");

        // 白名单里放别的 uid：仍然 forbidden，且非法 JSON 也先判鉴权
        grant(&sb.cfg, &[uid.wrapping_add(4242)]);
        expect_failure(srv.call("ping", &[]), "forbidden");
        expect_failure(srv.call_raw(b"garbage\n"), "forbidden");
        assert!(
            !sb.cfg.root.join("calls.log").exists(),
            "未授权连接不应执行命令"
        );
    }

    // 当前 uid 在白名单内：ping 与命令执行都允许
    grant(&sb.cfg, &[uid]);
    expect_pong(srv.call("ping", &[]));
    let (out, _) = expect_success(srv.call("down", &[]));
    assert_eq!(out.trim_end(), "ran:down");
    let log = fs::read_to_string(sb.cfg.root.join("calls.log")).expect("calls.log");
    assert_eq!(log.lines().collect::<Vec<_>>(), vec!["down"]);
}

#[test]
fn f4_request_limit_and_read_timeout() {
    let sb = sandbox("ok");
    let (uid, _) = current_peer();
    grant(&sb.cfg, &[uid]);
    let mut cfg = sb.cfg.clone();
    cfg.read_timeout = Duration::from_millis(300);
    let srv = RunningServer::start(cfg);

    let big = format!(
        "{{\"v\":1,\"cmd\":\"down\",\"args\":[\"{}\"]}}\n",
        "x".repeat(MAX_REQUEST + 100)
    );
    assert!(big.len() > MAX_REQUEST);
    let err = expect_failure(srv.call_raw(big.as_bytes()), "too_large");
    assert!(!err.is_empty());
    assert!(
        !sb.cfg.root.join("calls.log").exists(),
        "超大请求不应执行命令"
    );

    // 连上不发：服务端读超时后回 timeout 并关闭连接
    let t0 = Instant::now();
    let reply = srv.call_raw(b"");
    let waited = t0.elapsed();
    expect_failure(reply, "timeout");
    assert!(waited >= Duration::from_millis(200), "waited={waited:?}");
    assert!(waited < Duration::from_secs(4), "waited={waited:?}");
}

#[test]
fn f5_exec_timeout_kills_process_group() {
    let sb = sandbox("slow");
    let (uid, _) = current_peer();
    grant(&sb.cfg, &[uid]);
    let mut cfg = sb.cfg.clone();
    cfg.exec_timeout = Duration::from_millis(800);
    let srv = RunningServer::start(cfg);

    let t0 = Instant::now();
    let reply = srv.call("down", &[]);
    let elapsed = t0.elapsed();
    let err = expect_failure(reply, "timeout");
    assert!(
        err.contains("命令执行超时"),
        "应为执行超时而非读超时，err={err}, elapsed={elapsed:?}"
    );
    assert!(elapsed >= Duration::from_millis(750), "elapsed={elapsed:?}");
    assert!(
        elapsed < Duration::from_secs(5),
        "超时应迅速返回（不等假脚本睡满 30s），elapsed={elapsed:?}"
    );

    let log = fs::read_to_string(sb.cfg.root.join("calls.log")).expect("calls.log");
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        vec!["down"],
        "超时前命令确实启动过"
    );

    let pids = fs::read_to_string(sb.cfg.root.join("pids.log")).expect("pids.log");
    let nums: Vec<i32> = pids
        .split_whitespace()
        .map(|s| s.parse().expect("pid"))
        .collect();
    assert_eq!(nums.len(), 2, "应记录 shell 与子进程 pid：{pids:?}");
    let (shell_pid, child_pid) = (nums[0], nums[1]);
    assert!(
        wait_gone(child_pid, false, Duration::from_secs(3)),
        "子进程 {child_pid} 应被 kill"
    );
    assert!(
        wait_gone(shell_pid, true, Duration::from_secs(3)),
        "进程组 {shell_pid} 应被 kill 干净"
    );
}

#[test]
fn f6_flock_serializes_concurrent_requests() {
    let sb = sandbox("work");
    let (uid, _) = current_peer();
    grant(&sb.cfg, &[uid]);
    let mut cfg = sb.cfg.clone();
    cfg.lock_timeout = Duration::from_secs(5);
    let srv = RunningServer::start(cfg);

    let barrier = Arc::new(Barrier::new(2));
    let t0 = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..2 {
        let socket = srv.socket.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let client = HelperClient::with_timeout(&socket, Duration::from_secs(10));
            barrier.wait();
            client.call("down", &[])
        }));
    }
    let mut results = Vec::new();
    for handle in handles {
        results.push(handle.join().expect("client thread").expect("helper call"));
    }
    let elapsed = t0.elapsed();

    for reply in results {
        let (out, err) = expect_success(reply);
        assert!(err.is_empty());
        assert_eq!(out.trim_end(), "ran:down");
    }
    let log = fs::read_to_string(sb.cfg.root.join("calls.log")).expect("calls.log");
    assert_eq!(log.lines().count(), 2, "两个请求各执行一次");
    assert!(
        elapsed >= Duration::from_millis(1000),
        "两次 0.6s 执行应被 flock 串行化，elapsed={elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(8), "elapsed={elapsed:?}");
}

#[test]
fn f7_lock_timeout_busy_and_ping_bypasses_lock() {
    let sb = sandbox("ok");
    let (uid, _) = current_peer();
    grant(&sb.cfg, &[uid]);
    let mut cfg = sb.cfg.clone();
    cfg.lock_timeout = Duration::from_millis(200);
    let srv = RunningServer::start(cfg);

    let held = acquire_exec_lock(&sb.cfg, Duration::from_secs(1)).expect("acquire lock");

    let t0 = Instant::now();
    let reply = srv.call("down", &[]);
    let waited = t0.elapsed();
    let err = expect_failure(reply, "busy");
    assert!(!err.is_empty());
    assert!(waited >= Duration::from_millis(150), "确实等过锁，waited={waited:?}");
    assert!(waited < Duration::from_secs(3), "waited={waited:?}");
    assert!(
        !sb.cfg.root.join("calls.log").exists(),
        "busy 时不应执行命令"
    );

    // 锁被占用时 ping 不占执行锁，立即返回 ok=true
    let t1 = Instant::now();
    let reply = srv.call("ping", &[]);
    let ping_waited = t1.elapsed();
    expect_pong(reply);
    assert!(
        ping_waited < Duration::from_millis(500),
        "ping 不应等待执行锁，waited={ping_waited:?}"
    );

    drop(held);
    let (out, _) = expect_success(srv.call("down", &[]));
    assert_eq!(out.trim_end(), "ran:down");
    let log = fs::read_to_string(sb.cfg.root.join("calls.log")).expect("calls.log");
    assert_eq!(log.lines().collect::<Vec<_>>(), vec!["down"]);
}
