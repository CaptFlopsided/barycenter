use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEntry {
    pub label: String,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub has_api_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmConfig {
    pub active_provider: String,
    #[serde(default)]
    pub thinking_enabled: bool,
    #[serde(default)]
    pub setup_complete: bool,
    pub ollama: ProviderEntry,
    pub openai_api: ProviderEntry,
    pub custom_openai: ProviderEntry,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            active_provider: "ollama".to_string(),
            thinking_enabled: false,
            setup_complete: false,
            ollama: ProviderEntry {
                label: "Ollama (Local)".to_string(),
                base_url: "http://127.0.0.1:11434/v1".to_string(),
                model: "llama3.2".to_string(),
                has_api_key: false,
            },
            openai_api: ProviderEntry {
                label: "OpenAI API".to_string(),
                base_url: "https://api.openai.com/v1".to_string(),
                model: "gpt-4o-mini".to_string(),
                has_api_key: false,
            },
            custom_openai: ProviderEntry {
                label: "Custom OpenAI-Compatible".to_string(),
                base_url: "http://127.0.0.1:1234/v1".to_string(),
                model: "local-model".to_string(),
                has_api_key: false,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmStatus {
    pub active_provider: String,
    pub config: LlmConfig,
    pub needs_setup: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderTestResult {
    pub ok: bool,
    pub provider: String,
    pub latency_ms: u128,
    pub message: String,
}

#[derive(Clone)]
pub struct LlmRouter {
    data_dir: PathBuf,
    client: reqwest::Client,
}

impl LlmRouter {
    pub fn new(data_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { data_dir, client }
    }

    fn config_path(&self) -> PathBuf {
        self.data_dir.join("llm_config.json")
    }

    fn secrets_path(&self) -> PathBuf {
        self.data_dir.join("secrets.json")
    }

    pub fn load_config(&self) -> LlmConfig {
        let mut cfg = std::fs::read_to_string(self.config_path())
            .ok()
            .and_then(|s| serde_json::from_str::<LlmConfig>(&s).ok())
            .unwrap_or_default();
        if !matches!(cfg.active_provider.as_str(), "ollama" | "openai_api" | "custom_openai") {
            cfg.active_provider = "ollama".to_string();
        }
        if cfg.ollama.base_url.trim().is_empty() {
            cfg.ollama.base_url = "http://127.0.0.1:11434/v1".to_string();
        }
        if cfg.openai_api.base_url.trim().is_empty() {
            cfg.openai_api.base_url = "https://api.openai.com/v1".to_string();
        }
        cfg.openai_api.has_api_key = self.read_api_key("openai_api").is_some();
        cfg.custom_openai.has_api_key = self.read_api_key("custom_openai").is_some();
        cfg
    }

    pub fn set_active_provider(&self, provider: &str) -> Result<LlmStatus, String> {
        let mut cfg = self.load_config();
        match provider {
            "ollama" | "openai_api" | "custom_openai" => {
                cfg.active_provider = provider.to_string();
                self.save_config(&cfg, None, None)?;
                Ok(self.status())
            }
            _ => Err(format!("Unknown provider: {}", provider)),
        }
    }

    pub fn set_thinking_enabled(&self, enabled: bool) -> Result<LlmStatus, String> {
        let mut cfg = self.load_config();
        cfg.thinking_enabled = enabled;
        self.save_config(&cfg, None, None)?;
        Ok(self.status())
    }

    pub fn mark_setup_complete(&self) -> Result<LlmStatus, String> {
        let mut cfg = self.load_config();
        cfg.setup_complete = true;
        self.save_config(&cfg, None, None)?;
        Ok(self.status())
    }

    pub fn save_config(
        &self,
        cfg: &LlmConfig,
        openai_key: Option<String>,
        custom_key: Option<String>,
    ) -> Result<(), String> {
        let mut clean = cfg.clone();
        if let Some(k) = openai_key {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                self.save_api_key("openai_api", trimmed)?;
            }
        }
        if let Some(k) = custom_key {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                self.save_api_key("custom_openai", trimmed)?;
            }
        }
        clean.openai_api.has_api_key = self.read_api_key("openai_api").is_some();
        clean.custom_openai.has_api_key = self.read_api_key("custom_openai").is_some();
        write_json_file(
            &self.config_path(),
            &serde_json::to_value(&clean).map_err(|e| e.to_string())?,
        )
    }

    fn read_api_key(&self, provider: &str) -> Option<String> {
        if provider == "openai_api" {
            if let Ok(k) = std::env::var("OPENAI_API_KEY") {
                if !k.trim().is_empty() {
                    return Some(k);
                }
            }
        }
        let raw = std::fs::read_to_string(self.secrets_path()).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        v.get("api_keys")?
            .get(provider)?
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
    }

    fn save_api_key(&self, provider: &str, key: &str) -> Result<(), String> {
        let path = self.secrets_path();
        let mut root = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let mut keys = root
            .get("api_keys")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        keys.insert(provider.to_string(), serde_json::Value::String(key.to_string()));
        root.insert("api_keys".to_string(), serde_json::Value::Object(keys));
        write_json_file(&path, &serde_json::Value::Object(root))
    }

    pub fn status(&self) -> LlmStatus {
        let cfg = self.load_config();
        let needs_setup = !cfg.setup_complete
            && !(cfg.active_provider == "openai_api" && cfg.openai_api.has_api_key)
            && !(cfg.active_provider == "custom_openai" && !cfg.custom_openai.base_url.trim().is_empty());
        LlmStatus {
            active_provider: cfg.active_provider.clone(),
            needs_setup: needs_setup && !cfg.setup_complete,
            config: cfg,
        }
    }

    fn active_target(&self, cfg: &LlmConfig) -> Result<(String, String, Option<String>, Option<bool>), String> {
        match cfg.active_provider.as_str() {
            "openai_api" => {
                let key = self
                    .read_api_key("openai_api")
                    .ok_or_else(|| "OpenAI API key is not configured yet.".to_string())?;
                Ok((
                    cfg.openai_api.base_url.clone(),
                    cfg.openai_api.model.clone(),
                    Some(key),
                    None,
                ))
            }
            "custom_openai" => {
                if cfg.custom_openai.base_url.trim().is_empty() {
                    return Err("Custom provider base URL is not configured yet.".to_string());
                }
                Ok((
                    cfg.custom_openai.base_url.clone(),
                    cfg.custom_openai.model.clone(),
                    self.read_api_key("custom_openai"),
                    Some(cfg.thinking_enabled),
                ))
            }
            _ => Ok((
                cfg.ollama.base_url.clone(),
                cfg.ollama.model.clone(),
                None,
                Some(cfg.thinking_enabled),
            )),
        }
    }

    pub async fn chat(&self, messages: Vec<serde_json::Value>) -> Result<String, String> {
        let cfg = self.load_config();
        let (base, model, key, thinking) = self.active_target(&cfg)?;
        self.chat_openai_compat(&base, &model, key.as_deref(), messages, thinking)
            .await
    }

    async fn chat_openai_compat(
        &self,
        base_url: &str,
        model: &str,
        api_key: Option<&str>,
        messages: Vec<serde_json::Value>,
        local_thinking: Option<bool>,
    ) -> Result<String, String> {
        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let mut body = serde_json::json!({
            "model": model,
            "messages": messages,
            "temperature": 0.7,
            "max_tokens": if local_thinking == Some(true) { 1400 } else { 700 }
        });
        if let Some(enable_thinking) = local_thinking {
            body["chat_template_kwargs"] = serde_json::json!({ "enable_thinking": enable_thinking });
        }
        let mut req = self.client.post(&url).json(&body);
        if let Some(k) = api_key {
            req = req.bearer_auth(k);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Connection error ({})", e.without_url()))?;
        let status = resp.status();
        let data: serde_json::Value = resp
            .json()
            .await
            .map_err(|_| format!("Invalid JSON response (HTTP {})", status.as_u16()))?;
        if !status.is_success() {
            return Err(format!("Provider returned HTTP {}", status.as_u16()));
        }
        data.pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .ok_or_else(|| "Provider response missing message content".to_string())
    }

    pub async fn test_provider(&self, provider: Option<String>) -> ProviderTestResult {
        let cfg = self.load_config();
        let target = provider.unwrap_or_else(|| cfg.active_provider.clone());
        let start = std::time::Instant::now();
        let quick_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| self.client.clone());

        let result: Result<String, String> = match target.as_str() {
            "openai_api" => {
                if let Some(key) = self.read_api_key("openai_api") {
                    let url = format!("{}/models", cfg.openai_api.base_url.trim_end_matches('/'));
                    match quick_client.get(&url).bearer_auth(key).send().await {
                        Ok(r) if r.status().is_success() => {
                            Ok("OpenAI API reachable and key accepted.".to_string())
                        }
                        Ok(r) => Err(format!("OpenAI API returned HTTP {}", r.status().as_u16())),
                        Err(_) => Err("Could not reach OpenAI API.".to_string()),
                    }
                } else {
                    Err("No OpenAI API key saved.".to_string())
                }
            }
            "custom_openai" => {
                let url = format!("{}/models", cfg.custom_openai.base_url.trim_end_matches('/'));
                let mut req = quick_client.get(&url);
                if let Some(key) = self.read_api_key("custom_openai") {
                    req = req.bearer_auth(key);
                }
                match req.send().await {
                    Ok(r) if r.status().is_success() => {
                        Ok(format!("Custom endpoint {} online.", cfg.custom_openai.base_url))
                    }
                    Ok(r) => Err(format!("Custom endpoint returned HTTP {}", r.status().as_u16())),
                    Err(_) => Err(format!("Custom endpoint {} unreachable.", cfg.custom_openai.base_url)),
                }
            }
            _ => {
                let url = format!("{}/models", cfg.ollama.base_url.trim_end_matches('/'));
                match quick_client.get(&url).send().await {
                    Ok(r) if r.status().is_success() => {
                        Ok(format!("Ollama online at {}.", cfg.ollama.base_url))
                    }
                    Ok(r) => Err(format!("Ollama returned HTTP {}", r.status().as_u16())),
                    Err(_) => Err(format!(
                        "Ollama unreachable at {}. Start Ollama or choose another provider.",
                        cfg.ollama.base_url
                    )),
                }
            }
        };

        let latency_ms = start.elapsed().as_millis();
        match result {
            Ok(message) => ProviderTestResult {
                ok: true,
                provider: target,
                latency_ms,
                message,
            },
            Err(message) => ProviderTestResult {
                ok: false,
                provider: target,
                latency_ms,
                message,
            },
        }
    }
}

fn write_json_file(path: &Path, val: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub fn openai_stream_delta(payload: &str) -> Option<String> {
    let p = payload.trim();
    if p.is_empty() || p == "[DONE]" {
        return None;
    }
    let ev: serde_json::Value = serde_json::from_str(p).ok()?;
    ev.pointer("/choices/0/delta/content")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

#[derive(Debug, Clone)]
pub struct StreamOutcome {
    pub text: String,
    pub cancelled: bool,
}

async fn pump_sse_lines<F>(
    mut resp: reqwest::Response,
    cancel: &std::sync::atomic::AtomicBool,
    mut on_data: F,
) -> Result<bool, String>
where
    F: FnMut(&str),
{
    let mut pending: Vec<u8> = Vec::new();
    loop {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(true);
        }
        let chunk = loop {
            tokio::select! {
                c = resp.chunk() => {
                    break match c {
                        Ok(c) => c,
                        Err(e) => return Err(format!("Stream read error ({})", e.without_url())),
                    };
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(40)) => {
                    if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                        return Ok(true);
                    }
                }
            }
        };
        let Some(bytes) = chunk else { break; };
        pending.extend_from_slice(&bytes);
        while let Some(pos) = pending.iter().position(|b| *b == b'\n') {
            let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            let trimmed = line.trim();
            if let Some(payload) = trimmed.strip_prefix("data:") {
                on_data(payload.trim());
            }
        }
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(true);
        }
    }
    if !pending.is_empty() {
        let line = String::from_utf8_lossy(&pending);
        let trimmed = line.trim();
        if let Some(payload) = trimmed.strip_prefix("data:") {
            on_data(payload.trim());
        }
    }
    Ok(false)
}

impl LlmRouter {
    pub async fn chat_stream<F>(
        &self,
        messages: Vec<serde_json::Value>,
        cancel: &std::sync::atomic::AtomicBool,
        mut on_delta: F,
    ) -> Result<StreamOutcome, String>
    where
        F: FnMut(&str),
    {
        let cfg = self.load_config();
        let (base, model, key, thinking) = self.active_target(&cfg)?;
        self.stream_openai_compat(
            &base,
            &model,
            key.as_deref(),
            messages,
            thinking,
            cancel,
            &mut on_delta,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_openai_compat<F>(
        &self,
        base_url: &str,
        model: &str,
        api_key: Option<&str>,
        messages: Vec<serde_json::Value>,
        local_thinking: Option<bool>,
        cancel: &std::sync::atomic::AtomicBool,
        on_delta: &mut F,
    ) -> Result<StreamOutcome, String>
    where
        F: FnMut(&str),
    {
        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let mut body = serde_json::json!({
            "model": model,
            "messages": messages,
            "temperature": 0.7,
            "max_tokens": if local_thinking == Some(true) { 1400 } else { 700 },
            "stream": true
        });
        if let Some(enable_thinking) = local_thinking {
            body["chat_template_kwargs"] = serde_json::json!({ "enable_thinking": enable_thinking });
        }
        let mut req = self.client.post(&url).json(&body).timeout(std::time::Duration::from_secs(300));
        if let Some(k) = api_key {
            req = req.bearer_auth(k);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Connection error ({})", e.without_url()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("Provider returned HTTP {}", status.as_u16()));
        }
        let mut acc = String::new();
        let cancelled = pump_sse_lines(resp, cancel, |payload| {
            if let Some(delta) = openai_stream_delta(payload) {
                acc.push_str(&delta);
                on_delta(&delta);
            }
        })
        .await?;
        if acc.trim().is_empty() && !cancelled {
            return Err("Provider stream completed without text output".to_string());
        }
        Ok(StreamOutcome {
            text: acc.trim().to_string(),
            cancelled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_providers_are_public_and_local_first() {
        let cfg = LlmConfig::default();
        assert_eq!(cfg.active_provider, "ollama");
        assert_eq!(cfg.ollama.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(cfg.openai_api.base_url, "https://api.openai.com/v1");
        assert!(!cfg.setup_complete);
    }

    #[test]
    fn parses_streaming_deltas_for_openai() {
        assert_eq!(
            openai_stream_delta(r#"{"choices":[{"delta":{"content":"lo"}}]}"#).as_deref(),
            Some("lo")
        );
        assert_eq!(openai_stream_delta(r#"{"choices":[{"delta":{}}]}"#), None);
        assert_eq!(openai_stream_delta("[DONE]"), None);
    }

    #[test]
    fn cancelled_stream_outcome_keeps_partial_text() {
        let out = StreamOutcome {
            text: "partial".into(),
            cancelled: true,
        };
        assert!(out.cancelled);
        assert_eq!(out.text, "partial");
    }
}
