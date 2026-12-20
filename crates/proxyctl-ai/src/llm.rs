//! LLM HTTP 调用（OpenAI 兼容 / Anthropic / Ollama）与 JSON 提取。

use crate::config::EffectiveAiCfg;
use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;
use url::Url;

fn is_local_url(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// 调用 LLM。返回模型输出文本；未配置、HTTP 错误或解析失败返回 `Err`。
pub fn call_llm(
    eff: &EffectiveAiCfg,
    system_prompt: &str,
    user_prompt: &str,
    timeout_secs: u64,
    proxy_port: Option<u16>,
) -> Result<String> {
    if !eff.configured {
        bail!("未配置 AI API Key（可使用 proxyctl ai-config 设置，或使用 Ollama 本地模型）");
    }

    let anthropic = eff.provider == "anthropic";
    let url = if anthropic {
        if eff.endpoint.ends_with("/messages") {
            eff.endpoint.clone()
        } else {
            format!("{}/v1/messages", eff.endpoint)
        }
    } else if eff.endpoint.ends_with("/chat/completions") {
        eff.endpoint.clone()
    } else {
        format!("{}/chat/completions", eff.endpoint)
    };

    let payload = if anthropic {
        json!({
            "model": eff.model,
            "max_tokens": 1200,
            "system": system_prompt,
            "messages": [{"role": "user", "content": user_prompt}],
        })
    } else {
        json!({
            "model": eff.model,
            "temperature": 0.2,
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": user_prompt},
            ],
        })
    };

    let mut builder = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_secs));
    // 本地 Ollama 不走代理；远程 API 显式指定本地混合代理端口，或沿用系统/环境代理。
    if is_local_url(&url) {
        builder = builder.no_proxy();
    } else if let Some(port) = proxy_port {
        let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{port}"))
            .map_err(|e| anyhow!("LLM 请求失败：{e}"))?;
        builder = builder.no_proxy().proxy(proxy);
    }
    let client = builder
        .build()
        .map_err(|e| anyhow!("LLM 请求失败：{e}"))?;

    let mut req = client.post(&url);
    if anthropic {
        req = req
            .header("x-api-key", &eff.api_key)
            .header("anthropic-version", "2023-06-01");
    } else if !eff.api_key.is_empty() {
        req = req.header("Authorization", format!("Bearer {}", eff.api_key));
    }

    let resp = req
        .json(&payload)
        .send()
        .map_err(|e| anyhow!("LLM 请求失败：{e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let bytes = resp.bytes().unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let detail = truncate_chars(&text, 240);
        bail!("LLM HTTP {}：{}", status.as_u16(), detail);
    }
    let bytes = resp
        .bytes()
        .map_err(|e| anyhow!("LLM 请求失败：{e}"))?;
    let body_text = String::from_utf8_lossy(&bytes);
    let body: Value = serde_json::from_str(&body_text)
        .map_err(|e| anyhow!("LLM 请求失败：{e}"))?;

    if anthropic {
        let mut texts: Vec<String> = Vec::new();
        if let Some(blocks) = body.get("content").and_then(Value::as_array) {
            for b in blocks {
                if b.get("type").and_then(Value::as_str) == Some("text") {
                    let t = b.get("text").and_then(Value::as_str).unwrap_or("");
                    texts.push(t.to_string());
                }
            }
        }
        return Ok(texts.join("\n").trim().to_string());
    }

    let choices = body.get("choices").and_then(Value::as_array);
    let choices = match choices {
        Some(c) if !c.is_empty() => c,
        _ => bail!("LLM 返回空 choices"),
    };
    let msg = choices[0]
        .get("message")
        .and_then(Value::as_object)
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(msg)
}

/// 从模型输出中提取第一个合法 JSON（优先 ```json 代码块）。
pub fn extract_json_block(text: &str) -> Option<Value> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    static FENCE_RE: OnceLock<Regex> = OnceLock::new();
    let re = FENCE_RE.get_or_init(|| {
        Regex::new(r"```(?:json)?\s*([\s\S]*?)```").expect("valid json fence regex")
    });
    let candidate = match re.captures(text) {
        Some(caps) => caps.get(1).map(|m| m.as_str().trim()).unwrap_or(""),
        None => text,
    };
    if let Ok(v) = serde_json::from_str::<Value>(candidate) {
        return Some(v);
    }
    for (idx, ch) in candidate.char_indices() {
        if ch == '{' || ch == '[' {
            if let Ok(v) = serde_json::from_str::<Value>(&candidate[idx..]) {
                return Some(v);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_json_block_plain_and_fenced() {
        assert_eq!(extract_json_block(""), None);
        assert_eq!(extract_json_block("   "), None);
        assert_eq!(
            extract_json_block(r#"{"a": 1, "b": [true, null]}"#),
            Some(json!({"a": 1, "b": [true, null]}))
        );
        assert_eq!(
            extract_json_block("```json\n{\"a\": 1}\n```"),
            Some(json!({"a": 1}))
        );
        assert_eq!(
            extract_json_block("说明文字\n```\n[1, 2, 3]\n```\n结尾"),
            Some(json!([1, 2, 3]))
        );
    }

    #[test]
    fn extract_json_block_scans_object_start() {
        assert_eq!(
            extract_json_block("结果如下：{\"ok\": true}"),
            Some(json!({"ok": true}))
        );
        // 与 Python 一致：从第一个 { 到结尾整体不是合法 JSON，继续尝试下一个起点。
        assert_eq!(
            extract_json_block("noise {\"a\":1} noise {\"b\":2}"),
            Some(json!({"b": 2}))
        );
        // 代码块优先，且代码块内失败时不会回退到代码块外的 JSON。
        assert_eq!(extract_json_block("{\"outer\":1}\n```json\nnot json\n```"), None);
        assert_eq!(extract_json_block("没有 JSON"), None);
        assert_eq!(extract_json_block("{\"broken\": "), None);
    }

    #[test]
    fn call_llm_unconfigured_error() {
        let eff = EffectiveAiCfg::default();
        let err = call_llm(&eff, "sys", "user", 1, None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "未配置 AI API Key（可使用 proxyctl ai-config 设置，或使用 Ollama 本地模型）"
        );
    }

    #[test]
    fn local_url_detection_matches_python_hosts() {
        assert!(is_local_url("http://127.0.0.1:11434/v1/chat/completions"));
        assert!(is_local_url("http://localhost:11434/v1/chat/completions"));
        assert!(is_local_url("http://[::1]:11434/v1/chat/completions"));
        assert!(!is_local_url("https://api.openai.com/v1/chat/completions"));
        assert!(!is_local_url("not a url"));
    }
}
