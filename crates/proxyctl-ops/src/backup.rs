//! 备份/还原（数据）与版本快照/回滚（程序本体）。
//!
//! 备份只包含本地配置类文件，不打包内核日志与 cache.db；快照只包含 Rust 原生程序本体，
//! 绝不覆盖 `nodes.json` / `subs.json` / `runtime/` / `backups/`。

use crate::util::{die, fmt_bytes, info, json_line, json_pretty, now_iso, now_stamp, ok, warn};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use proxyctl_core::io_utils::{atomic_write, sha256_bytes};
use proxyctl_core::Paths;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

pub const BACKUP_KEEP: usize = 10;
pub const SNAPSHOT_KEEP: usize = 5;
pub const SNAPSHOT_META: &str = "snapshot.json";
const PROTECTED_PREFIXES: &[&str] = &["nodes.json", "subs.json", "runtime", "backups"];

#[derive(Debug, Clone, Default)]
pub struct BackupArgs {
    pub keep: Option<usize>,
    pub json: bool,
    pub quiet: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RestoreArgs {
    pub file: Option<String>,
    pub list: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SnapshotArgs {
    pub action: Option<String>,
    pub snapshot: Option<String>,
    pub json: bool,
}

// --------------------------------------------------------------------------- 数据备份

/// 备份包含的现有文件：nodes.json、subs.json 与 runtime 下配置类文件。
pub fn backup_items(paths: &Paths) -> Vec<PathBuf> {
    let mut items = Vec::new();
    for p in [paths.nodes_json(), paths.subs_json()] {
        if p.exists() {
            items.push(p);
        }
    }
    let runtime = paths.runtime_dir();
    for name in [
        "config.json",
        "overrides.json",
        "api_secret",
        "dns_backup.json",
        "sysproxy_backup.json",
        "stats.json",
    ] {
        let p = runtime.join(name);
        if p.exists() {
            items.push(p);
        }
    }
    items
}

/// 归档内相对路径：优先相对 ROOT；在 RUNTIME 内但不在 ROOT 下时记 `runtime/<name>`。
pub fn archive_rel(paths: &Paths, p: &Path) -> String {
    let root = paths.root();
    if let Ok(rel) = p.strip_prefix(root) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    let runtime = paths.runtime_dir();
    if let Ok(rel) = p.strip_prefix(&runtime) {
        return format!("runtime/{}", rel.to_string_lossy().replace('\\', "/"));
    }
    p.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 列出备份归档（按名称倒序，最新在前）。
pub fn backup_list(paths: &Paths) -> Vec<PathBuf> {
    let dir = paths.backups_dir();
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(&dir) else {
        return out;
    };
    for ent in entries.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.starts_with("proxyctl-") && name.ends_with(".tar.gz") {
            out.push(ent.path());
        }
    }
    out.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    out
}

pub fn create_backup_inner(
    paths: &Paths,
    keep: usize,
    quiet: bool,
) -> Result<(PathBuf, Vec<String>, u64, Vec<String>), String> {
    let items = backup_items(paths);
    if items.is_empty() {
        return Err("没有可归档的文件（先跑 proxyctl setup / import）".to_string());
    }
    let dir = paths.backups_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建备份目录失败：{e}"))?;
    let stamp = now_stamp();
    let mut dest = dir.join(format!("proxyctl-{stamp}.tar.gz"));
    let mut n = 1;
    while dest.exists() {
        dest = dir.join(format!("proxyctl-{stamp}-{n}.tar.gz"));
        n += 1;
    }
    let rels: Vec<String> = items.iter().map(|p| archive_rel(paths, p)).collect();
    let write_res = (|| -> std::io::Result<()> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&dest)?;
        let enc = GzEncoder::new(file, Compression::default());
        let mut builder = tar::Builder::new(enc);
        for (p, rel) in items.iter().zip(rels.iter()) {
            builder.append_path_with_name(p, rel)?;
        }
        let enc = builder.into_inner()?;
        let file = enc.finish()?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o600))?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&dest);
        return Err(format!("归档失败：{e}"));
    }
    let size = fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    let list = backup_list(paths);
    let old: Vec<PathBuf> = if list.len() > keep {
        list[keep..].to_vec()
    } else {
        Vec::new()
    };
    for p in &old {
        let _ = fs::remove_file(p);
    }
    let pruned: Vec<String> = old
        .iter()
        .filter_map(|p| p.file_name().map(|s| s.to_string_lossy().to_string()))
        .collect();
    if !quiet {
        ok(&format!(
            "已归档 {} 个文件 → {}（{}）",
            items.len(),
            archive_rel(paths, &dest),
            fmt_bytes(size as f64)
        ));
        if !old.is_empty() {
            info(&format!("清理旧归档 {} 份，保留最近 {} 份", old.len(), keep));
        }
    }
    Ok((dest, rels, size, pruned))
}

/// `proxyctl backup`：归档当前配置类文件并保留最近 keep 份。
pub fn cmd_backup(paths: &Paths, args: &BackupArgs) -> i32 {
    let keep = args.keep.filter(|k| *k > 0).unwrap_or(BACKUP_KEEP);
    match create_backup_inner(paths, keep, args.quiet) {
        Ok((dest, files, size, pruned)) => {
            if args.json && !args.quiet {
                let payload = json!({
                    "ok": true,
                    "path": dest.to_string_lossy(),
                    "files": files,
                    "size": size,
                    "pruned": pruned,
                });
                println!("{}", json_line(&payload));
            }
            0
        }
        Err(e) => die(&e),
    }
}

fn has_symlink_component(base: &Path, rest: &[String]) -> bool {
    let mut acc = base.to_path_buf();
    for c in rest {
        acc.push(c);
        if let Ok(meta) = fs::symlink_metadata(&acc) {
            if meta.file_type().is_symlink() {
                return true;
            }
        }
    }
    false
}

/// 把归档成员名解析为落盘路径；绝对路径、`..`、符号链接越界一律返回 None。
pub fn unrel(paths: &Paths, name: &str) -> Option<PathBuf> {
    if name.trim().is_empty() {
        return None;
    }
    let p = Path::new(name);
    if p.is_absolute() {
        return None;
    }
    let mut comps: Vec<String> = Vec::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => comps.push(s.to_string_lossy().to_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if comps.is_empty() {
        return None;
    }
    let (base, rest): (PathBuf, Vec<String>) = if comps[0] == "runtime" {
        (paths.runtime_dir(), comps[1..].to_vec())
    } else {
        (paths.root().to_path_buf(), comps.clone())
    };
    if rest.is_empty() {
        return None;
    }
    if has_symlink_component(&base, &rest) {
        return None;
    }
    let mut dest = base;
    for c in rest {
        dest.push(c);
    }
    Some(dest)
}

fn restore_file_mode(dest: &Path) -> u32 {
    let is_json = dest.extension().map(|e| e == "json").unwrap_or(false);
    let is_secret = dest.file_name().map(|n| n == "api_secret").unwrap_or(false);
    if is_json || is_secret {
        0o600
    } else {
        0o644
    }
}

/// `proxyctl restore`：还原归档里的文件（还原前自动备份当前状态）。
pub fn cmd_restore(paths: &Paths, args: &RestoreArgs) -> i32 {
    let backups = backup_list(paths);
    if args.list || args.file.is_none() {
        if args.json {
            let rows: Vec<Value> = backups
                .iter()
                .map(|p| {
                    let meta = fs::metadata(p).ok();
                    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                    let time = meta
                        .and_then(|m| m.modified().ok())
                        .map(|t| {
                            let dt: chrono::DateTime<chrono::Local> = t.into();
                            dt.format("%Y-%m-%d %H:%M:%S").to_string()
                        })
                        .unwrap_or_default();
                    let name = p
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    json!({"name": name, "size": size, "time": time})
                })
                .collect();
            println!("{}", json_line(&json!({"ok": true, "backups": rows})));
            return 0;
        }
        if backups.is_empty() {
            info("还没有任何备份（proxyctl backup 生成）");
            return 0;
        }
        println!(
            "备份列表（{}/）：",
            paths
                .backups_dir()
                .strip_prefix(paths.root())
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| "backups".to_string())
        );
        for p in &backups {
            let meta = fs::metadata(p).ok();
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let when = meta
                .and_then(|m| m.modified().ok())
                .map(|t| {
                    let dt: chrono::DateTime<chrono::Local> = t.into();
                    dt.format("%Y-%m-%d %H:%M:%S").to_string()
                })
                .unwrap_or_default();
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            println!("  {when}  {:>8}  {name}", fmt_bytes(size as f64));
        }
        return 0;
    }

    let file_arg = args.file.clone().unwrap_or_default();
    let raw = PathBuf::from(&file_arg);
    let target = if raw.is_absolute() {
        raw
    } else {
        let in_backups = paths.backups_dir().join(&raw);
        if in_backups.exists() {
            in_backups
        } else {
            paths.root().join(&raw)
        }
    };
    if !target.exists() {
        return die(&format!("找不到备份文件：{file_arg}"));
    }

    // 还原前自动备份当前状态（失败不阻断还原）。
    if create_backup_inner(paths, BACKUP_KEEP, true).is_err() {
        warn("当前状态备份失败（可能没有可归档文件），继续还原");
    }

    let restored = match restore_archive(paths, &target) {
        Ok(v) => v,
        Err(e) => return die(&e),
    };
    if args.json {
        println!(
            "{}",
            json_line(&json!({
                "ok": true,
                "file": target.to_string_lossy(),
                "restored": restored,
            }))
        );
        return 0;
    }
    for name in &restored {
        println!("已还原：{name}");
    }
    if !restored.is_empty() {
        info("跑 proxyctl gen 重新生成配置；内核在跑的话需要 proxyctl restart 才生效");
    }
    0
}

fn restore_archive(paths: &Paths, target: &Path) -> Result<Vec<String>, String> {
    let file = File::open(target).map_err(|e| format!("还原失败：{e}"))?;
    let dec = GzDecoder::new(file);
    let mut archive = tar::Archive::new(dec);
    let mut restored = Vec::new();
    let entries = archive
        .entries()
        .map_err(|e| format!("还原失败：{e}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("还原失败：{e}"))?;
        let name = entry
            .path()
            .map(|p| p.to_string_lossy().to_string())
            .map_err(|e| format!("还原失败：{e}"))?;
        let Some(dest) = unrel(paths, &name) else {
            warn(&format!("跳过可疑路径：{name}"));
            continue;
        };
        if !entry.header().entry_type().is_file() {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&dest) {
            if meta.file_type().is_symlink() {
                warn(&format!("跳过符号链接目标：{name}"));
                continue;
            }
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("还原失败：{e}"))?;
        }
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|e| format!("还原失败：{e}"))?;
        let mode = restore_file_mode(&dest);
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&dest)
            .map_err(|e| format!("还原失败：{e}"))?;
        f.write_all(&data).map_err(|e| format!("还原失败：{e}"))?;
        drop(f);
        let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(mode));
        restored.push(name);
    }
    Ok(restored)
}

// --------------------------------------------------------------------------- 版本快照

fn walk_regular_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_regular_files(&p, out);
        } else if meta.is_file() {
            out.push(p);
        }
    }
}

/// 快照包含的 Rust 原生程序本体文件（目录展开为其中的普通文件）。
pub fn snapshot_items(paths: &Paths) -> Vec<PathBuf> {
    let root = paths.root();
    let mut items = Vec::new();
    for rel in [
        "proxyctl",
        "bin/sing-box",
        "install.sh",
        "get.sh",
        "README.md",
        "TUN.md",
        "MANIFEST.json",
    ] {
        let p = root.join(rel);
        if p.is_file() {
            items.push(p);
        }
    }
    for rel in ["assets/srss", "launchd", "systemd"] {
        walk_regular_files(&root.join(rel), &mut items);
    }
    items
}

/// 列出快照目录（名称倒序，最新在前）。
pub fn snapshot_list(paths: &Paths) -> Vec<PathBuf> {
    let dir = paths.snapshots_dir();
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(&dir) else {
        return out;
    };
    for ent in entries.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let p = ent.path();
        if p.is_dir() {
            out.push(p);
        }
    }
    out.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    out
}

pub fn snapshot_current() -> &'static str {
    proxyctl_core::VERSION
}

/// 读取快照元信息；缺失或损坏返回 None。
pub fn snapshot_load(dir: &Path) -> Option<Value> {
    let text = fs::read_to_string(dir.join(SNAPSHOT_META)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    if v.is_object() {
        Some(v)
    } else {
        None
    }
}

fn rel_display(paths: &Paths, p: &Path) -> String {
    p.strip_prefix(paths.root())
        .map(|r| r.to_string_lossy().to_string())
        .unwrap_or_else(|_| p.to_string_lossy().to_string())
}

/// 给当前程序本体打快照，返回快照目录。
pub fn snapshot_create(paths: &Paths, reason: &str, quiet: bool) -> Result<PathBuf, String> {
    let root = paths.root();
    let dir = paths.snapshots_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建快照目录失败：{e}"))?;
    let stamp = now_stamp();
    let mut dest = dir.join(&stamp);
    let mut n = 1;
    while dest.exists() {
        dest = dir.join(format!("{stamp}-{n}"));
        n += 1;
    }
    fs::create_dir_all(&dest).map_err(|e| format!("创建快照失败：{e}"))?;
    let result = (|| -> Result<Vec<Value>, String> {
        let mut files = Vec::new();
        for p in snapshot_items(paths) {
            let rel = p
                .strip_prefix(root)
                .map_err(|e| format!("快照路径异常：{e}"))?
                .to_path_buf();
            let target = dest.join(&rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建快照目录失败：{e}"))?;
            }
            let size = fs::metadata(&p)
                .map_err(|e| format!("读取文件信息失败：{e}"))?
                .len();
            let first = rel
                .components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .unwrap_or_default();
            let mut linked = false;
            if first == "bin" && size > 1_000_000 {
                if fs::hard_link(&p, &target).is_ok() {
                    linked = true;
                }
            }
            if !linked {
                fs::copy(&p, &target).map_err(|e| format!("复制快照文件失败：{e}"))?;
                let executable = fs::metadata(&p)
                    .map(|m| m.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false);
                let mode = if executable { 0o755 } else { 0o644 };
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
            }
            let bytes = fs::read(&target).map_err(|e| format!("读取快照文件失败：{e}"))?;
            let target_size = fs::metadata(&target).map(|m| m.len()).unwrap_or(size);
            files.push(json!({
                "path": rel.to_string_lossy().replace('\\', "/"),
                "size": target_size,
                "sha256": sha256_bytes(&bytes),
                "hardlink": linked,
            }));
        }
        Ok(files)
    })();
    let files = match result {
        Ok(f) => f,
        Err(e) => {
            let _ = fs::remove_dir_all(&dest);
            return Err(e);
        }
    };
    let meta = json!({
        "version": proxyctl_core::VERSION,
        "created_at": now_iso(),
        "reason": reason,
        "files": files,
    });
    let meta_text = format!("{}\n", json_pretty(&meta));
    if let Err(e) = atomic_write(&dest.join(SNAPSHOT_META), meta_text.as_bytes(), 0o644) {
        let _ = fs::remove_dir_all(&dest);
        return Err(format!("写快照元信息失败：{e}"));
    }
    let all = snapshot_list(paths);
    for old in all.into_iter().skip(SNAPSHOT_KEEP) {
        let _ = fs::remove_dir_all(&old);
    }
    if !quiet {
        ok(&format!(
            "已快照当前版本 {} → {}（{} 个文件）",
            proxyctl_core::VERSION,
            rel_display(paths, &dest),
            meta.get("files")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0)
        ));
    }
    Ok(dest)
}

fn safe_rel_path(rel: &str) -> Option<PathBuf> {
    let p = Path::new(rel);
    if p.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// 校验快照完整性：逐文件核对 sha256。
pub fn snapshot_verify(dir: &Path) -> (bool, String) {
    let Some(meta) = snapshot_load(dir) else {
        return (false, "快照缺少或无法读取 snapshot.json".to_string());
    };
    let files = meta
        .get("files")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for f in files {
        let Some(path) = f.get("path").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(rel) = safe_rel_path(path) else {
            return (false, format!("缺少文件 {path}"));
        };
        let p = dir.join(&rel);
        if !p.exists() {
            return (false, format!("缺少文件 {path}"));
        }
        let Ok(bytes) = fs::read(&p) else {
            return (false, format!("缺少文件 {path}"));
        };
        let want = f.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
        if sha256_bytes(&bytes) != want {
            return (false, format!("{path} 校验和不符（快照已损坏）"));
        }
    }
    (true, String::new())
}

fn is_protected_rel(rel: &str) -> bool {
    let first = rel.split('/').next().unwrap_or("");
    PROTECTED_PREFIXES.contains(&first)
}

/// 校验并回滚快照到 ROOT；返回已恢复的相对路径列表。
pub fn snapshot_restore(
    paths: &Paths,
    dir: &Path,
    quiet: bool,
) -> Result<Vec<String>, String> {
    let (okv, why) = snapshot_verify(dir);
    if !okv {
        return Err(format!("快照不可用：{why}"));
    }
    let meta = snapshot_load(dir).ok_or_else(|| "快照不可用：快照缺少或无法读取 snapshot.json".to_string())?;
    let version = meta
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("?")
        .to_string();
    let files = meta
        .get("files")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut restored = Vec::new();
    for f in files {
        let Some(rel_str) = f.get("path").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(rel) = safe_rel_path(rel_str) else {
            continue;
        };
        if is_protected_rel(rel_str) {
            if !quiet {
                warn(&format!("跳过受保护路径：{rel_str}"));
            }
            continue;
        }
        let src = dir.join(&rel);
        let dest = paths.root().join(&rel);
        if let Ok(existing) = fs::symlink_metadata(&dest) {
            if existing.file_type().is_symlink() {
                return Err(format!("回滚失败：目标 {rel_str} 是符号链接"));
            }
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("回滚失败：{e}"))?;
        }
        let tmp = PathBuf::from(format!("{}.rollback-tmp", dest.to_string_lossy()));
        let res = (|| -> std::io::Result<()> {
            fs::copy(&src, &tmp)?;
            if rel_str == "proxyctl" || rel_str == "bin/sing-box" {
                fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
            }
            fs::rename(&tmp, &dest)?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(format!("回滚失败：{e}"));
        }
        restored.push(rel_str.to_string());
    }
    if !quiet {
        let name = dir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        ok(&format!(
            "已回滚到 {version}（快照 {name}，{} 个文件）",
            restored.len()
        ));
        info("跑 proxyctl gen 重新生成配置；内核在跑的话需要 proxyctl restart 才生效");
    }
    Ok(restored)
}

/// `proxyctl snapshot [list|create|verify|restore]`。
pub fn cmd_snapshot(paths: &Paths, args: &SnapshotArgs) -> i32 {
    let action = args.action.as_deref().unwrap_or("list");
    if action.is_empty() {
        return cmd_snapshot(
            paths,
            &SnapshotArgs {
                action: Some("list".to_string()),
                snapshot: args.snapshot.clone(),
                json: args.json,
            },
        );
    }
    if action == "create" {
        match snapshot_create(paths, "manual", args.json) {
            Ok(d) => {
                if args.json {
                    let meta = snapshot_load(&d).unwrap_or_else(|| json!({}));
                    let count = meta
                        .get("files")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                    let payload = json!({
                        "ok": true,
                        "path": d.to_string_lossy(),
                        "version": meta.get("version").cloned().unwrap_or(Value::Null),
                        "files": count,
                    });
                    println!("{}", json_line(&payload));
                }
                0
            }
            Err(e) => die(&e),
        }
    } else if action == "list" {
        let snaps = snapshot_list(paths);
        let mut rows = Vec::new();
        for d in &snaps {
            let meta = snapshot_load(d).unwrap_or_else(|| json!({}));
            let count = meta
                .get("files")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let name = d
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            rows.push(json!({
                "path": d.to_string_lossy(),
                "name": name,
                "version": meta.get("version").cloned().unwrap_or(Value::Null),
                "created_at": meta.get("created_at").cloned().unwrap_or(Value::Null),
                "reason": meta.get("reason").cloned().unwrap_or(Value::Null),
                "files": count,
            }));
        }
        if args.json {
            println!(
                "{}",
                json_line(&json!({
                    "ok": true,
                    "current": proxyctl_core::VERSION,
                    "snapshots": rows,
                }))
            );
            return 0;
        }
        if rows.is_empty() {
            info("还没有任何快照（升级前会自动打，也可以 proxyctl snapshot create）");
            return 0;
        }
        let rel_dir = paths
            .snapshots_dir()
            .strip_prefix(paths.root())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".snapshots".to_string());
        println!(
            "\n✔ 版本快照（{rel_dir}/，当前 {}）：",
            proxyctl_core::VERSION
        );
        for r in &rows {
            let created = r
                .get("created_at")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            let version = r.get("version").and_then(|v| v.as_str()).unwrap_or("?");
            let reason = r.get("reason").and_then(|v| v.as_str()).unwrap_or("");
            let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("");
            println!("  {created:<20} {version:<10} {reason:<12} {name}");
        }
        0
    } else if action == "verify" {
        let snaps = snapshot_list(paths);
        let mut bad = 0usize;
        for d in &snaps {
            let (okv, why) = snapshot_verify(d);
            if !okv {
                bad += 1;
            }
            if !args.json {
                let name = d
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                if okv {
                    ok(&format!("{name}: 完好"));
                } else {
                    crate::util::err_msg(&format!("{name}: {why}"));
                }
            }
        }
        if args.json {
            println!(
                "{}",
                json_line(&json!({
                    "ok": bad == 0,
                    "checked": snaps.len(),
                    "broken": bad,
                }))
            );
        }
        0
    } else if action == "restore" {
        let snaps = snapshot_list(paths);
        let target = match args.snapshot.as_deref().filter(|s| !s.is_empty()) {
            Some(t) => {
                let cand = PathBuf::from(t);
                if cand.is_absolute() {
                    cand
                } else {
                    paths.snapshots_dir().join(t)
                }
            }
            None => {
                if snaps.is_empty() {
                    return die("没有可回滚的快照");
                }
                snaps[0].clone()
            }
        };
        if !target.exists() {
            return die(&format!("找不到快照：{}", target.display()));
        }
        match snapshot_restore(paths, &target, args.json) {
            Ok(restored) => {
                if args.json {
                    println!(
                        "{}",
                        json_line(&json!({
                            "ok": true,
                            "snapshot": target.to_string_lossy(),
                            "restored": restored,
                        }))
                    );
                }
                0
            }
            Err(e) => die(&e),
        }
    } else {
        die(&format!("未知操作：{action}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn setup_root() -> (tempfile::TempDir, Paths) {
        let td = tempfile::tempdir().unwrap();
        let paths = Paths::new(td.path());
        fs::create_dir_all(paths.runtime_dir()).unwrap();
        (td, paths)
    }

    fn tar_entries(archive: &Path) -> Vec<String> {
        let file = File::open(archive).unwrap();
        let mut ar = tar::Archive::new(GzDecoder::new(file));
        let mut names = Vec::new();
        for e in ar.entries().unwrap() {
            names.push(e.unwrap().path().unwrap().to_string_lossy().to_string());
        }
        names.sort();
        names
    }

    #[test]
    fn backup_and_restore_roundtrip() {
        let (td, paths) = setup_root();
        fs::write(paths.nodes_json(), r#"{"nodes":[{"name":"n1"}]}"#).unwrap();
        fs::write(paths.subs_json(), r#"{"subscriptions":[]}"#).unwrap();
        fs::write(paths.runtime_dir().join("config.json"), "{\"old\":1}").unwrap();
        fs::write(paths.runtime_dir().join("api_secret"), "secret\n").unwrap();
        fs::write(paths.runtime_dir().join("overrides.json"), "{}").unwrap();
        fs::write(paths.runtime_dir().join("sing-box.log"), "should not backup").unwrap();
        fs::write(paths.runtime_dir().join("cache.db"), "no").unwrap();

        let rc = cmd_backup(
            &paths,
            &BackupArgs {
                keep: None,
                json: false,
                quiet: true,
            },
        );
        assert_eq!(rc, 0);
        let backups = backup_list(&paths);
        assert_eq!(backups.len(), 1);
        let archive = &backups[0];
        let mode = fs::metadata(archive).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let entries = tar_entries(archive);
        assert_eq!(
            entries,
            vec![
                "nodes.json",
                "runtime/api_secret",
                "runtime/config.json",
                "runtime/overrides.json",
                "subs.json",
            ]
        );

        // 修改当前状态后还原
        fs::write(paths.nodes_json(), "{\"changed\":true}").unwrap();
        fs::remove_file(paths.subs_json()).unwrap();
        fs::write(paths.runtime_dir().join("config.json"), "{\"changed\":1}").unwrap();
        let name = archive.file_name().unwrap().to_string_lossy().to_string();
        let rc = cmd_restore(
            &paths,
            &RestoreArgs {
                file: Some(name),
                list: false,
                json: true,
            },
        );
        assert_eq!(rc, 0);
        assert_eq!(
            fs::read_to_string(paths.nodes_json()).unwrap(),
            r#"{"nodes":[{"name":"n1"}]}"#
        );
        assert_eq!(fs::read_to_string(paths.subs_json()).unwrap(), r#"{"subscriptions":[]}"#);
        assert_eq!(
            fs::read_to_string(paths.runtime_dir().join("config.json")).unwrap(),
            "{\"old\":1}"
        );
        assert_eq!(
            fs::read_to_string(paths.runtime_dir().join("api_secret")).unwrap(),
            "secret\n"
        );
        // .json / api_secret 还原后为 0600
        let m = fs::metadata(paths.nodes_json()).unwrap().permissions().mode() & 0o777;
        assert_eq!(m, 0o600);
        let m = fs::metadata(paths.runtime_dir().join("api_secret"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(m, 0o600);
        // 还原前自动备份了当前状态
        assert!(backup_list(&paths).len() >= 2);
        drop(td);
    }

    #[test]
    fn restore_rejects_path_traversal() {
        let (td, paths) = setup_root();
        fs::write(paths.runtime_dir().join("config.json"), "old").unwrap();
        let bad_tar = paths.root().join("bad.tar.gz");
        {
            let file = File::create(&bad_tar).unwrap();
            let enc = GzEncoder::new(file, Compression::default());
            let mut b = tar::Builder::new(enc);
            let add = |b: &mut tar::Builder<GzEncoder<File>>, name: &str, data: &[u8]| {
                let mut h = tar::Header::new_gnu();
                let raw = h.as_mut_bytes();
                let nb = name.as_bytes();
                raw[..nb.len()].copy_from_slice(nb);
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                b.append(&h, data).unwrap();
            };
            add(&mut b, "../evil.txt", b"evil");
            add(&mut b, "runtime/../../evil2.txt", b"evil2");
            add(&mut b, "runtime/config.json", b"new");
            b.finish().unwrap();
        }
        let rc = cmd_restore(
            &paths,
            &RestoreArgs {
                file: Some(bad_tar.to_string_lossy().to_string()),
                list: false,
                json: true,
            },
        );
        assert_eq!(rc, 0);
        assert_eq!(
            fs::read_to_string(paths.runtime_dir().join("config.json")).unwrap(),
            "new"
        );
        assert!(!td.path().join("evil.txt").exists());
        assert!(!td.path().parent().unwrap().join("evil2.txt").exists());
        assert!(unrel(&paths, "../x").is_none());
        assert!(unrel(&paths, "/etc/passwd").is_none());
        assert!(unrel(&paths, "runtime/../../x").is_none());
        assert!(unrel(&paths, "runtime/config.json").is_some());
    }

    #[test]
    fn backup_prunes_to_keep() {
        let (_td, paths) = setup_root();
        fs::write(paths.nodes_json(), "{}").unwrap();
        for _ in 0..4 {
            let rc = cmd_backup(
                &paths,
                &BackupArgs {
                    keep: Some(2),
                    json: true,
                    quiet: true,
                },
            );
            assert_eq!(rc, 0);
        }
        assert_eq!(backup_list(&paths).len(), 2);
    }

    #[test]
    fn backup_without_files_fails() {
        let (_td, paths) = setup_root();
        let rc = cmd_backup(
            &paths,
            &BackupArgs {
                keep: None,
                json: true,
                quiet: true,
            },
        );
        assert_eq!(rc, 1);
    }

    #[test]
    fn snapshot_create_verify_restore_roundtrip() {
        let (td, paths) = setup_root();
        fs::write(paths.root().join("proxyctl"), "#!/bin/sh\necho old\n").unwrap();
        fs::create_dir_all(paths.root().join("bin")).unwrap();
        fs::write(paths.root().join("bin").join("sing-box"), "fake-core").unwrap();
        fs::create_dir_all(paths.assets_srss_dir()).unwrap();
        fs::write(paths.assets_srss_dir().join("geosite-cn.srs"), "SRSdata").unwrap();
        fs::create_dir_all(paths.root().join("launchd")).unwrap();
        fs::write(paths.root().join("launchd").join("a.plist"), "plist").unwrap();
        fs::create_dir_all(paths.root().join("systemd")).unwrap();
        fs::write(paths.root().join("systemd").join("a.service"), "svc").unwrap();
        fs::write(paths.root().join("install.sh"), "#!/bin/sh\n").unwrap();
        fs::write(paths.root().join("get.sh"), "#!/bin/sh\n").unwrap();
        fs::write(paths.root().join("README.md"), "readme").unwrap();
        fs::write(paths.root().join("TUN.md"), "tun").unwrap();
        fs::write(paths.root().join("MANIFEST.json"), "{}").unwrap();
        // 受保护文件
        fs::write(paths.nodes_json(), "nodes").unwrap();
        fs::write(paths.subs_json(), "subs").unwrap();
        fs::write(paths.runtime_dir().join("config.json"), "cfg").unwrap();

        let snap = snapshot_create(&paths, "test", true).unwrap();
        let (okv, why) = snapshot_verify(&snap);
        assert!(okv, "{why}");
        let meta = snapshot_load(&snap).unwrap();
        assert_eq!(meta["reason"], "test");
        assert_eq!(meta["version"], proxyctl_core::VERSION);
        let paths_in_meta: Vec<String> = meta["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap().to_string())
            .collect();
        for forbidden in ["nodes.json", "subs.json", "runtime/config.json"] {
            assert!(!paths_in_meta.iter().any(|p| p == forbidden));
        }
        assert!(paths_in_meta.iter().any(|p| p == "assets/srss/geosite-cn.srs"));
        assert!(paths_in_meta.iter().any(|p| p == "launchd/a.plist"));
        assert!(paths_in_meta.iter().any(|p| p == "systemd/a.service"));
        assert!(paths_in_meta.iter().any(|p| p == "proxyctl"));

        // 改坏当前文件与 nodes.json，再回滚
        fs::write(paths.root().join("proxyctl"), "corrupted").unwrap();
        fs::remove_file(paths.root().join("README.md")).unwrap();
        fs::write(paths.nodes_json(), "keep-me").unwrap();
        let restored = snapshot_restore(&paths, &snap, true).unwrap();
        assert!(restored.iter().any(|p| p == "proxyctl"));
        assert_eq!(
            fs::read_to_string(paths.root().join("proxyctl")).unwrap(),
            "#!/bin/sh\necho old\n"
        );
        assert_eq!(fs::read_to_string(paths.root().join("README.md")).unwrap(), "readme");
        assert_eq!(fs::read_to_string(paths.nodes_json()).unwrap(), "keep-me");
        let mode = fs::metadata(paths.root().join("proxyctl"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755);

        // 损坏快照校验失败
        fs::write(snap.join("README.md"), "tampered").unwrap();
        let (okv, why) = snapshot_verify(&snap);
        assert!(!okv);
        assert!(why.contains("校验和不符"));
        assert!(snapshot_restore(&paths, &snap, true).is_err());
        drop(td);
    }

    #[test]
    fn snapshot_hardlinks_large_bin_only() {
        let (_td, paths) = setup_root();
        fs::write(paths.root().join("proxyctl"), "script").unwrap();
        fs::create_dir_all(paths.root().join("bin")).unwrap();
        let big = vec![b'x'; 1_000_001];
        fs::write(paths.root().join("bin").join("sing-box"), &big).unwrap();
        let snap = snapshot_create(&paths, "hardlink", true).unwrap();
        let meta = snapshot_load(&snap).unwrap();
        let files = meta["files"].as_array().unwrap();
        let bin = files
            .iter()
            .find(|f| f["path"] == "bin/sing-box")
            .unwrap();
        let script = files.iter().find(|f| f["path"] == "proxyctl").unwrap();
        assert_eq!(bin["hardlink"], true);
        assert_eq!(script["hardlink"], false);
        let ino = |p: &Path| fs::metadata(p).unwrap().ino();
        assert_eq!(
            ino(&paths.root().join("bin").join("sing-box")),
            ino(&snap.join("bin").join("sing-box"))
        );
        assert_ne!(ino(&paths.root().join("proxyctl")), ino(&snap.join("proxyctl")));
        // 改原脚本不应影响快照
        fs::write(paths.root().join("proxyctl"), "changed").unwrap();
        let restored = snapshot_restore(&paths, &snap, true).unwrap();
        assert!(restored.iter().any(|p| p == "proxyctl"));
        assert_eq!(fs::read_to_string(paths.root().join("proxyctl")).unwrap(), "script");
    }

    #[test]
    fn snapshot_restore_skips_protected_paths() {
        let (_td, paths) = setup_root();
        fs::write(paths.root().join("proxyctl"), "new").unwrap();
        fs::write(paths.nodes_json(), "original-nodes").unwrap();
        let snap = paths.snapshots_dir().join("evil");
        fs::create_dir_all(&snap).unwrap();
        fs::write(snap.join("proxyctl"), "evil").unwrap();
        fs::write(snap.join("nodes.json"), "evil-nodes").unwrap();
        let meta = json!({
            "version": "0.0.1",
            "created_at": "2026-01-01T00:00:00",
            "reason": "test",
            "files": [
                {"path":"proxyctl","size":4,"sha256":sha256_bytes(b"evil"),"hardlink":false},
                {"path":"nodes.json","size":10,"sha256":sha256_bytes(b"evil-nodes"),"hardlink":false}
            ]
        });
        fs::write(snap.join(SNAPSHOT_META), serde_json::to_string(&meta).unwrap()).unwrap();
        let restored = snapshot_restore(&paths, &snap, true).unwrap();
        assert_eq!(restored, vec!["proxyctl".to_string()]);
        assert_eq!(fs::read_to_string(paths.nodes_json()).unwrap(), "original-nodes");
        assert_eq!(fs::read_to_string(paths.root().join("proxyctl")).unwrap(), "evil");
    }

    #[test]
    fn snapshot_prunes_to_keep() {
        let (_td, paths) = setup_root();
        fs::write(paths.root().join("proxyctl"), "v").unwrap();
        for _ in 0..7 {
            snapshot_create(&paths, "p", true).unwrap();
        }
        assert!(snapshot_list(&paths).len() <= SNAPSHOT_KEEP);
        assert_eq!(snapshot_list(&paths).len(), SNAPSHOT_KEEP);
    }
}
