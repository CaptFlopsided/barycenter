use crate::conversation::ChatMessage;
use crate::memory::MemoryEntry;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const MAX_SUBAGENTS: usize = 20;
pub const MAX_SUBAGENT_FILE_BYTES: usize = 64 * 1024;
pub const MAX_SUBAGENT_NAME_CHARS: usize = 40;
pub const MAX_SUBAGENT_INSTRUCTIONS: usize = 2000;
pub const MAX_SUBAGENT_MESSAGES: usize = 24;
pub const MAX_SUBAGENT_MEMORIES: usize = 200;
pub const MAX_SUBAGENT_MEMORY_CHARS: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubAgentProfile {
    pub id: String,
    pub name: String,
    pub role: String,
    pub instructions: String,
    #[serde(default)]
    pub model_override: String,
    #[serde(default)]
    pub allow_desktop_control: bool,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub memories: Vec<MemoryEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SubAgentSummary {
    pub id: String,
    pub name: String,
    pub role: String,
    pub model_override: String,
    pub allow_desktop_control: bool,
    pub memory_count: usize,
    pub message_count: usize,
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        text.chars().take(max_chars).collect::<String>().trim_end().to_string()
    }
}

pub fn subagents_dir(data_dir: &Path) -> PathBuf {
    let dir = data_dir.join("subagents");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn profile_path(data_dir: &Path, id: &str) -> PathBuf {
    subagents_dir(data_dir).join(format!("{}.json", sanitize_id(id)))
}

pub fn sanitize_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        Uuid::new_v4().to_string()
    } else {
        cleaned
    }
}

fn enforce_caps(profile: &mut SubAgentProfile) {
    profile.name = truncate_chars(profile.name.trim(), MAX_SUBAGENT_NAME_CHARS);
    if profile.name.is_empty() {
        profile.name = "Specialist".to_string();
    }
    profile.role = truncate_chars(profile.role.trim(), 80);
    profile.instructions = truncate_chars(profile.instructions.trim(), MAX_SUBAGENT_INSTRUCTIONS);
    profile.model_override = truncate_chars(profile.model_override.trim(), 80);
    if profile.messages.len() > MAX_SUBAGENT_MESSAGES {
        let drop = profile.messages.len() - MAX_SUBAGENT_MESSAGES;
        profile.messages.drain(0..drop);
    }
    for mem in &mut profile.memories {
        mem.content = truncate_chars(&mem.content, MAX_SUBAGENT_MEMORY_CHARS);
    }
    if profile.memories.len() > MAX_SUBAGENT_MEMORIES {
        profile.memories.sort_by(|a, b| a.updated_at.cmp(&b.updated_at));
        let drop = profile.memories.len() - MAX_SUBAGENT_MEMORIES;
        profile.memories.drain(0..drop);
    }
}

fn write_profile(data_dir: &Path, profile: &SubAgentProfile) -> Result<(), String> {
    let mut capped = profile.clone();
    enforce_caps(&mut capped);
    let json = serde_json::to_vec(&capped).map_err(|e| e.to_string())?;
    if json.len() > MAX_SUBAGENT_FILE_BYTES {
        return Err("Sub-agent profile exceeds the 64 KB storage cap".to_string());
    }
    std::fs::write(profile_path(data_dir, &capped.id), json).map_err(|e| e.to_string())
}

pub fn list_subagents(data_dir: &Path) -> Vec<SubAgentSummary> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(subagents_dir(data_dir)) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Ok(profile) = read_profile_path(&path) {
            out.push(SubAgentSummary {
                id: profile.id,
                name: profile.name,
                role: profile.role,
                model_override: profile.model_override,
                allow_desktop_control: profile.allow_desktop_control,
                memory_count: profile.memories.len(),
                message_count: profile.messages.len(),
            });
        }
        if out.len() >= MAX_SUBAGENTS {
            break;
        }
    }
    out.sort_by_key(|a| a.name.to_ascii_lowercase());
    out
}

fn read_profile_path(path: &Path) -> Result<SubAgentProfile, String> {
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    if raw.len() > MAX_SUBAGENT_FILE_BYTES {
        return Err("Sub-agent profile exceeds the 64 KB storage cap".to_string());
    }
    let mut profile: SubAgentProfile = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    enforce_caps(&mut profile);
    Ok(profile)
}

pub fn get_subagent(data_dir: &Path, id: &str) -> Result<SubAgentProfile, String> {
    read_profile_path(&profile_path(data_dir, id))
}

pub fn find_subagent_by_name(data_dir: &Path, name: &str) -> Result<SubAgentProfile, String> {
    let needle = name.trim().to_ascii_lowercase();
    list_subagents(data_dir)
        .into_iter()
        .find(|s| s.name.to_ascii_lowercase() == needle || s.id == name.trim())
        .ok_or_else(|| format!("No sub-agent named '{}'", name.trim()))
        .and_then(|s| get_subagent(data_dir, &s.id))
}

pub fn save_subagent(data_dir: &Path, mut profile: SubAgentProfile) -> Result<SubAgentProfile, String> {
    if profile.id.trim().is_empty() {
        if list_subagents(data_dir).len() >= MAX_SUBAGENTS {
            return Err("Sub-agent limit reached (20)".to_string());
        }
        profile.id = Uuid::new_v4().to_string();
    } else if !profile_path(data_dir, &profile.id).exists() && list_subagents(data_dir).len() >= MAX_SUBAGENTS {
        return Err("Sub-agent limit reached (20)".to_string());
    }
    profile.id = sanitize_id(&profile.id);
    if let Ok(existing) = get_subagent(data_dir, &profile.id) {
        if profile.messages.is_empty() {
            profile.messages = existing.messages;
        }
        if profile.memories.is_empty() {
            profile.memories = existing.memories;
        }
    }
    enforce_caps(&mut profile);
    write_profile(data_dir, &profile)?;
    Ok(profile)
}

pub fn delete_subagent(data_dir: &Path, id: &str) -> Result<(), String> {
    let path = profile_path(data_dir, id);
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn append_subagent_message(data_dir: &Path, id: &str, role: &str, content: &str) -> Result<SubAgentProfile, String> {
    let mut profile = get_subagent(data_dir, id)?;
    profile.messages.push(ChatMessage {
        id: None,
        role: role.to_string(),
        content: truncate_chars(content, 4000),
        timestamp: chrono::Local::now().format("%H:%M").to_string(),
        attachments: Vec::new(),
    });
    enforce_caps(&mut profile);
    write_profile(data_dir, &profile)?;
    Ok(profile)
}

pub fn remember_subagent(data_dir: &Path, id: &str, content: &str) -> Result<MemoryEntry, String> {
    let mut profile = get_subagent(data_dir, id)?;
    let now = chrono::Utc::now().to_rfc3339();
    let entry = MemoryEntry {
        id: Uuid::new_v4().to_string(),
        category: "fact".to_string(),
        content: truncate_chars(content, MAX_SUBAGENT_MEMORY_CHARS),
        created_at: now.clone(),
        updated_at: now,
    };
    profile.memories.push(entry.clone());
    enforce_caps(&mut profile);
    write_profile(data_dir, &profile)?;
    Ok(entry)
}

pub fn subagent_system_prompt(profile: &SubAgentProfile, coordinator_name: &str) -> String {
    let mut prompt = format!(
        "You are {}, a specialist sub-agent coordinated by {}. Role: {}. {}\nYou do not own the floating desktop pet, Hands-Free voice, or OS desktop control unless desktop control was explicitly enabled for you. Keep answers concise.",
        profile.name,
        coordinator_name,
        if profile.role.is_empty() { "specialist" } else { &profile.role },
        profile.instructions
    );
    if !profile.memories.is_empty() {
        prompt.push_str("\nDurable memories:\n");
        for mem in profile.memories.iter().rev().take(8) {
            prompt.push_str("- ");
            prompt.push_str(&mem.content);
            prompt.push('\n');
        }
    }
    prompt
}

pub fn subagent_tool_allowed(name: &str, allow_desktop_control: bool) -> bool {
    match name {
        "web_search" | "memory_recall" | "memory_remember" | "load_skill" | "read_file" | "list_dir"
        | "search_files" | "ha_status" | "ha_list_entities" | "fleet_status" => true,
        "list_installed_apps" | "list_windows" | "launch_app" | "open_uri" | "focus_window" => {
            allow_desktop_control
        }
        "delegate_to_subagent" | "run_shell" | "write_file" | "ha_call_service" | "memory_forget" => false,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_subagent_count_memories_and_blocks_coordinator_tools() {
        let dir = std::env::temp_dir().join(format!("barycenter_subagents_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..MAX_SUBAGENTS {
            save_subagent(
                &dir,
                SubAgentProfile {
                    id: String::new(),
                    name: format!("Agent {}", i),
                    role: "Research".into(),
                    instructions: "Find facts.".into(),
                    model_override: String::new(),
                    allow_desktop_control: false,
                    messages: Vec::new(),
                    memories: Vec::new(),
                },
            )
            .unwrap();
        }
        assert_eq!(list_subagents(&dir).len(), MAX_SUBAGENTS);
        let overflow = save_subagent(
            &dir,
            SubAgentProfile {
                id: String::new(),
                name: "Overflow".into(),
                role: "Nope".into(),
                instructions: String::new(),
                model_override: String::new(),
                allow_desktop_control: false,
                messages: Vec::new(),
                memories: Vec::new(),
            },
        );
        assert!(overflow.is_err());

        let first = list_subagents(&dir)[0].id.clone();
        for i in 0..210 {
            remember_subagent(&dir, &first, &format!("memory {}", i)).unwrap();
        }
        let profile = get_subagent(&dir, &first).unwrap();
        assert!(profile.memories.len() <= MAX_SUBAGENT_MEMORIES);
        assert!(!subagent_tool_allowed("launch_app", false));
        assert!(subagent_tool_allowed("launch_app", true));
        assert!(!subagent_tool_allowed("delegate_to_subagent", true));
        let _ = std::fs::remove_dir_all(dir);
    }
}
