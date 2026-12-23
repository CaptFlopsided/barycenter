use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IntegrationsConfig {
    #[serde(default)]
    pub ha_url: String,
    #[serde(default)]
    pub stt_url: String,
    #[serde(default)]
    pub tts_url: String,
    #[serde(default)]
    pub vision_url: String,
    #[serde(default)]
    pub vision_model: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct IntegrationsStatus {
    pub config: IntegrationsConfig,
    pub ha_configured: bool,
    pub ha_has_token: bool,
    pub stt_configured: bool,
    pub tts_configured: bool,
    pub vision_configured: bool,
}

fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("integrations.json")
}

fn secrets_path(data_dir: &Path) -> PathBuf {
    data_dir.join("secrets.json")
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

pub fn load_config(data_dir: &Path) -> IntegrationsConfig {
    std::fs::read_to_string(config_path(data_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<IntegrationsConfig>(&s).ok())
        .unwrap_or_default()
}

pub fn save_config(data_dir: &Path, cfg: &IntegrationsConfig, ha_token: Option<String>) -> Result<(), String> {
    let mut clean = cfg.clone();
    clean.ha_url = clean.ha_url.trim().trim_end_matches('/').to_string();
    clean.stt_url = clean.stt_url.trim().to_string();
    clean.tts_url = clean.tts_url.trim().to_string();
    clean.vision_url = clean.vision_url.trim().to_string();
    clean.vision_model = clean.vision_model.trim().to_string();
    if let Some(tok) = ha_token {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            save_ha_token(data_dir, trimmed)?;
        }
    }
    write_json_file(
        &config_path(data_dir),
        &serde_json::to_value(&clean).map_err(|e| e.to_string())?,
    )
}

pub fn load_ha_token(data_dir: &Path) -> Option<String> {
    if let Ok(raw) = std::fs::read_to_string(secrets_path(data_dir)) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(tok) = v
                .get("home_assistant_token")
                .and_then(|x| x.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                return Some(tok.trim().to_string());
            }
            if let Some(tok) = v
                .pointer("/api_keys/home_assistant")
                .and_then(|x| x.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                return Some(tok.trim().to_string());
            }
        }
    }
    std::env::var("HA_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
}

fn save_ha_token(data_dir: &Path, token: &str) -> Result<(), String> {
    let path = secrets_path(data_dir);
    let mut root = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    root.insert(
        "home_assistant_token".to_string(),
        serde_json::Value::String(token.to_string()),
    );
    write_json_file(&path, &serde_json::Value::Object(root))
}

pub fn ha_base_url(data_dir: &Path) -> Option<String> {
    let url = load_config(data_dir).ha_url;
    if url.trim().is_empty() {
        None
    } else {
        Some(url)
    }
}

pub fn stt_url(data_dir: &Path) -> Option<String> {
    let url = load_config(data_dir).stt_url;
    if url.trim().is_empty() {
        None
    } else {
        Some(url)
    }
}

pub fn tts_url(data_dir: &Path) -> Option<String> {
    let url = load_config(data_dir).tts_url;
    if url.trim().is_empty() {
        None
    } else {
        Some(url)
    }
}

pub fn vision_url(data_dir: &Path) -> Option<String> {
    let url = load_config(data_dir).vision_url;
    if url.trim().is_empty() {
        None
    } else {
        Some(url)
    }
}

pub fn status(data_dir: &Path) -> IntegrationsStatus {
    let config = load_config(data_dir);
    IntegrationsStatus {
        ha_configured: !config.ha_url.trim().is_empty(),
        ha_has_token: load_ha_token(data_dir).is_some(),
        stt_configured: !config.stt_url.trim().is_empty(),
        tts_configured: !config.tts_url.trim().is_empty(),
        vision_configured: !config.vision_url.trim().is_empty(),
        config,
    }
}

pub const NOT_CONFIGURED: &str = "Not configured";

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir() -> PathBuf {
        let p = std::env::temp_dir().join(format!("barycenter_integrations_{}", Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn empty_integrations_are_unconfigured() {
        let dir = temp_dir();
        let st = status(&dir);
        assert!(!st.ha_configured);
        assert!(!st.stt_configured);
        assert!(!st.tts_configured);
        assert!(!st.vision_configured);
        assert!(ha_base_url(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saves_urls_and_token_without_echoing_secret() {
        let dir = temp_dir();
        let cfg = IntegrationsConfig {
            ha_url: "http://127.0.0.1:8123/".into(),
            stt_url: "http://127.0.0.1:8080/inference".into(),
            tts_url: "http://127.0.0.1:5000/synthesize".into(),
            vision_url: "http://127.0.0.1:8081/describe".into(),
            vision_model: "local-vision".into(),
        };
        save_config(&dir, &cfg, Some("secret-token".into())).unwrap();
        let loaded = load_config(&dir);
        assert_eq!(loaded.ha_url, "http://127.0.0.1:8123");
        assert_eq!(load_ha_token(&dir).as_deref(), Some("secret-token"));
        let st = status(&dir);
        assert!(st.ha_configured && st.ha_has_token && st.stt_configured);
        let raw = std::fs::read_to_string(dir.join("integrations.json")).unwrap();
        assert!(!raw.contains("secret-token"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
