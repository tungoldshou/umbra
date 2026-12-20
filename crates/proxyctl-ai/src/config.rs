//! AI 配置：`client.ai` 与 `PROXYCTL_AI_*` 环境变量合并、脱敏与 `ai-config` 命令。

use anyhow::Result;
use proxyctl_core::config::{load_cfg, save_cfg};
use proxyctl_core::Paths;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveAiCfg {
    pub provider: String,
    pub endpoint: String,
    pub model: String,
    pub api_key: String,
    pub configured: bool,
    pub source: String,
}

/// `proxyctl ai-config` 的参数。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiConfigArgs {
    pub provider: Option<String>,
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub json: bool,
}

/// `ai-config --json` 的安全输出（绝不包含明文 API Key）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiConfigSafe {
    pub ok: bool,
    pub provider: String,
    pub endpoint: String,
    pub model: String,
    pub has_api_key: bool,
    pub api_key_masked: String,
    pub configured: bool,
    pub updated: bool,
}

pub fn mask_secret(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 8 {
        return "*".repeat(chars.len());
    }
    let first: String = chars[..4].iter().collect();
    let last: String = chars[chars.len() - 4..].iter().collect();
    format!("{first}...{last}")
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

fn cfg_ai_string(cfg: &Value, key: &str) -> Option<String> {
    cfg.get("client")
        .and_then(Value::as_object)
        .and_then(|client| client.get("ai"))
        .and_then(Value::as_object)
        .and_then(|ai| ai.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// 合并 nodes.json `client.ai` 与环境变量（不写盘）。
pub fn effective_ai_cfg(cfg: &Value) -> EffectiveAiCfg {
    let mut env_used = false;
    let mut cfg_used = false;

    let raw_provider = if let Some(v) = non_empty_env("PROXYCTL_AI_PROVIDER") {
        env_used = true;
        v
    } else if let Some(v) = cfg_ai_string(cfg, "provider") {
        cfg_used = true;
        v
    } else {
        "openai".to_string()
    };
    let provider = raw_provider.trim().to_lowercase();

    let raw_endpoint = if let Some(v) = non_empty_env("PROXYCTL_AI_ENDPOINT") {
        env_used = true;
        v
    } else if let Some(v) = cfg_ai_string(cfg, "endpoint") {
        cfg_used = true;
        v
    } else {
        String::new()
    };
    let mut endpoint = raw_endpoint.trim().to_string();

    let raw_model = if let Some(v) = non_empty_env("PROXYCTL_AI_MODEL") {
        env_used = true;
        v
    } else if let Some(v) = cfg_ai_string(cfg, "model") {
        cfg_used = true;
        v
    } else {
        String::new()
    };
    let mut model = raw_model.trim().to_string();

    let raw_key = if let Some(v) = non_empty_env("PROXYCTL_AI_API_KEY") {
        env_used = true;
        v
    } else if let Some(v) = cfg_ai_string(cfg, "api_key") {
        cfg_used = true;
        v
    } else {
        let env_name = if provider == "anthropic" {
            "ANTHROPIC_API_KEY"
        } else {
            "OPENAI_API_KEY"
        };
        if let Some(v) = non_empty_env(env_name) {
            env_used = true;
            v
        } else {
            String::new()
        }
    };
    let api_key = raw_key.trim().to_string();

    if endpoint.is_empty() {
        endpoint = match provider.as_str() {
            "anthropic" => "https://api.anthropic.com".to_string(),
            "ollama" => "http://127.0.0.1:11434/v1".to_string(),
            _ => "https://api.openai.com/v1".to_string(),
        };
    }
    if model.is_empty() {
        model = match provider.as_str() {
            "anthropic" => "claude-sonnet-4-20250514".to_string(),
            "ollama" => "qwen2.5:7b".to_string(),
            _ => "gpt-4o-mini".to_string(),
        };
    }
    endpoint = endpoint.trim_end_matches('/').to_string();
    let configured = !api_key.is_empty() || provider == "ollama";
    let source = if env_used {
        "env"
    } else if cfg_used {
        "nodes.json"
    } else {
        "default"
    };

    EffectiveAiCfg {
        provider,
        endpoint,
        model,
        api_key,
        configured,
        source: source.to_string(),
    }
}

/// 更新 `nodes.json` 的 `client.ai`，返回脱敏后的安全配置。
pub fn ai_config_safe(paths: &Paths, args: &AiConfigArgs) -> Result<AiConfigSafe> {
    let mut cfg = load_cfg(paths, false)?;
    let changed = args.provider.is_some()
        || args.endpoint.is_some()
        || args.model.is_some()
        || args.api_key.is_some();

    if changed {
        if !cfg.get("client").map(Value::is_object).unwrap_or(false) {
            cfg["client"] = serde_json::json!({});
        }
        if !cfg["client"].get("ai").map(Value::is_object).unwrap_or(false) {
            cfg["client"]["ai"] = serde_json::json!({});
        }
        let ai = cfg["client"]["ai"]
            .as_object_mut()
            .expect("client.ai 已保证是对象");
        if let Some(v) = &args.provider {
            ai.insert("provider".to_string(), Value::String(v.clone()));
        }
        if let Some(v) = &args.endpoint {
            ai.insert("endpoint".to_string(), Value::String(v.trim().to_string()));
        }
        if let Some(v) = &args.model {
            ai.insert("model".to_string(), Value::String(v.trim().to_string()));
        }
        if let Some(v) = &args.api_key {
            ai.insert("api_key".to_string(), Value::String(v.trim().to_string()));
        }
        save_cfg(paths, &cfg)?;
    }

    let eff = effective_ai_cfg(&cfg);
    Ok(AiConfigSafe {
        ok: true,
        provider: eff.provider,
        endpoint: eff.endpoint,
        model: eff.model,
        has_api_key: !eff.api_key.is_empty(),
        api_key_masked: mask_secret(&eff.api_key),
        configured: eff.configured,
        updated: changed,
    })
}

/// `proxyctl ai-config`：写入 0600，输出绝不回显明文 API Key。
pub fn cmd_ai_config(paths: &Paths, args: &AiConfigArgs) -> i32 {
    match ai_config_safe(paths, args) {
        Ok(safe) => {
            if args.json {
                match serde_json::to_string(&safe) {
                    Ok(line) => println!("{line}"),
                    Err(e) => {
                        eprintln!("✘ {e}");
                        return 1;
                    }
                }
            } else {
                if safe.updated {
                    println!("✔ AI 接口配置已保存到 nodes.json（0600）");
                }
                println!("  协议：{}", safe.provider);
                println!("  地址：{}", safe.endpoint);
                println!("  模型：{}", safe.model);
                let key = if safe.api_key_masked.is_empty() {
                    "（未配置，使用本地规则/诊断引擎）".to_string()
                } else {
                    safe.api_key_masked.clone()
                };
                println!("  密钥：{key}");
            }
            0
        }
        Err(e) => {
            eprintln!("✘ {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        saved: Vec<(String, Option<OsString>)>,
    }

    impl EnvGuard {
        fn clear_ai() -> Self {
            let names = [
                "PROXYCTL_AI_PROVIDER",
                "PROXYCTL_AI_ENDPOINT",
                "PROXYCTL_AI_MODEL",
                "PROXYCTL_AI_API_KEY",
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
            ];
            let saved = names
                .iter()
                .map(|name| (name.to_string(), std::env::var_os(name)))
                .collect();
            for name in names {
                std::env::remove_var(name);
            }
            Self { saved }
        }

        fn set(&self, name: &str, value: &str) {
            std::env::set_var(name, value);
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (name, value) in &self.saved {
                match value {
                    Some(v) => std::env::set_var(name, v),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    #[test]
    fn mask_secret_matches_python_rules() {
        assert_eq!(mask_secret(""), "");
        assert_eq!(mask_secret("   "), "");
        assert_eq!(mask_secret("abc"), "***");
        assert_eq!(mask_secret("12345678"), "********");
        assert_eq!(mask_secret("sk-1234567890"), "sk-1...7890");
        assert_eq!(mask_secret("  密钥一二三四五六七八  "), "密钥一二...五六七八");
    }

    #[test]
    fn effective_ai_cfg_defaults_and_cfg_override() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = EnvGuard::clear_ai();

        let eff = effective_ai_cfg(&json!({}));
        assert_eq!(eff.provider, "openai");
        assert_eq!(eff.endpoint, "https://api.openai.com/v1");
        assert_eq!(eff.model, "gpt-4o-mini");
        assert_eq!(eff.api_key, "");
        assert!(!eff.configured);
        assert_eq!(eff.source, "default");

        let cfg = json!({
            "client": {
                "ai": {
                    "provider": " Anthropic ",
                    "endpoint": " https://api.anthropic.com/// ",
                    "model": " claude-test ",
                    "api_key": " sk-ant-secret-key "
                }
            }
        });
        let eff = effective_ai_cfg(&cfg);
        assert_eq!(eff.provider, "anthropic");
        assert_eq!(eff.endpoint, "https://api.anthropic.com");
        assert_eq!(eff.model, "claude-test");
        assert_eq!(eff.api_key, "sk-ant-secret-key");
        assert!(eff.configured);
        assert_eq!(eff.source, "nodes.json");
    }

    #[test]
    fn effective_ai_cfg_env_fallback_and_ollama() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = EnvGuard::clear_ai();

        let cfg = json!({"client": {"ai": {"provider": "openai", "api_key": "cfg-key"}}});
        let env = EnvGuard::clear_ai();
        env.set("PROXYCTL_AI_PROVIDER", "ollama");
        env.set("OPENAI_API_KEY", "env-openai-key");
        let eff = effective_ai_cfg(&cfg);
        assert_eq!(eff.provider, "ollama");
        assert_eq!(eff.endpoint, "http://127.0.0.1:11434/v1");
        assert_eq!(eff.model, "qwen2.5:7b");
        // cfg 中的 api_key 优先于 provider 对应的环境变量
        assert_eq!(eff.api_key, "cfg-key");
        assert!(eff.configured);
        assert_eq!(eff.source, "env");

        let env = EnvGuard::clear_ai();
        env.set("PROXYCTL_AI_PROVIDER", "anthropic");
        env.set("ANTHROPIC_API_KEY", "sk-ant-env-key");
        let eff = effective_ai_cfg(&json!({}));
        assert_eq!(eff.endpoint, "https://api.anthropic.com");
        assert_eq!(eff.model, "claude-sonnet-4-20250514");
        assert_eq!(eff.api_key, "sk-ant-env-key");
        assert!(eff.configured);
        assert_eq!(eff.source, "env");

        let env = EnvGuard::clear_ai();
        env.set("PROXYCTL_AI_PROVIDER", "ollama");
        let eff = effective_ai_cfg(&json!({}));
        assert!(eff.configured);
        assert_eq!(eff.api_key, "");
    }

    #[test]
    fn ai_config_writes_0600_and_redacts_key() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = EnvGuard::clear_ai();
        let td = tempfile::tempdir().unwrap();
        let paths = Paths::new(td.path());

        // 缺少 nodes.json 时报错，不会隐式创建
        let err = ai_config_safe(&paths, &AiConfigArgs::default()).unwrap_err();
        assert!(err.to_string().contains("配置文件不存在"));

        let mut cfg = proxyctl_core::config::default_cfg();
        cfg["client"]["ai"] = json!({});
        proxyctl_core::config::save_cfg(&paths, &cfg).unwrap();

        let args = AiConfigArgs {
            provider: Some("openai".to_string()),
            endpoint: Some(" https://api.openai.com/v1/ ".to_string()),
            model: Some(" gpt-test ".to_string()),
            api_key: Some(" sk-super-secret-key-1234 ".to_string()),
            json: true,
        };
        let safe = ai_config_safe(&paths, &args).unwrap();
        assert!(safe.ok);
        assert_eq!(safe.provider, "openai");
        assert_eq!(safe.endpoint, "https://api.openai.com/v1");
        assert_eq!(safe.model, "gpt-test");
        assert!(safe.has_api_key);
        assert_eq!(safe.api_key_masked, "sk-s...1234");
        assert!(safe.configured);
        assert!(safe.updated);
        let serialized = serde_json::to_string(&safe).unwrap();
        assert!(!serialized.contains("sk-super-secret-key-1234"));
        assert!(!serialized.contains("super-secret"));

        let saved = proxyctl_core::config::load_cfg(&paths, false).unwrap();
        assert_eq!(
            saved["client"]["ai"]["api_key"].as_str(),
            Some("sk-super-secret-key-1234")
        );
        let mode = std::fs::metadata(paths.nodes_json())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        // 不传参数时不写盘，updated=false，但输出仍为脱敏值
        let safe2 = ai_config_safe(&paths, &AiConfigArgs::default()).unwrap();
        assert!(!safe2.updated);
        assert_eq!(safe2.api_key_masked, "sk-s...1234");

        // 命令返回 0（JSON 输出不包含明文）
        let rc = cmd_ai_config(&paths, &args);
        assert_eq!(rc, 0);
    }
}
