//! 设置持久化：`~/Library/Application Support/ProxyCtl/settings.json`。
//!
//! 为什么要自己写而不是用 tauri-plugin-store：
//! - 设置项就 7 个，自己写 30 行搞定，少一个依赖、少一处权限/路径差异；
//! - 需要「原子写 + 0600 + 容错读取」（文件被手改坏时要能回默认值而不是崩）。
//!
//! save_settings 收到的是 **部分补丁**（前端只传改动的字段），所以必须合并而不是覆盖。

pub use crate::dto::Settings;
use crate::error::{AppError, AppResult};
use serde_json::Value;
use std::path::PathBuf;

pub fn settings_dir() -> PathBuf {
    // macOS 上 dirs::data_dir() = ~/Library/Application Support
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("ProxyCtl")
}

pub fn settings_path() -> PathBuf {
    settings_dir().join("settings.json")
}

impl Settings {
    /// 读设置。文件不存在/坏掉/字段类型不对都退回默认值（并尽量保留能认的字段）。
    pub fn load() -> Settings {
        Self::load_from(&settings_path())
    }

    pub fn load_from(path: &std::path::Path) -> Settings {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Settings::default();
        };
        // 先按完整结构解析；失败就逐字段抢救 —— 用户手改坏一个字段不该丢全部设置。
        match serde_json::from_str::<Settings>(&raw) {
            Ok(s) => s,
            Err(_) => {
                let mut s = Settings::default();
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    s.apply_patch(&v);
                }
                s
            }
        }
    }

    /// 原子写：先写临时文件再 rename，避免写一半断电留下坏 JSON。
    pub fn save(&self) -> AppResult<()> {
        let dir = settings_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|e| AppError::io(&format!("创建 {}", dir.display()), e))?;
        let path = settings_path();
        // tmp 名必须唯一：以前固定 settings.json.tmp，两个 save 交错时
        // 后来者会 rename 走前者正在写的文件，结果是一份被截断的 JSON。
        let tmp = dir.join(format!("settings.json.tmp-{}", std::process::id()));
        let body = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, body.as_bytes())
            .map_err(|e| AppError::io(&format!("写入 {}", tmp.display()), e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &path)
            .map_err(|e| AppError::io(&format!("替换 {}", path.display()), e))?;
        Ok(())
    }

    /// 把前端传来的部分补丁合并进来。返回是否有改动（用于决定要不要落盘/生效）。
    ///
    /// 未知字段直接忽略：前端未来加字段时老后端不该报错。
    /// 历史遗留的 `python` 字段同样被忽略（原生 Rust 二进制不再需要解释器）。
    /// null 语义：root 传 null = 清除（回到自动探测）。
    pub fn apply_patch(&mut self, patch: &Value) -> bool {
        let Some(obj) = patch.as_object() else {
            return false;
        };
        let mut changed = false;

        if let Some(v) = obj.get("root") {
            let next = v
                .as_str()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if next != self.root {
                self.root = next;
                changed = true;
            }
        }
        if let Some(v) = obj.get("theme").and_then(Value::as_str) {
            let next = match v {
                "light" | "dark" | "system" => v.to_string(),
                _ => return changed, // 非法值不写，保持原样
            };
            if next != self.theme {
                self.theme = next;
                changed = true;
            }
        }
        for (key, slot) in [
            ("tray_title", &mut self.tray_title),
            ("launch_at_login", &mut self.launch_at_login),
            ("reduce_motion", &mut self.reduce_motion),
        ] {
            if let Some(v) = obj.get(key).and_then(Value::as_bool) {
                if *slot != v {
                    *slot = v;
                    changed = true;
                }
            }
        }
        if let Some(poll) = obj.get("poll").and_then(Value::as_object) {
            let mut next = self.poll;
            if let Some(v) = poll.get("snapshot").and_then(Value::as_u64) {
                // 轮询间隔夹紧：0 会让事件循环变成死循环，太大又像卡死。
                next.snapshot = v.clamp(1, 60);
            }
            if let Some(v) = poll.get("connections").and_then(Value::as_u64) {
                next.connections = v.clamp(1, 30);
            }
            if let Some(v) = poll.get("logs").and_then(Value::as_u64) {
                next.logs = v.clamp(100, 5_000);
            }
            if next != self.poll {
                self.poll = next;
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_only_touches_given_fields() {
        let mut s = Settings::default();
        let changed = s.apply_patch(&serde_json::json!({ "theme": "light" }));
        assert!(changed);
        assert_eq!(s.theme, "light");
        assert_eq!(s.poll.snapshot, 3, "没传的字段不该被动");
    }

    #[test]
    fn patch_null_root_clears() {
        let mut s = Settings {
            root: Some("/x".into()),
            ..Default::default()
        };
        assert!(s.apply_patch(&serde_json::json!({ "root": null })));
        assert_eq!(s.root, None);
    }

    #[test]
    fn patch_ignores_bad_values() {
        let mut s = Settings::default();
        assert!(!s.apply_patch(&serde_json::json!({ "theme": "neon" })));
        assert_eq!(s.theme, "dark");
        assert!(!s.apply_patch(&serde_json::json!({ "tray_title": "yes" })));
        assert!(s.tray_title);
    }

    #[test]
    fn patch_clamps_poll_intervals() {
        let mut s = Settings::default();
        s.apply_patch(
            &serde_json::json!({ "poll": { "snapshot": 0, "connections": 99, "logs": 5 } }),
        );
        assert_eq!(s.poll.snapshot, 1);
        assert_eq!(s.poll.connections, 30);
        assert_eq!(s.poll.logs, 100);
    }

    #[test]
    fn roundtrip_through_file() {
        let dir = std::env::temp_dir().join(format!("pc-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let s = Settings {
            theme: "system".into(),
            poll: crate::dto::PollSettings {
                logs: 800,
                ..Default::default()
            },
            ..Default::default()
        };
        std::fs::write(&path, serde_json::to_string(&s).unwrap()).unwrap();
        let back = Settings::load_from(&path);
        assert_eq!(back.theme, "system");
        assert_eq!(back.poll.logs, 800);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn legacy_python_field_is_ignored() {
        // 老版本 settings.json 里有 "python" 字段：必须能正常加载、其余字段不丢。
        let dir = std::env::temp_dir().join(format!("pc-settings-legacy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"root":"/r","python":"/opt/homebrew/bin/python3","theme":"light",
                "tray_title":false,"launch_at_login":true,"reduce_motion":false,
                "poll":{"snapshot":5,"connections":3,"logs":700}}"#,
        )
        .unwrap();
        let s = Settings::load_from(&path);
        assert_eq!(s.root.as_deref(), Some("/r"));
        assert_eq!(s.theme, "light");
        assert!(!s.tray_title);
        assert_eq!(s.poll.snapshot, 5);
        assert!(!serde_json::to_string(&s).unwrap().contains("python"));
        std::fs::remove_dir_all(&dir).ok();

        // 前端旧补丁里带 python 字段也不能报错或标记为改动。
        let mut s = Settings::default();
        assert!(!s.apply_patch(&serde_json::json!({ "python": "/usr/bin/python3" })));
    }

    #[test]
    fn corrupt_file_falls_back_to_defaults() {
        let dir = std::env::temp_dir().join(format!("pc-settings-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        std::fs::remove_dir_all(&dir).ok();
    }
}
