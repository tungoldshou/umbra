//! 规则集管理：下载上游 `.srs` 并校验，失效时回退 `geosite.db`/`geoip.db` 导出，
//! 体积骤降时提示；内核运行时检测 fswatch 换载结果。

use crate::util::{die, err_msg, info, json_line, ok, out, warn};
use proxyctl_core::apply;
use proxyctl_core::config;
use proxyctl_core::io_utils::{atomic_write, run_cmd};
use proxyctl_core::Paths;
use proxyctl_sys::platform::SystemRunner;
use proxyctl_sys::proc;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct RulesArgs {
    pub action: String,
    pub json: bool,
}

const SOURCES: &[(&str, &[&str])] = &[
    (
        "geosite-private",
        &[
            "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/private.srs",
            "https://github.com/SagerNet/sing-geosite/releases/latest/download/geosite-private.srs",
        ],
    ),
    (
        "geosite-gfw",
        &["https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/gfw.srs"],
    ),
    (
        "geosite-cn",
        &[
            "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/cn.srs",
            "https://github.com/SagerNet/sing-geosite/releases/latest/download/geosite-cn.srs",
        ],
    ),
    (
        "geoip-cn",
        &[
            "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geoip/cn.srs",
            "https://github.com/SagerNet/sing-geoip/releases/latest/download/geoip-cn.srs",
        ],
    ),
    (
        "geosite-category-ads-all",
        &[
            "https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/sing/geo/geosite/category-ads-all.srs",
            "https://github.com/SagerNet/sing-geosite/releases/latest/download/geosite-category-ads-all.srs",
        ],
    ),
];

const DB_URLS: &[(&str, &str)] = &[
    (
        "geosite",
        "https://github.com/SagerNet/sing-geosite/releases/latest/download/geosite.db",
    ),
    (
        "geoip",
        "https://github.com/SagerNet/sing-geoip/releases/latest/download/geoip.db",
    ),
];

/// `.srs` 基本校验：大于 100 字节且以 `SRS` 开头。
pub fn srs_ok(p: &Path) -> bool {
    let Ok(meta) = fs::metadata(p) else {
        return false;
    };
    if !meta.is_file() || meta.len() <= 100 {
        return false;
    }
    let Ok(mut f) = fs::File::open(p) else {
        return false;
    };
    let mut head = [0u8; 3];
    f.read_exact(&mut head).is_ok() && &head == b"SRS"
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

trait RulesBackend {
    fn fetch(&self, url: &str, dest: &Path, proxy: Option<&str>, timeout_secs: u64) -> bool;
    fn download_db(&self, url: &str, dest: &Path, proxy: Option<&str>) -> Result<(), String>;
    fn export_db(&self, core: &Path, kind: &str, cat: &str, db: &Path, out: &Path) -> (i32, String);
    fn compile_ruleset(&self, core: &Path, src: &Path, out: &Path) -> (i32, String);
    fn running_pid(&self, paths: &Paths) -> Option<u32>;
    fn dynamic_rule_sets(&self, paths: &Paths, cfg: &Value) -> bool;
    fn log_size(&self, paths: &Paths) -> u64;
    fn wait_reload(
        &self,
        paths: &Paths,
        tags: &[String],
        offset: u64,
        timeout_secs: f64,
    ) -> BTreeMap<String, String>;
}

struct RealBackend;

fn http_download(
    url: &str,
    dest: &Path,
    proxy: Option<&str>,
    timeout_secs: u64,
) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(format!("proxyctl/{}", proxyctl_core::VERSION));
    if let Some(p) = proxy {
        if let Ok(px) = reqwest::Proxy::all(p) {
            builder = builder.proxy(px);
        }
    } else if let Ok(u) = url::Url::parse(url) {
        if matches!(
            u.host_str(),
            Some("localhost") | Some("127.0.0.1") | Some("::1")
        ) {
            builder = builder.no_proxy();
        }
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let mut resp = client.get(url).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let mut f = fs::File::create(dest).map_err(|e| e.to_string())?;
    let mut buf = [0u8; 65536];
    loop {
        let n = resp.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl RulesBackend for RealBackend {
    fn fetch(&self, url: &str, dest: &Path, proxy: Option<&str>, timeout_secs: u64) -> bool {
        http_download(url, dest, proxy, timeout_secs).is_ok()
    }

    fn download_db(&self, url: &str, dest: &Path, proxy: Option<&str>) -> Result<(), String> {
        http_download(url, dest, proxy, 300)
    }

    fn export_db(&self, core: &Path, kind: &str, cat: &str, db: &Path, out: &Path) -> (i32, String) {
        run_cmd(
            &[
                core.to_string_lossy().to_string(),
                kind.to_string(),
                "export".to_string(),
                cat.to_string(),
                "-f".to_string(),
                db.to_string_lossy().to_string(),
                "-o".to_string(),
                out.to_string_lossy().to_string(),
            ],
            180,
        )
    }

    fn compile_ruleset(&self, core: &Path, src: &Path, out: &Path) -> (i32, String) {
        run_cmd(
            &[
                core.to_string_lossy().to_string(),
                "rule-set".to_string(),
                "compile".to_string(),
                src.to_string_lossy().to_string(),
                "-o".to_string(),
                out.to_string_lossy().to_string(),
            ],
            180,
        )
    }

    fn running_pid(&self, paths: &Paths) -> Option<u32> {
        proc::running_pid(paths, &SystemRunner)
    }

    fn dynamic_rule_sets(&self, paths: &Paths, cfg: &Value) -> bool {
        proxyctl_core::render::dynamic_rule_sets(paths, cfg)
    }

    fn log_size(&self, paths: &Paths) -> u64 {
        proxyctl_core::log_parse::log_size(paths)
    }

    fn wait_reload(
        &self,
        paths: &Paths,
        tags: &[String],
        offset: u64,
        timeout_secs: f64,
    ) -> BTreeMap<String, String> {
        apply::wait_ruleset_reload(paths, tags, offset, timeout_secs, &apply::RealEnv)
    }
}

#[derive(Debug, Default, Clone)]
struct RulesOutcome {
    updated: Vec<String>,
    failed: Vec<String>,
    sizes: BTreeMap<String, u64>,
    reloaded: bool,
    reload_errors: BTreeMap<String, String>,
    #[allow(dead_code)]
    warnings: Vec<String>,
}

impl RulesOutcome {
    fn ok(&self) -> bool {
        !self.updated.is_empty() && self.reload_errors.is_empty()
    }

    fn to_json(&self) -> Value {
        json!({
            "ok": self.ok(),
            "updated": self.updated,
            "failed": self.failed,
            "sizes": self.sizes,
            "reloaded": self.reloaded,
            "reload_errors": self.reload_errors,
        })
    }
}

/// 回退：从 `geosite.db` / `geoip.db` 导出分类再编译成 `.srs`。
fn rules_from_db(
    backend: &dyn RulesBackend,
    core: &Path,
    d: &Path,
    tags: &[String],
    proxy: Option<&str>,
    emit: bool,
    warnings: &mut Vec<String>,
) -> Vec<String> {
    let mut kinds: BTreeSet<String> = BTreeSet::new();
    for t in tags {
        if let Some((kind, _)) = t.split_once('-') {
            kinds.insert(kind.to_string());
        }
    }
    let tmp = match tempfile::Builder::new().prefix("proxyctl-rules-").tempdir() {
        Ok(t) => t,
        Err(e) => {
            let msg = format!("创建临时目录失败：{e}");
            if emit {
                warn(&msg);
            }
            warnings.push(msg);
            return Vec::new();
        }
    };
    let td = tmp.path();
    let mut dbs: BTreeMap<String, PathBuf> = BTreeMap::new();
    for kind in &kinds {
        let Some(url) = DB_URLS
            .iter()
            .find(|(k, _)| *k == kind.as_str())
            .map(|(_, u)| *u)
        else {
            let msg = format!("未知规则集类型：{kind}");
            if emit {
                warn(&msg);
            }
            warnings.push(msg);
            return Vec::new();
        };
        let p = td.join(format!("{kind}.db"));
        let res = backend.download_db(url, &p, proxy);
        let size_ok = fs::metadata(&p).map(|m| m.len() >= 1_000_000).unwrap_or(false);
        if res.is_err() || !size_ok {
            let why = match res {
                Ok(()) => "文件过小或缺失".to_string(),
                Err(e) => e,
            };
            let msg = format!("{kind}.db 下载失败：{why}");
            if emit {
                warn(&msg);
            }
            warnings.push(msg);
            return Vec::new();
        }
        dbs.insert(kind.clone(), p);
    }
    let mut done = Vec::new();
    for tag in tags {
        let Some((kind, cat)) = tag.split_once('-') else {
            continue;
        };
        let Some(db) = dbs.get(kind) else {
            continue;
        };
        let src = td.join(format!("{tag}.json"));
        let dst = td.join(format!("{tag}.srs"));
        let (rc, o) = backend.export_db(core, kind, cat, db, &src);
        if rc != 0 || !src.exists() {
            let msg = format!(
                "{tag}：{kind}.db 导出失败（rc={rc}）：{}",
                truncate(&o, 160)
            );
            if emit {
                warn(&msg);
            }
            warnings.push(msg);
            continue;
        }
        let (rc, o) = backend.compile_ruleset(core, &src, &dst);
        if rc != 0 || !srs_ok(&dst) {
            let msg = format!(
                "{tag}：rule-set compile 失败（rc={rc}）：{}",
                truncate(&o, 160)
            );
            if emit {
                warn(&msg);
            }
            warnings.push(msg);
            continue;
        }
        let target = d.join(format!("{tag}.srs"));
        let old_size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        let bytes = match fs::read(&dst) {
            Ok(b) => b,
            Err(e) => {
                let msg = format!("{tag}：读取编译结果失败：{e}");
                if emit {
                    warn(&msg);
                }
                warnings.push(msg);
                continue;
            }
        };
        if let Err(e) = atomic_write(&target, &bytes, 0o644) {
            let msg = format!("{tag}：写入 {tag}.srs 失败：{e}");
            if emit {
                warn(&msg);
            }
            warnings.push(msg);
            continue;
        }
        let new_size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        if emit {
            ok(&format!("{tag}.srs 已从 {kind}.db 导出（{new_size} B）"));
        }
        if old_size > 0 && new_size * 2 < old_size {
            let msg = format!(
                "{tag}.srs 从 {old_size} B 缩到 {new_size} B，上游列表更窄；想保留旧覆盖先备份 {tag}.srs"
            );
            if emit {
                warn(&msg);
            }
            warnings.push(msg);
        }
        done.push(tag.to_string());
    }
    done
}

fn rules_update_with(
    paths: &Paths,
    cfg: &Value,
    backend: &dyn RulesBackend,
    json: bool,
) -> RulesOutcome {
    let emit = !json;
    let core = config::core_path(paths, cfg);
    let d = paths.assets_srss_dir();
    let _ = fs::create_dir_all(&d);
    let running = backend.running_pid(paths).is_some();
    let proxy = if running {
        Some(format!(
            "http://127.0.0.1:{}",
            config::eff_port(paths, cfg)
        ))
    } else {
        None
    };
    let mut swapped: Vec<String> = Vec::new();
    let mut sizes: BTreeMap<String, u64> = BTreeMap::new();
    let mut log_from: Option<u64> = None;
    let mut failed: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for (tag, urls) in SOURCES {
        let tmp = d.join(format!("{tag}.srs.new"));
        let mut got = false;
        for url in *urls {
            let fetched = backend.fetch(url, &tmp, proxy.as_deref(), 60);
            if fetched && srs_ok(&tmp) {
                let size = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
                if log_from.is_none() && running {
                    log_from = Some(backend.log_size(paths));
                }
                if let Err(e) = fs::rename(&tmp, d.join(format!("{tag}.srs"))) {
                    let msg = format!("{tag}：替换 {tag}.srs 失败：{e}");
                    if emit {
                        warn(&msg);
                    }
                    warnings.push(msg);
                    let _ = fs::remove_file(&tmp);
                    continue;
                }
                swapped.push(tag.to_string());
                sizes.insert(tag.to_string(), size);
                if emit {
                    ok(&format!("{tag}.srs 已更新（{size} B）"));
                }
                got = true;
                break;
            }
            let _ = fs::remove_file(&tmp);
        }
        if !got {
            failed.push(tag.to_string());
        }
    }

    let db_candidates: Vec<String> = failed
        .iter()
        .filter(|t| t.as_str() != "geosite-gfw")
        .cloned()
        .collect();
    if !db_candidates.is_empty() {
        if !core.exists() {
            if emit {
                warn(&format!(
                    "直链下载失败（{}），且内核缺失，无法用 geo db 导出；先 proxyctl setup",
                    db_candidates.join(", ")
                ));
            }
        } else {
            if emit {
                info(&format!(
                    "直链不可用，回退到 geo db 导出：{}",
                    db_candidates.join(", ")
                ));
            }
            if log_from.is_none() && running {
                log_from = Some(backend.log_size(paths));
            }
            let done = rules_from_db(
                backend,
                &core,
                &d,
                &db_candidates,
                proxy.as_deref(),
                emit,
                &mut warnings,
            );
            for t in &done {
                let p = d.join(format!("{t}.srs"));
                if let Ok(m) = fs::metadata(&p) {
                    sizes.insert(t.clone(), m.len());
                }
            }
            swapped.extend(done.iter().cloned());
            failed.retain(|t| !done.contains(t));
            if !failed.is_empty() && emit {
                warn(&format!("这些规则集仍未更新：{}", failed.join(", ")));
            }
        }
    }
    if !d.join("geosite-gfw.srs").exists() {
        let msg = "geosite-gfw.srs 缺失；请检查网络或从 v2rayN 的 bin/srss 复制";
        if emit {
            warn(msg);
        }
        warnings.push(msg.to_string());
    }

    let mut reloaded = false;
    let mut reload_errors: BTreeMap<String, String> = BTreeMap::new();
    if !swapped.is_empty() && running && backend.dynamic_rule_sets(paths, cfg) {
        let offset = log_from.unwrap_or_else(|| backend.log_size(paths));
        let errs = backend.wait_reload(paths, &swapped, offset, 1.2);
        reload_errors = errs.into_iter().filter(|(_, e)| !e.is_empty()).collect();
        reloaded = reload_errors.is_empty();
    }
    RulesOutcome {
        updated: swapped,
        failed,
        sizes,
        reloaded,
        reload_errors,
        warnings,
    }
}

fn cmd_rules_with_backend(paths: &Paths, args: &RulesArgs, backend: &dyn RulesBackend) -> i32 {
    if args.action != "update" {
        return die("用法：proxyctl rules update");
    }
    let cfg = match config::load_cfg(paths, false) {
        Ok(c) => c,
        Err(e) => return die(&e.to_string()),
    };
    let outcome = rules_update_with(paths, &cfg, backend, args.json);
    if args.json {
        out(&json_line(&outcome.to_json()));
        return 0;
    }
    if outcome.updated.is_empty() {
        warn("没有规则集被更新");
        return 0;
    }
    let running = backend.running_pid(paths).is_some();
    if !running {
        info("规则集更新完成；内核没在跑，proxyctl up 后用新的规则集");
        return 0;
    }
    if !backend.dynamic_rule_sets(paths, &cfg) {
        info("内核版本较老，不支持本地规则集热换载；跑 proxyctl apply --restart 让新规则集生效");
        return 0;
    }
    if !outcome.reload_errors.is_empty() {
        for (tag, e) in &outcome.reload_errors {
            let first = e.lines().next().unwrap_or("未知错误");
            err_msg(&format!("{tag} 换载失败：{first}"));
        }
        warn("内核可能仍在用旧规则；必要时 proxyctl apply --restart");
        return 0;
    }
    ok(&format!("内核已换载（没重启）：{}", outcome.updated.join("、")));
    0
}

/// `proxyctl rules update`。
pub fn cmd_rules(paths: &Paths, args: &RulesArgs) -> i32 {
    cmd_rules_with_backend(paths, args, &RealBackend)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    fn setup_root() -> (tempfile::TempDir, Paths) {
        let td = tempfile::tempdir().unwrap();
        let paths = Paths::new(td.path());
        fs::create_dir_all(paths.runtime_dir()).unwrap();
        fs::create_dir_all(paths.assets_srss_dir()).unwrap();
        (td, paths)
    }

    struct FakeBackend {
        fetch_ok: bool,
        fetch_bad: bool,
        running: Option<u32>,
        dynamic: bool,
        reload_errs: BTreeMap<String, String>,
        fetch_calls: RefCell<Vec<String>>,
        db_calls: RefCell<Vec<String>>,
        export_calls: RefCell<Vec<String>>,
        compile_calls: RefCell<Vec<String>>,
        wait_calls: RefCell<Vec<Vec<String>>>,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self {
                fetch_ok: true,
                fetch_bad: false,
                running: Some(4242),
                dynamic: true,
                reload_errs: BTreeMap::new(),
                fetch_calls: RefCell::new(Vec::new()),
                db_calls: RefCell::new(Vec::new()),
                export_calls: RefCell::new(Vec::new()),
                compile_calls: RefCell::new(Vec::new()),
                wait_calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl RulesBackend for FakeBackend {
        fn fetch(&self, url: &str, dest: &Path, _proxy: Option<&str>, _timeout_secs: u64) -> bool {
            self.fetch_calls.borrow_mut().push(url.to_string());
            if !self.fetch_ok {
                return false;
            }
            if let Some(parent) = dest.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if self.fetch_bad {
                let _ = fs::write(dest, b"not-an-srs");
            } else {
                let mut data = b"SRS\x02".to_vec();
                data.extend(std::iter::repeat(b'x').take(200));
                let _ = fs::write(dest, data);
            }
            true
        }

        fn download_db(&self, url: &str, dest: &Path, _proxy: Option<&str>) -> Result<(), String> {
            self.db_calls.borrow_mut().push(url.to_string());
            let data = vec![b'd'; 1_100_000];
            fs::write(dest, data).map_err(|e| e.to_string())
        }

        fn export_db(
            &self,
            _core: &Path,
            kind: &str,
            cat: &str,
            _db: &Path,
            out: &Path,
        ) -> (i32, String) {
            self.export_calls
                .borrow_mut()
                .push(format!("{kind}-{cat}"));
            let _ = fs::write(out, "{\"version\":2,\"rules\":[]}");
            (0, String::new())
        }

        fn compile_ruleset(&self, _core: &Path, _src: &Path, out: &Path) -> (i32, String) {
            self.compile_calls.borrow_mut().push(
                out.file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
            );
            let mut data = b"SRS\x02".to_vec();
            data.extend(std::iter::repeat(b'x').take(200));
            let _ = fs::write(out, data);
            (0, String::new())
        }

        fn running_pid(&self, _paths: &Paths) -> Option<u32> {
            self.running
        }

        fn dynamic_rule_sets(&self, _paths: &Paths, _cfg: &Value) -> bool {
            self.dynamic
        }

        fn log_size(&self, _paths: &Paths) -> u64 {
            0
        }

        fn wait_reload(
            &self,
            _paths: &Paths,
            tags: &[String],
            _offset: u64,
            _timeout_secs: f64,
        ) -> BTreeMap<String, String> {
            self.wait_calls.borrow_mut().push(tags.to_vec());
            self.reload_errs.clone()
        }
    }

    fn write_core(paths: &Paths) {
        let p = paths.root().join("bin").join("sing-box");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "#!/bin/sh\nexit 0\n").unwrap();
    }

    #[test]
    fn srs_ok_checks_magic_and_size() {
        let td = tempfile::tempdir().unwrap();
        let p = td.path().join("x.srs");
        assert!(!srs_ok(&p));
        fs::write(&p, b"SRS\x02").unwrap();
        assert!(!srs_ok(&p));
        let mut short = b"SRS\x02".to_vec();
        short.extend(std::iter::repeat(b'x').take(50));
        fs::write(&p, &short).unwrap();
        assert!(!srs_ok(&p));
        let bad = vec![b'x'; 200];
        fs::write(&p, &bad).unwrap();
        assert!(!srs_ok(&p));
        let mut exact = b"SRS".to_vec();
        exact.extend(std::iter::repeat(b'x').take(97));
        assert_eq!(exact.len(), 100);
        fs::write(&p, &exact).unwrap();
        assert!(!srs_ok(&p));
        let mut good = b"SRS\x02".to_vec();
        good.extend(std::iter::repeat(b'x').take(200));
        fs::write(&p, &good).unwrap();
        assert!(srs_ok(&p));
    }

    #[test]
    fn direct_update_success_and_reload() {
        let (_td, paths) = setup_root();
        let cfg = config::default_cfg();
        write_core(&paths);
        let fake = FakeBackend::new();
        let outcome = rules_update_with(&paths, &cfg, &fake, false);
        assert!(outcome.ok());
        assert_eq!(
            outcome.updated,
            vec![
                "geosite-private",
                "geosite-gfw",
                "geosite-cn",
                "geoip-cn",
                "geosite-category-ads-all"
            ]
        );
        assert!(outcome.failed.is_empty());
        assert!(outcome.reloaded);
        assert!(outcome.reload_errors.is_empty());
        let waits = fake.wait_calls.borrow();
        assert_eq!(waits.len(), 1);
        assert_eq!(waits[0], outcome.updated);
        assert!(fake.export_calls.borrow().is_empty());
        assert_eq!(fake.fetch_calls.borrow().len(), 5);
        for tag in &outcome.updated {
            let p = paths.assets_srss_dir().join(format!("{tag}.srs"));
            assert!(srs_ok(&p), "{} 应为有效 srs", p.display());
            assert_eq!(
                outcome.sizes.get(tag).copied(),
                Some(fs::metadata(&p).unwrap().len())
            );
        }
        assert!(!paths
            .assets_srss_dir()
            .join("geosite-private.srs.new")
            .exists());
    }

    #[test]
    fn fallback_db_export_warns_on_size_drop() {
        let (_td, paths) = setup_root();
        let cfg = config::default_cfg();
        write_core(&paths);
        let old = paths.assets_srss_dir().join("geosite-private.srs");
        let mut old_data = b"SRS\x02".to_vec();
        old_data.extend(std::iter::repeat(b'x').take(1200));
        fs::write(&old, &old_data).unwrap();

        let mut fake = FakeBackend::new();
        fake.fetch_ok = false;
        let outcome = rules_update_with(&paths, &cfg, &fake, false);
        assert!(outcome.ok());
        assert_eq!(
            outcome.updated,
            vec![
                "geosite-private",
                "geosite-cn",
                "geoip-cn",
                "geosite-category-ads-all"
            ]
        );
        assert_eq!(outcome.failed, vec!["geosite-gfw"]);
        assert!(outcome.reloaded);
        assert_eq!(fake.db_calls.borrow().len(), 2);
        assert!(fake
            .db_calls
            .borrow()
            .iter()
            .any(|u| u.ends_with("geosite.db")));
        assert!(fake
            .db_calls
            .borrow()
            .iter()
            .any(|u| u.ends_with("geoip.db")));
        assert_eq!(fake.export_calls.borrow().len(), 4);
        assert!(fake
            .export_calls
            .borrow()
            .iter()
            .any(|t| t == "geosite-private"));
        assert_eq!(fake.compile_calls.borrow().len(), 4);
        assert_eq!(fake.wait_calls.borrow().len(), 1);
        assert_eq!(fake.wait_calls.borrow()[0], outcome.updated);
        for tag in &outcome.updated {
            assert!(srs_ok(&paths.assets_srss_dir().join(format!("{tag}.srs"))));
        }
        assert!(!paths.assets_srss_dir().join("geosite-gfw.srs").exists());
        assert!(outcome
            .warnings
            .iter()
            .any(|w| w.contains("geosite-private.srs 从") && w.contains("缩到")));
        assert!(outcome
            .warnings
            .iter()
            .any(|w| w.contains("geosite-gfw.srs 缺失")));
        let json = outcome.to_json();
        assert_eq!(json["ok"], true);
        assert_eq!(json["reloaded"], true);
        assert_eq!(json["failed"], json!(["geosite-gfw"]));
        assert_eq!(
            json["sizes"]["geosite-private"].as_u64(),
            Some(fs::metadata(&old).unwrap().len())
        );
        assert!(json["reload_errors"].is_object());
    }

    #[test]
    fn invalid_srs_falls_back_and_gfw_never_created() {
        let (_td, paths) = setup_root();
        let cfg = config::default_cfg();
        write_core(&paths);
        let mut fake = FakeBackend::new();
        fake.fetch_bad = true;
        let outcome = rules_update_with(&paths, &cfg, &fake, true);
        assert_eq!(
            outcome.updated,
            vec![
                "geosite-private",
                "geosite-cn",
                "geoip-cn",
                "geosite-category-ads-all"
            ]
        );
        assert_eq!(outcome.failed, vec!["geosite-gfw"]);
        // geosite-private 有两个直链，坏内容会继续试下一个
        let fetches = fake.fetch_calls.borrow();
        let private_fetches = fetches
            .iter()
            .filter(|u| u.contains("geosite/private") || u.contains("geosite-private"))
            .count();
        assert_eq!(private_fetches, 2);
        assert!(!paths.assets_srss_dir().join("geosite-gfw.srs").exists());
        for tag in &outcome.updated {
            assert!(srs_ok(&paths.assets_srss_dir().join(format!("{tag}.srs"))));
        }
    }

    #[test]
    fn reload_failure_is_reported() {
        let (_td, paths) = setup_root();
        let cfg = config::default_cfg();
        write_core(&paths);
        let mut fake = FakeBackend::new();
        fake.reload_errs
            .insert("geosite-cn".to_string(), "bad rule-set".to_string());
        let outcome = rules_update_with(&paths, &cfg, &fake, false);
        assert!(!outcome.ok());
        assert!(!outcome.reloaded);
        assert_eq!(
            outcome.reload_errors.get("geosite-cn").map(|s| s.as_str()),
            Some("bad rule-set")
        );
        let json = outcome.to_json();
        assert_eq!(json["ok"], false);
        assert_eq!(json["reloaded"], false);
        assert_eq!(json["reload_errors"]["geosite-cn"], "bad rule-set");
    }

    #[test]
    fn rules_action_validation_and_json_command() {
        let (_td, paths) = setup_root();
        assert_eq!(
            cmd_rules(
                &paths,
                &RulesArgs {
                    action: "list".to_string(),
                    json: false,
                }
            ),
            1
        );
        fs::write(
            paths.nodes_json(),
            crate::util::json_pretty(&config::default_cfg()),
        )
        .unwrap();
        write_core(&paths);
        let fake = FakeBackend::new();
        let rc = cmd_rules_with_backend(
            &paths,
            &RulesArgs {
                action: "update".to_string(),
                json: true,
            },
            &fake,
        );
        assert_eq!(rc, 0);
        assert!(srs_ok(&paths.assets_srss_dir().join("geosite-cn.srs")));
        assert_eq!(fake.wait_calls.borrow().len(), 1);
    }
}
