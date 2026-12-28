//! 端到端 CLI 二进制集成测试。
//!
//! 安全隔离：所有子进程都设置 `UMBRA_ROOT=<TempDir>`，`HOME=<TempDir>/home`，
//! `PATH` 指向临时 fake-bin 目录（伪造 networksetup / launchctl / ps / ifconfig / sudo / tail），
//! 内核 `<TempDir>/bin/sing-box` 是 `exit 0` 的 shell 脚本，不触碰真实网络、真实 sing-box、
//! 真实系统命令或仓库根目录数据。

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use tempfile::TempDir;

/// fake 内核脚本：
/// - `check -c <cfg>` / `version` 等直接 exit 0
/// - `rule-set match -f source <path> <domain>`：按规则集 JSON 的 domain / domain_suffix 判断是否命中，
///   命中打印 `match rules.0: ...`，否则静默 exit 0（与真实 sing-box 一致）。
const FAKE_CORE: &str = r#"#!/bin/sh
if [ "$1" = "rule-set" ] && [ "$2" = "match" ]; then
  path=""
  dom=""
  shift 2
  while [ $# -gt 0 ]; do
    case "$1" in
      -f) shift 2 ;;
      *) if [ -z "$path" ]; then path="$1"; else dom="$1"; fi; shift ;;
    esac
  done
  /usr/bin/awk -v dom="$dom" '
    BEGIN { hit = 0; sec = "" }
    /"domain_suffix"/ { sec = "suffix" }
    /"domain":/ { sec = "domain" }
    {
      n = split($0, parts, "\"")
      for (i = 2; i <= n; i += 2) {
        tok = parts[i]
        if (tok == "" || tok == "domain" || tok == "domain_suffix" || tok == "rules" || tok == "version") continue
        if (sec == "domain" && tok == dom) hit = 1
        if (sec == "suffix") {
          suf = tok
          sub(/^\./, "", suf)
          if (dom == suf) hit = 1
          else if (length(dom) > length(suf) && substr(dom, length(dom) - length(suf)) == "." suf) hit = 1
        }
      }
    }
    END { if (hit) print "match rules.0: domain_suffix" }
  ' "$path"
  exit 0
fi
exit 0
"#;

struct Sandbox {
    dir: TempDir,
    home: PathBuf,
    fakebin: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fakebin = root.join("fakebin");
        let home = root.join("home");
        fs::create_dir_all(&fakebin).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();

        let scripts: &[(&str, &str)] = &[
            ("networksetup", "#!/bin/sh\ncase \"$1\" in\n  -listallnetworkservices) printf 'An asterisk (*) denotes that a network service is disabled.\\nWi-Fi\\nThunderbolt Bridge\\n' ;;\n  -getdnsservers) printf \"There aren't any DNS Servers set on %s.\\n\" \"$2\" ;;\n  -getwebproxy|-getsecurewebproxy|-getsocksfirewallproxy) printf 'Enabled: No\\nServer: \\nPort: 0\\nAuthenticated Proxy Enabled: 0\\n' ;;\n  *) exit 0 ;;\nesac\n"),
            ("launchctl", "#!/bin/sh\nexit 0\n"),
            ("ps", "#!/bin/sh\nif [ \"$1\" = \"-o\" ] && [ \"$2\" = \"comm=\" ]; then printf 'sing-box\\n'; fi\nexit 0\n"),
            ("pgrep", "#!/bin/sh\nexit 1\n"),
            ("lsof", "#!/bin/sh\nexit 1\n"),
            ("ifconfig", "#!/bin/sh\nexit 1\n"),
            ("sudo", "#!/bin/sh\nexit 1\n"),
            ("tail", "#!/bin/sh\nexit 0\n"),
            ("sqlite3", "#!/bin/sh\nexit 1\n"),
        ];
        for (name, body) in scripts {
            let p = fakebin.join(name);
            fs::write(&p, body).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let core = root.join("bin").join("sing-box");
        fs::write(&core, FAKE_CORE).unwrap();
        fs::set_permissions(&core, fs::Permissions::from_mode(0o755)).unwrap();

        write_nodes(root);

        Self {
            dir,
            home,
            fakebin,
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_umbra"));
        c.args(args)
            .current_dir(self.root())
            .env("UMBRA_ROOT", self.root())
            .env_remove("UMBRA_HOME")
            .env_remove("OPENAI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("UMBRA_AI_PROVIDER")
            .env_remove("UMBRA_AI_ENDPOINT")
            .env_remove("UMBRA_AI_MODEL")
            .env_remove("UMBRA_AI_API_KEY")
            .env("HOME", &self.home)
            .env("PATH", &self.fakebin)
            .stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = self.cmd(args).output().expect("spawn umbra");
        let code = out.status.code().unwrap_or(-1);
        (
            code,
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn run_json(&self, args: &[&str]) -> (i32, Value) {
        let (code, stdout, stderr) = self.run(args);
        let v: Value = serde_json::from_str(stdout.trim())
            .unwrap_or_else(|e| panic!("invalid JSON ({e}) for {args:?}\nstdout: {stdout}\nstderr: {stderr}"));
        (code, v)
    }
}

fn write_nodes(root: &Path) {
    let nodes = serde_json::json!({
        "nodes": [
            {
                "name": "n1",
                "type": "trojan",
                "server": "1.2.3.4",
                "port": 443,
                "password": "secret-pw",
                "sni": "example.com"
            },
            {
                "name": "n2",
                "type": "vless",
                "server": "5.6.7.8",
                "port": 443,
                "uuid": "11111111-1111-1111-1111-111111111111"
            }
        ],
        "active": "n1"
    });
    fs::write(
        root.join("nodes.json"),
        serde_json::to_string_pretty(&nodes).unwrap(),
    )
    .unwrap();
}

fn read_nodes(root: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(root.join("nodes.json")).unwrap()).unwrap()
}

// --------------------------------------------------------------------------- basics

#[test]
fn version_prints_exact_string() {
    let sb = Sandbox::new();
    let (code, stdout, _) = sb.run(&["--version"]);
    assert_eq!(code, 0);
    assert_eq!(stdout.trim(), "umbra 0.4.2");
    let (code, stdout, _) = sb.run(&["-V"]);
    assert_eq!(code, 0);
    assert_eq!(stdout.trim(), "umbra 0.4.2");
}

#[test]
fn list_json_matches_contract() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["active"], "n1");
    let nodes = v["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["name"], "n1");
    assert_eq!(nodes[0]["type"], "trojan");
    assert_eq!(nodes[0]["server"], "1.2.3.4");
    assert_eq!(nodes[0]["port"], 443);
    for k in ["disabled", "up_mbps", "down_mbps", "remark"] {
        assert!(nodes[0].as_object().unwrap().contains_key(k), "missing {k}");
        assert!(nodes[0][k].is_null());
    }
}

#[test]
fn show_redacts_secrets() {
    let sb = Sandbox::new();
    let (code, stdout, _) = sb.run(&["show", "n1"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&stdout).unwrap();
    let secret = v.get("password").and_then(|x| x.as_str()).unwrap();
    assert!(secret.starts_with('<') && secret.ends_with(" chars>"), "{secret}");
    assert!(stdout.contains("1.2.3.4"));
    // 不存在的节点名回退到当前节点（与 Python 版一致），返回 0
    let (code, stdout, _) = sb.run(&["show", "does-not-exist"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["name"], "n1");
    // 没有任何节点时报错
    fs::write(sb.root().join("nodes.json"), r#"{"nodes":[],"active":""}"#).unwrap();
    let (code, stdout, stderr) = sb.run(&["show", "does-not-exist"]);
    assert_eq!(code, 1);
    assert!(
        format!("{stdout}{stderr}").contains("没有这个节点"),
        "stdout={stdout} stderr={stderr}"
    );
}

#[test]
fn status_json_when_stopped() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["status", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["version"], "0.4.2");
    assert_eq!(v["running"], false);
    assert!(v["pid"].is_null());
    assert_eq!(v["port"], 10808);
    assert_eq!(v["api_port"], 10813);
    assert_eq!(v["active"], "n1");
    assert_eq!(v["active_server"], "1.2.3.4");
    assert_eq!(v["clash_mode"], "Rule");
    assert_eq!(v["ai_node"], "proxy");
    assert_eq!(v["tun_configured"], false);
    assert_eq!(v["tun_ready"], false);
    assert_eq!(v["dns_misconfigured"], serde_json::json!([]));
    assert_eq!(v["ad_block"], true);
    assert!(v["applied"].is_null());
    assert!(v["sysproxy"].is_object());
}

#[test]
fn gen_writes_config_and_passes_check() {
    let sb = Sandbox::new();
    let (code, stdout, _) = sb.run(&["gen"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("配置已生成"), "{stdout}");
    assert!(stdout.contains("sing-box check 通过"), "{stdout}");
    let cfg_path = sb.root().join("runtime/config.json");
    assert!(cfg_path.exists());
    let cfg: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert!(cfg.get("outbounds").is_some());
    assert!(cfg.get("inbounds").is_some());
}

#[test]
fn apply_dry_run_json_when_stopped() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["apply", "--dry-run", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["state"], "dry_run");
    assert_eq!(v["code"], 0);
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["written"], false);
    assert_eq!(v["pid"], null());
    assert!(v["applied"].as_array().unwrap().is_empty());
    assert!(!sb.root().join("runtime/config.json").exists());
}

fn null() -> Value {
    Value::Null
}

#[test]
fn reload_dry_run_json_has_compat_fields() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["reload", "--dry-run", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["state"], "dry_run");
    assert_eq!(v["reloaded"], false);
    assert_eq!(v["reason"], "dry_run");
}

#[test]
fn gen_without_nodes_fails_cleanly() {
    let sb = Sandbox::new();
    fs::write(sb.root().join("nodes.json"), r#"{"nodes":[],"active":""}"#).unwrap();
    let (code, stdout, stderr) = sb.run(&["gen"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains('✘'), "{combined}");
}

#[test]
fn missing_nodes_json_errors() {
    let sb = Sandbox::new();
    fs::remove_file(sb.root().join("nodes.json")).unwrap();
    let (code, stdout, stderr) = sb.run(&["list"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("配置文件不存在"), "{combined}");
}

// --------------------------------------------------------------------------- routing

#[test]
fn allow_deny_route_process_flow() {
    let sb = Sandbox::new();

    // allow（人类输出）
    let (code, stdout, _) = sb.run(&["allow", "example.com"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("走代理：example.com"), "{stdout}");
    let cfg = read_nodes(sb.root());
    assert!(cfg["client"]["proxy_domains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == "example.com"));

    // allow --json（幂等：unchanged）
    let (code, v) = sb.run_json(&["allow", "example.com", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["action"], "proxy_domains");
    assert!(v["changed"].as_array().unwrap().is_empty());
    assert_eq!(v["unchanged"], serde_json::json!(["example.com"]));
    assert_eq!(v["ok"], true);

    // allow --ai 规范化 URL
    let (code, v) = sb.run_json(&["allow", "--ai", "https://api.openai.com/v1/x", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["action"], "ai_domains");
    assert_eq!(v["changed"], serde_json::json!(["api.openai.com"]));
    let cfg = read_nodes(sb.root());
    assert!(cfg["client"]["ai_domains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == "api.openai.com"));

    // deny 互斥：把 example.com 移出 proxy 进 direct
    let (code, v) = sb.run_json(&["deny", "example.com", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["action"], "direct_domains");
    assert_eq!(v["changed"], serde_json::json!(["example.com"]));
    let cfg = read_nodes(sb.root());
    assert!(!cfg["client"]["proxy_domains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == "example.com"));
    assert!(cfg["client"]["direct_domains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == "example.com"));

    // 无效域名
    let (code, stdout, stderr) = sb.run(&["allow", "http://"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("没有有效域名"), "{combined}");

    // route list --json
    let (code, v) = sb.run_json(&["route", "list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert!(v["proxy_domains"].is_array());
    assert_eq!(v["ai_node"], "proxy");
    assert_eq!(v["apple_cn_direct"], true);
    assert_eq!(v["ai_group"], true);
    assert_eq!(v["auto_group"], true);

    // route rm --json
    let (code, v) = sb.run_json(&["route", "rm", "example.com", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["action"], "rm");
    assert_eq!(v["removed"], serde_json::json!(["example.com"]));
    let cfg = read_nodes(sb.root());
    assert!(!cfg["client"]["direct_domains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == "example.com"));

    // route clear --kind all 与 rm 的 all 一致：清 proxy+direct+ai
    let (code, v) = sb.run_json(&["route", "clear", "--kind", "all", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["action"], "clear");
    let removed: Vec<String> = v["removed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect();
    assert!(removed.contains(&"googleapis.cn".to_string()));
    assert!(removed.contains(&"gstatic.com".to_string()));
    assert!(removed.contains(&"api.openai.com".to_string()));
    let cfg = read_nodes(sb.root());
    for key in ["proxy_domains", "direct_domains", "ai_domains"] {
        assert!(
            cfg["client"][key]
                .as_array()
                .map(|a| a.is_empty())
                .unwrap_or(true),
            "{key} 应已清空：{}",
            cfg["client"][key]
        );
    }

    // 再次 clear：空名单
    let (code, v) = sb.run_json(&["route", "clear", "--kind", "all", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert!(v["removed"].as_array().unwrap().is_empty());
    assert_eq!(v["code"], 0);
}

#[test]
fn process_commands() {
    let sb = Sandbox::new();

    let (code, v) = sb.run_json(&["process", "list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["proxy_processes"], serde_json::json!([]));
    assert_eq!(v["direct_processes"], serde_json::json!([]));

    let (code, v) = sb.run_json(&["process", "allow", "Telegram", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["action"], "proxy_processes");
    assert_eq!(v["changed"], serde_json::json!(["Telegram"]));
    assert_eq!(v["unchanged"], serde_json::json!([]));

    // 互斥
    let (code, v) = sb.run_json(&["process", "deny", "Telegram", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["action"], "direct_processes");
    assert_eq!(v["changed"], serde_json::json!(["Telegram"]));
    let cfg = read_nodes(sb.root());
    assert!(cfg["client"]["proxy_processes"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(cfg["client"]["direct_processes"], serde_json::json!(["Telegram"]));

    let (code, v) = sb.run_json(&["process", "rm", "Telegram", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["action"], "rm");
    assert_eq!(v["removed"], serde_json::json!(["Telegram"]));

    // 重复 allow 后再 clear
    let (code, _) = sb.run_json(&["process", "allow", "QQ", "WeChat", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    let (code, v) = sb.run_json(&["process", "clear", "--kind", "proxy", "--no-gen", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["action"], "clear");
    let removed: Vec<String> = v["removed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect();
    assert_eq!(removed.len(), 2);

    let (code, stdout, stderr) = sb.run(&["process", "allow"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("没有有效的进程名"), "{combined}");
}

#[test]
fn allow_ai_and_gen_apply_in_one_shot() {
    let sb = Sandbox::new();
    // 不传 --no-gen：内核未运行时 apply 应校验并写好配置，返回 0
    let (code, v) = sb.run_json(&["allow", "special.example", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["changed"], serde_json::json!(["special.example"]));
    assert_eq!(v["code"], 0);
    assert_eq!(v["ok"], true);
    assert!(sb.root().join("runtime/config.json").exists());
}

// --------------------------------------------------------------------------- explain

#[test]
fn explain_no_dns_json() {
    let sb = Sandbox::new();
    // 先生成运行时规则集（runtime/rulesets/pc-proxy-domains.json），explain 依赖它做 rule-set match
    let (code, stdout, stderr) = sb.run(&["gen"]);
    assert_eq!(code, 0, "gen failed: stdout={stdout} stderr={stderr}");

    // 命中显式规则（默认 proxy_domains 里有 gstatic.com）
    let (code, v) = sb.run_json(&["explain", "--no-dns", "--json", "www.gstatic.com"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert!(v["exit"].as_str().unwrap().contains("n1"));
    let r = &v["results"][0];
    assert_eq!(r["domain"], "www.gstatic.com");
    assert_eq!(r["matched"], true);
    assert!(r["rule_index"].is_number());
    assert_eq!(r["outbound"], "proxy");
    assert!(r["resolved_ips"].as_array().unwrap().is_empty());
    assert!(v["results"][0].get("verdict").is_some());

    // 未命中：默认 final
    let (code, v) = sb.run_json(&["explain", "--no-dns", "--json", "nomatch.example"]);
    assert_eq!(code, 0);
    let r = &v["results"][0];
    assert_eq!(r["matched"], false);
    assert!(r["rule_index"].is_null());
    assert!(r["verdict"].as_str().unwrap().contains("默认 final"));

    // 人类输出
    let (code, stdout, _) = sb.run(&["explain", "--no-dns", "www.gstatic.com"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("=== www.gstatic.com ==="), "{stdout}");
    assert!(stdout.contains("命中规则 #"), "{stdout}");
    assert!(stdout.contains("DNS："), "{stdout}");
}

// --------------------------------------------------------------------------- AI

#[test]
fn ai_config_json() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["ai-config", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["provider"], "openai");
    assert_eq!(v["has_api_key"], false);
    assert_eq!(v["configured"], false);

    // 设置模型与 key，--json 绝不回显明文
    let (code, v) = sb.run_json(&[
        "ai-config",
        "--model",
        "gpt-4o-mini",
        "--api-key",
        "sk-test-secret-123456",
        "--json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(v["model"], "gpt-4o-mini");
    assert_eq!(v["has_api_key"], true);
    let text = serde_json::to_string(&v).unwrap();
    assert!(!text.contains("sk-test-secret-123456"), "plaintext key leaked: {text}");
    assert!(text.contains("•") || text.contains("*") || v["api_key_masked"].is_string());
    // nodes.json 权限 0600
    let mode = fs::metadata(sb.root().join("nodes.json")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn ask_no_llm_json() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["ask", "--no-llm", "--json", "现在状态怎么样"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["used_llm"], false);
    assert!(v["answer"].as_str().is_some());
    assert!(v["actions"].is_array());
}

// --------------------------------------------------------------------------- mcp

#[test]
fn mcp_stdio_handshake() {
    let sb = Sandbox::new();
    let mut child = sb
        .cmd(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}
            })
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        )
        .unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(lines.len() >= 2, "stdout: {stdout}");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "umbra");
    assert_eq!(lines[1]["id"], 2);
    let tools = lines[1]["result"]["tools"].as_array().unwrap();
    assert!(!tools.is_empty());
    assert!(tools.iter().any(|t| t.get("name").is_some()));
}

// --------------------------------------------------------------------------- backup / restore / snapshot

#[test]
fn backup_restore_list_json() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["backup", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    let path = v["path"].as_str().unwrap().to_string();
    assert!(Path::new(&path).exists());
    let files: Vec<String> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect();
    assert!(files.iter().any(|f| f == "nodes.json"), "{files:?}");

    let (code, v) = sb.run_json(&["restore", "--list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert!(!v["backups"].as_array().unwrap().is_empty());

    // 改坏 nodes.json 后 restore 还原
    fs::write(sb.root().join("nodes.json"), r#"{"nodes":[],"active":"hacked"}"#).unwrap();
    let (code, stdout, stderr) = sb.run(&["restore", "unrelated-file.tar.gz"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("找不到备份文件"), "{combined}");

    let name = Path::new(&path).file_name().unwrap().to_string_lossy().to_string();
    let (code, v) = sb.run_json(&["restore", &name, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    let cfg = read_nodes(sb.root());
    assert_eq!(cfg["active"], "n1");
    assert_eq!(cfg["nodes"].as_array().unwrap().len(), 2);
}

#[test]
fn snapshot_create_list_verify() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["snapshot", "create", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["version"], "0.4.2");
    let snap_path = v["path"].as_str().unwrap().to_string();
    assert!(Path::new(&snap_path).exists());

    let (code, v) = sb.run_json(&["snapshot", "list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert!(!v["snapshots"].as_array().unwrap().is_empty());

    let name = Path::new(&snap_path).file_name().unwrap().to_string_lossy().to_string();
    let (code, v) = sb.run_json(&["snapshot", "verify", &name, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
}

// --------------------------------------------------------------------------- sub

#[test]
fn sub_local_lifecycle() {
    let sb = Sandbox::new();
    // 本地订阅文件（明文 uri 列表）
    let sub_file = sb.root().join("local-sub.txt");
    fs::write(
        &sub_file,
        "trojan://pw@1.2.3.4:443?sni=example.com#LocalA\nvless://11111111-1111-1111-1111-111111111111@5.6.7.8:443?security=tls#LocalB\n",
    )
    .unwrap();
    let url = sub_file.to_string_lossy().to_string();

    // 只登记，不立即拉取（不触发探针网络）
    let (code, stdout, stderr) = sb.run(&["sub", "add", &url, "--name", "demo", "--no-update"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("已添加订阅"), "{stdout}");

    let (code, stdout, _) = sb.run(&["sub", "list"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("demo"), "{stdout}");

    let (code, stdout, _) = sb.run(&["sub", "show", "demo"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("demo"), "{stdout}");

    let (code, stdout, stderr) = sb.run(&["sub", "rm", "demo"]);
    assert_eq!(code, 1);
    assert!(stderr.contains("--yes") || stdout.contains("确认"), "stderr={stderr}");

    let (code, stdout, _) = sb.run(&["sub", "rm", "demo", "--yes"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("已删除订阅"), "{stdout}");

    let (code, stdout, _) = sb.run(&["sub", "list"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("还没有订阅"), "{stdout}");
}

// --------------------------------------------------------------------------- misc

#[test]
fn stats_json_and_log_trim_json() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["stats", "--json"]);
    assert_eq!(code, 0);
    assert!(v["samples"].is_array());

    let (code, v) = sb.run_json(&["log-trim", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["dry_run"], false);
    assert!(v["cap"].as_u64().unwrap() > 0);

    // 没有日志时 log --errors 报错
    let (code, stdout, stderr) = sb.run(&["log", "--errors"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("没有日志"), "{combined}");
}

#[test]
fn helper_status_json_shape() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["helper", "status", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    for k in ["installed", "running", "socket"] {
        assert!(v.get(k).is_some(), "missing {k}");
    }
}

#[test]
fn doctor_json_contract() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["doctor", "--json"]);
    assert!(code == 0 || code == 1, "code={code}");
    assert!(v.get("ok").is_some());
    assert!(v["problems"].is_number());
    assert!(v["checks"].is_array());
}

#[test]
fn disable_enable_rm_nodes() {
    let sb = Sandbox::new();
    let (code, stdout, _) = sb.run(&["disable", "n1"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("已停用 n1"), "{stdout}");
    let cfg = read_nodes(sb.root());
    assert_eq!(cfg["active"], "n2");
    assert_eq!(cfg["nodes"][0]["disabled"], true);
    // 停用后的节点不在 enabled 列表
    let (code, stdout, _) = sb.run(&["enable", "n1"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("已启用 n1"));
    let cfg = read_nodes(sb.root());
    assert_eq!(cfg["nodes"][0]["disabled"], false);

    let (code, stdout, stderr) = sb.run(&["rm", "n2"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("--yes"), "{combined}");
    let (code, stdout, _) = sb.run(&["rm", "n2", "--yes"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("已删除 n2"));
    let cfg = read_nodes(sb.root());
    assert_eq!(cfg["nodes"].as_array().unwrap().len(), 1);

    let (code, stdout, stderr) = sb.run(&["disable", "nope"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("没有节点 nope"), "{combined}");
}

#[test]
fn mode_without_core_errors() {
    let sb = Sandbox::new();
    let (code, v) = sb.run_json(&["mode", "--json"]);
    assert_eq!(code, 1);
    assert_eq!(v["ok"], false);
    assert!(v["mode"].is_null());
    assert_eq!(v["error"], "内核未运行");
    let (code, stdout, stderr) = sb.run(&["mode", "rule"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("内核未运行"), "{combined}");
}

#[test]
fn switch_without_core_errors() {
    let sb = Sandbox::new();
    let (code, stdout, stderr) = sb.run(&["switch", "n2"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("内核未运行"), "{combined}");
    let (code, stdout, stderr) = sb.run(&["switch", "ghost"]);
    assert_eq!(code, 1);
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("没有节点 ghost"), "{combined}");
    // ai 分组可离线写配置
    let (code, v) = sb.run_json(&["switch", "--group", "ai", "n2", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(v["ok"], true);
    assert_eq!(v["group"], "ai");
    assert!(v["delay"].is_null());
    let cfg = read_nodes(sb.root());
    assert_eq!(cfg["client"]["ai_node"], "n2");
}

#[test]
fn down_when_stopped_is_noop() {
    let sb = Sandbox::new();
    let (code, _, _) = sb.run(&["down"]);
    assert_eq!(code, 0);
}

#[test]
fn sysproxy_and_dns_state_use_fake_networksetup() {
    let sb = Sandbox::new();
    let (code, stdout, _) = sb.run(&["sysproxy", "state"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("Wi-Fi: 关闭"), "{stdout}");

    let (code, stdout, _) = sb.run(&["dns", "state"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("Wi-Fi"), "{stdout}");
    assert!(stdout.contains("系统默认"), "{stdout}");

    let (code, stdout, _) = sb.run(&["repair"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("DNS 正常，无需修复"), "{stdout}");
}

#[test]
fn autostart_runs_up_when_stopped() {
    let sb = Sandbox::new();
    // fake core exit 0 → start_core_try 会等不到 API 就绪？不：fake core 跑 run 后立刻退出 → 失败 die
    // 只验证 autostart 到达 up 路径（或干净失败），不挂死。
    let (code, stdout, stderr) = sb.run(&["autostart"]);
    assert!(code == 0 || code == 1, "code={code}");
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("内核已启动")
            || combined.contains("未运行")
            || combined.contains('✘')
            || combined.contains("内核启动即退出"),
        "stdout={stdout} stderr={stderr}"
    );
}

#[test]
fn sigpipe_pipe_head_no_panic() {
    let sb = Sandbox::new();
    // 用 shell 管道把 status 输出接到 head -1；不应出现 Rust panic traceback。
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg(format!(
            "{} status --json 2>&1 | /usr/bin/head -1",
            env!("CARGO_BIN_EXE_umbra")
        ))
        .current_dir(sb.root())
        .env("UMBRA_ROOT", sb.root())
        .env_remove("UMBRA_HOME")
        .env("HOME", &sb.home)
        .env("PATH", &sb.fakebin)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!text.contains("panicked"), "{text}");
    assert!(text.contains('{'), "{text}");
}

#[test]
fn unknown_command_exits_2() {
    let sb = Sandbox::new();
    let (code, _, stderr) = sb.run(&["nope"]);
    assert_eq!(code, 2);
    assert!(!stderr.contains("panicked"));
}

#[test]
fn help_exits_zero() {
    let sb = Sandbox::new();
    let (code, stdout, _) = sb.run(&["--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("watchdog"));
    assert!(stdout.contains("monitor-vps"));
}
