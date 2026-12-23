use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const DEFAULT_ASSISTANT_NAME: &str = "Barycenter";
const MAX_NAME_CHARS: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssistantIdentity {
    pub assistant_name: String,
    pub wake_word: String,
}

impl Default for AssistantIdentity {
    fn default() -> Self {
        Self {
            assistant_name: DEFAULT_ASSISTANT_NAME.to_string(),
            wake_word: DEFAULT_ASSISTANT_NAME.to_ascii_lowercase(),
        }
    }
}

static CURRENT: Mutex<AssistantIdentity> = Mutex::new(AssistantIdentity {
    assistant_name: String::new(),
    wake_word: String::new(),
});

pub fn identity_path(data_dir: &Path) -> PathBuf {
    data_dir.join("assistant.json")
}

pub fn sanitize_assistant_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-' || *c == '_')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        DEFAULT_ASSISTANT_NAME.to_string()
    } else {
        trimmed.chars().take(MAX_NAME_CHARS).collect()
    }
}

pub fn sanitize_wake_word(raw: &str, assistant_name: &str) -> String {
    let cleaned: String = raw
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.trim().is_empty() {
        assistant_name.to_ascii_lowercase()
    } else {
        cleaned.chars().take(MAX_NAME_CHARS).collect()
    }
}

pub fn normalize_identity(assistant_name: &str, wake_word: &str) -> AssistantIdentity {
    let assistant_name = sanitize_assistant_name(assistant_name);
    let wake_word = sanitize_wake_word(wake_word, &assistant_name);
    AssistantIdentity {
        assistant_name,
        wake_word,
    }
}

pub fn load_identity(data_dir: &Path) -> AssistantIdentity {
    let loaded = std::fs::read_to_string(identity_path(data_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<AssistantIdentity>(&s).ok())
        .map(|id| normalize_identity(&id.assistant_name, &id.wake_word))
        .unwrap_or_default();
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = loaded.clone();
    loaded
}

pub fn save_identity(data_dir: &Path, assistant_name: &str, wake_word: &str) -> Result<AssistantIdentity, String> {
    let identity = normalize_identity(assistant_name, wake_word);
    let json = serde_json::to_string_pretty(&identity).map_err(|e| e.to_string())?;
    std::fs::write(identity_path(data_dir), json).map_err(|e| e.to_string())?;
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = identity.clone();
    crate::handsfree::set_wake_word(&identity.wake_word);
    Ok(identity)
}

pub fn current_identity() -> AssistantIdentity {
    let guard = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if guard.assistant_name.is_empty() {
        AssistantIdentity::default()
    } else {
        guard.clone()
    }
}

pub fn current_assistant_name() -> String {
    current_identity().assistant_name
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_sanitizes_custom_names() {
        let def = AssistantIdentity::default();
        assert_eq!(def.assistant_name, "Barycenter");
        assert_eq!(def.wake_word, "barycenter");

        let id = normalize_identity("  Nova Bot!! ", "");
        assert_eq!(id.assistant_name, "Nova Bot");
        assert_eq!(id.wake_word, "nova bot");

        let custom = normalize_identity("Pixel", "Hey Pixel");
        assert_eq!(custom.wake_word, "hey pixel");
    }

    #[test]
    fn persists_identity_round_trip() {
        let dir = std::env::temp_dir().join(format!("barycenter_identity_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let saved = save_identity(&dir, "Orion", "orion").unwrap();
        let loaded = load_identity(&dir);
        assert_eq!(saved, loaded);
        assert_eq!(loaded.assistant_name, "Orion");
        let _ = std::fs::remove_dir_all(dir);
    }
}
