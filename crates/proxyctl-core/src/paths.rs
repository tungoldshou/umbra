use std::path::{Path, PathBuf};

/// 集中管理 proxyctl 的全部目录和文件路径，支持测试隔离（自定义 root）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 自动探测仓库/安装根目录：
    /// 1. 环境变量 `PROXYCTL_ROOT`
    /// 2. 当前可执行文件所在目录（解析软链）
    /// 3. 当前工作目录
    pub fn detect() -> Self {
        if let Ok(env_root) = std::env::var("PROXYCTL_ROOT") {
            let trimmed = env_root.trim();
            if !trimmed.is_empty() {
                return Self::new(PathBuf::from(trimmed));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            let real = std::fs::canonicalize(&exe).unwrap_or(exe);
            if let Some(parent) = real.parent() {
                // 如果在 target/debug 或 target/release 下运行，尝试向上找仓库根
                let mut cur = parent;
                for _ in 0..4 {
                    if cur.join("nodes.json").exists() || cur.join("Cargo.toml").exists() && cur.join("assets").exists() {
                        return Self::new(cur.to_path_buf());
                    }
                    if let Some(p) = cur.parent() {
                        cur = p;
                    } else {
                        break;
                    }
                }
                return Self::new(parent.to_path_buf());
            }
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::new(cwd)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn cli_bin(&self) -> PathBuf {
        self.root.join("proxyctl")
    }

    pub fn nodes_json(&self) -> PathBuf {
        self.root.join("nodes.json")
    }

    pub fn subs_json(&self) -> PathBuf {
        self.root.join("subs.json")
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join("runtime")
    }

    pub fn config_json(&self) -> PathBuf {
        self.runtime_dir().join("config.json")
    }

    pub fn applied_json(&self) -> PathBuf {
        self.runtime_dir().join("applied.json")
    }

    pub fn applied_config_json(&self) -> PathBuf {
        self.runtime_dir().join("applied-config.json")
    }

    pub fn apply_lock(&self) -> PathBuf {
        self.runtime_dir().join("apply.lock")
    }

    pub fn pid_file(&self) -> PathBuf {
        self.runtime_dir().join("sing-box.pid")
    }

    pub fn singbox_log(&self) -> PathBuf {
        self.runtime_dir().join("sing-box.log")
    }

    pub fn api_secret_file(&self) -> PathBuf {
        self.runtime_dir().join("api_secret")
    }

    pub fn ruleset_dir(&self) -> PathBuf {
        self.runtime_dir().join("rulesets")
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.root.join("assets")
    }

    pub fn assets_srss_dir(&self) -> PathBuf {
        self.assets_dir().join("srss")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.root.join(".snapshots")
    }

    pub fn sysproxy_backup(&self) -> PathBuf {
        self.runtime_dir().join("sysproxy_backup.json")
    }

    pub fn dns_backup(&self) -> PathBuf {
        self.runtime_dir().join("dns_backup.json")
    }

    pub fn stats_file(&self) -> PathBuf {
        self.runtime_dir().join("stats.json")
    }

    pub fn wake_file(&self) -> PathBuf {
        self.runtime_dir().join("wake.json")
    }

    pub fn ai_check_cache(&self) -> PathBuf {
        self.runtime_dir().join("ai_check.json")
    }

    pub fn update_state_file(&self) -> PathBuf {
        self.runtime_dir().join("update_state.json")
    }

    pub fn update_log_file(&self) -> PathBuf {
        self.runtime_dir().join("update.log")
    }

    pub fn monitor_local_config(&self) -> PathBuf {
        self.root.join("monitor-vps.local.json")
    }

    pub fn monitor_state_file(&self) -> PathBuf {
        self.runtime_dir().join("monitor-vps.state.json")
    }
}
