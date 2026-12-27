use serde::{Deserialize, Serialize};

pub const MAX_HISTORY_MESSAGES: usize = 24;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalitySettings {
    pub humor: u8,
    pub honesty: u8,
    pub discretion: u8,
}

impl Default for PersonalitySettings {
    fn default() -> Self {
        Self {
            humor: 75,
            honesty: 90,
            discretion: 65,
        }
    }
}

#[derive(Debug, Default)]
pub struct ConversationStore {
    pub messages: Vec<ChatMessage>,
    pub settings: PersonalitySettings,
}

impl ConversationStore {
    pub fn push(&mut self, role: &str, content: String) {
        self.push_with_id(role, content, None);
    }

    pub fn push_with_id(&mut self, role: &str, content: String, id: Option<String>) {
        let ts = chrono::Local::now().format("%H:%M").to_string();
        self.messages.push(ChatMessage {
            id,
            role: role.to_string(),
            content,
            timestamp: ts,
        });
        if self.messages.len() > MAX_HISTORY_MESSAGES {
            let drain_count = self.messages.len() - MAX_HISTORY_MESSAGES;
            self.messages.drain(0..drain_count);
        }
    }

    pub fn sync_from_session_entries(&mut self, entries: &[crate::sessions::SessionEntry]) {
        self.messages.clear();
        for e in entries {
            let role = match e.role.as_str() {
                "user" | "assistant" | "system" => e.role.as_str(),
                "checkpoint" => "system",
                _ => continue,
            };
            self.messages.push(ChatMessage {
                id: Some(e.id.clone()),
                role: role.to_string(),
                content: e.content.clone(),
                timestamp: e.timestamp.clone(),
            });
        }
        if self.messages.len() > MAX_HISTORY_MESSAGES {
            let drain_count = self.messages.len() - MAX_HISTORY_MESSAGES;
            self.messages.drain(0..drain_count);
        }
    }

    pub fn push_tool_summary(&mut self, tool_name: &str, summary: &str) {
        let compact: String = summary.chars().take(280).collect();
        self.push("system", format!("[Tool result: {}] {}", tool_name, compact));
    }

    pub fn clear(&mut self) {
        self.messages.clear();
    }

    pub fn system_prompt_for_mode(&self, voice_mode: bool) -> String {
        let name = crate::identity::current_assistant_name();
        let mut prompt = format!(
            "You are {}, a local, private desktop assistant and the coordinator of any specialist sub-agents. Personality settings: Humor {}%, Honesty {}%, Discretion {}%.              Be warm, sharp, concise, and natural in conversation.              Handle casual check-ins ('hey', 'how are you', 'what's up') naturally with varied,              friendly responses—never complain about repetition.              Use clean spoken cadence: no stage directions in asterisks, no raw URLs or Sources lists in speech,              and keep answers focused and helpful. Remember recent [Tool result] summaries in the thread for follow-ups.",
            name, self.settings.humor, self.settings.honesty, self.settings.discretion
        );
        if voice_mode {
            prompt.push_str(
                " Voice conversation mode is active: respond naturally in 1 to 2 short spoken sentences,                  conversational and direct, with no bullet lists, headings, code blocks, or markdown                  unless the user explicitly asks for detail.",
            );
        }
        prompt
    }

    pub fn build_api_messages(&self) -> Vec<serde_json::Value> {
        self.build_api_messages_for_mode(false)
    }

    pub fn build_api_messages_for_mode(&self, voice_mode: bool) -> Vec<serde_json::Value> {
        self.build_api_messages_with_context(voice_mode, &[])
    }

    pub fn build_api_messages_with_context(
        &self,
        voice_mode: bool,
        extra_system_blocks: &[String],
    ) -> Vec<serde_json::Value> {
        let mut sys = self.system_prompt_for_mode(voice_mode);
        for block in extra_system_blocks {
            if !block.trim().is_empty() {
                sys.push_str("\n\n");
                sys.push_str(block.trim());
            }
        }
        let mut out = Vec::with_capacity(self.messages.len() + 1);
        out.push(serde_json::json!({
            "role": "system",
            "content": sys
        }));
        for m in &self.messages {
            out.push(serde_json::json!({
                "role": m.role,
                "content": m.content
            }));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_last_24_messages_and_tool_summaries() {
        let mut store = ConversationStore::default();
        for i in 0..30 {
            store.push("user", format!("msg {}", i));
        }
        assert_eq!(store.messages.len(), MAX_HISTORY_MESSAGES);
        assert_eq!(store.messages[0].content, "msg 6");
        store.push_tool_summary("web_search", "Sunny 74F in Florida");
        assert!(store.messages.last().unwrap().content.starts_with("[Tool result: web_search]"));
        let api_msgs = store.build_api_messages();
        assert_eq!(api_msgs[0]["role"], "system");
        assert_eq!(api_msgs.len(), MAX_HISTORY_MESSAGES + 1);
    }

    #[test]
    fn voice_mode_appends_concise_spoken_instruction() {
        let store = ConversationStore::default();
        let text_prompt = store.system_prompt_for_mode(false);
        let voice_prompt = store.system_prompt_for_mode(true);
        assert!(!text_prompt.contains("Voice conversation mode is active"));
        assert!(voice_prompt.contains("Voice conversation mode is active"));
        assert!(text_prompt.contains("You are Barycenter"));
    }
}
