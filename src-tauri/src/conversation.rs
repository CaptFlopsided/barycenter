use serde::{Deserialize, Serialize};

pub const MAX_HISTORY_MESSAGES: usize = 120;
pub const MAX_SESSION_SUMMARY_CHARS: usize = 3_600;
pub const DEFAULT_HISTORY_TOKEN_BUDGET: u64 = 32_768;
pub const MIN_HISTORY_TOKEN_BUDGET: u64 = 4_096;
pub const MAX_HISTORY_TOKEN_BUDGET: u64 = 65_536;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::attachments::AttachmentRef>,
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
    pub session_summary: Option<String>,
}

pub fn truncate_summary_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

pub fn estimate_message_tokens(content: &str) -> u64 {
    (content.chars().count() as u64).div_ceil(4) + 8
}

pub fn history_token_budget(context_window: Option<u64>) -> u64 {
    let Some(ctx) = context_window.filter(|c| *c > 0) else {
        return DEFAULT_HISTORY_TOKEN_BUDGET;
    };
    let half = ctx / 2;
    if ctx < MIN_HISTORY_TOKEN_BUDGET * 2 {
        half.max(256)
    } else {
        half.clamp(MIN_HISTORY_TOKEN_BUDGET, MAX_HISTORY_TOKEN_BUDGET)
    }
}

fn looks_like_plan_or_milestone(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("step 1")
        || lower.contains("here's the plan")
        || lower.contains("progress report")
        || lower.contains("what was completed")
        || (lower.contains("1.") && lower.contains("2.") && text.len() > 200)
        || (lower.contains("handoff") && text.len() > 150)
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Build a bounded rolling summary (<= MAX_SESSION_SUMMARY_CHARS) that preserves the
/// session's opening goal/handoff, any multi-step plan or progress milestones, and
/// concise digests of earlier dropped turns.
pub fn summarize_dropped_turns(
    existing_summary: Option<&str>,
    dropped: &[(String, String)],
) -> String {
    if dropped.is_empty() {
        return existing_summary
            .map(|s| truncate_summary_chars(s.trim(), MAX_SESSION_SUMMARY_CHARS))
            .unwrap_or_default();
    }

    let mut sections: Vec<String> = Vec::new();
    let mut existing_has_goal = false;

    if let Some(prev) = existing_summary.map(str::trim).filter(|s| !s.is_empty()) {
        existing_has_goal = prev.contains("Opening goal/context:");
        sections.push(truncate_summary_chars(prev, 1_500));
    }

    if !existing_has_goal {
        if let Some((_, first_user)) = dropped
            .iter()
            .find(|(role, content)| role == "user" && content.trim().chars().count() >= 20)
        {
            sections.push(format!(
                "Opening goal/context: {}",
                truncate_summary_chars(&collapse_ws(first_user), 600)
            ));
        }
    }

    let mut plan_highlights: Vec<String> = Vec::new();
    for (role, content) in dropped {
        if (role == "user" || role == "assistant") && looks_like_plan_or_milestone(content) {
            let tag = if role == "user" { "Alex" } else { "Barycenter" };
            plan_highlights.push(format!(
                "- [{}] {}",
                tag,
                truncate_summary_chars(&collapse_ws(content), 700)
            ));
        }
    }
    if !plan_highlights.is_empty() {
        // Keep the first (usually the full plan/handoff) and the latest (usually the latest progress report)
        let mut picked = Vec::new();
        picked.push(plan_highlights[0].clone());
        if plan_highlights.len() > 1 {
            picked.push(plan_highlights[plan_highlights.len() - 1].clone());
        }
        sections.push(format!(
            "Plan & key milestones:
{}",
            picked.join("
")
        ));
    }

    let mut digest_lines: Vec<String> = Vec::new();
    for (role, content) in dropped.iter().rev().take(12).rev() {
        let tag = match role.as_str() {
            "user" => "Alex",
            "assistant" => "Barycenter",
            _ => "Note",
        };
        let snippet = truncate_summary_chars(&collapse_ws(content), 160);
        if !snippet.is_empty() {
            digest_lines.push(format!("- {}: {}", tag, snippet));
        }
    }
    if !digest_lines.is_empty() {
        sections.push(format!(
            "Earlier turns ({} compacted):
{}",
            dropped.len(),
            digest_lines.join("
")
        ));
    }

    truncate_summary_chars(&sections.join("

"), MAX_SESSION_SUMMARY_CHARS)
}

impl ConversationStore {
    pub fn push(&mut self, role: &str, content: String) {
        self.push_with_id(role, content, None);
    }

    pub fn push_with_meta(
        &mut self,
        id: Option<String>,
        role: &str,
        content: String,
        _kind: Option<String>,
    ) {
        self.push_with_id(role, content, id);
    }

    pub fn push_with_id(&mut self, role: &str, content: String, id: Option<String>) {
        self.push_with_attachments(id, role, content, Vec::new());
    }

    pub fn push_with_attachments(
        &mut self,
        id: Option<String>,
        role: &str,
        content: String,
        attachments: Vec<crate::attachments::AttachmentRef>,
    ) {
        let ts = chrono::Local::now().format("%H:%M").to_string();
        self.messages.push(ChatMessage {
            id,
            role: role.to_string(),
            content,
            timestamp: ts,
            attachments,
        });
        if self.messages.len() > MAX_HISTORY_MESSAGES {
            let drain_count = self.messages.len() - MAX_HISTORY_MESSAGES;
            let drained: Vec<(String, String)> = self
                .messages
                .drain(0..drain_count)
                .map(|m| {
                    let mut c = m.content;
                    if !m.attachments.is_empty() {
                        let note = crate::attachments::compact_attachment_note(&m.attachments);
                        if !note.is_empty() {
                            if !c.is_empty() { c.push(' '); }
                            c.push_str(&note);
                        }
                    }
                    (m.role, c)
                })
                .collect();
            let updated = summarize_dropped_turns(self.session_summary.as_deref(), &drained);
            if !updated.trim().is_empty() {
                self.session_summary = Some(updated);
            }
        }
    }

    pub fn sync_from_session_entries(&mut self, entries: &[crate::sessions::SessionEntry]) {
        self.messages.clear();
        self.session_summary = None;

        let mut compacted_seed: Option<String> = None;
        let mut non_compaction: Vec<&crate::sessions::SessionEntry> = Vec::with_capacity(entries.len());
        for e in entries {
            if e.kind == crate::sessions::EntryKind::Compaction {
                compacted_seed = Some(match compacted_seed {
                    Some(prev) => truncate_summary_chars(
                        &format!("{}\n\n{}", prev.trim(), e.content.trim()),
                        MAX_SESSION_SUMMARY_CHARS,
                    ),
                    None => truncate_summary_chars(e.content.trim(), MAX_SESSION_SUMMARY_CHARS),
                });
            } else {
                non_compaction.push(e);
            }
        }

        let start = non_compaction.len().saturating_sub(MAX_HISTORY_MESSAGES);
        if start > 0 {
            let dropped: Vec<(String, String)> = non_compaction[..start]
                .iter()
                .map(|e| (e.role.clone(), e.content.clone()))
                .collect();
            let summary = summarize_dropped_turns(compacted_seed.as_deref(), &dropped);
            if !summary.trim().is_empty() {
                self.session_summary = Some(summary);
            }
        } else {
            self.session_summary = compacted_seed;
        }

        for e in &non_compaction[start..] {
            self.messages.push(ChatMessage {
                id: Some(e.id.clone()),
                role: e.role.clone(),
                content: e.content.clone(),
                timestamp: e.timestamp.clone(),
                attachments: e.attachments.clone(),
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

    #[cfg(test)]
    pub fn clear(&mut self) {
        self.messages.clear();
        self.session_summary = None;
    }

    pub fn system_prompt_for_mode(&self, voice_mode: bool) -> String {
        let name = crate::identity::current_assistant_name();
        let mut prompt = format!(
            "You are {}, a local, private desktop assistant and the coordinator of any specialist sub-agents. Personality settings: Humor {}%, Honesty {}%, Discretion {}%.              Be warm, sharp, concise, and natural in conversation.              Handle casual check-ins ('hey', 'how are you', 'what's up') naturally with varied,              friendly responses—never complain about repetition.              Use clean spoken cadence: no stage directions in asterisks, no raw URLs or Sources lists in speech,              and keep answers focused and helpful. Remember recent [Tool result] summaries in the thread for follow-ups.              Use the full conversation history and any Session Context & Active Plan Summary in your context to track the overall project goal, multi-step plan, completed work, and next steps.",
            name, self.settings.humor, self.settings.honesty, self.settings.discretion
        );
        if voice_mode {
            prompt.push_str(
                " Voice conversation mode is active: respond naturally in 1 to 2 short spoken sentences,                  conversational and direct, with no bullet lists, headings, code blocks, or markdown                  unless the user explicitly asks for detail.",
            );
        }
        prompt
    }

    pub fn build_api_messages_with_budget(
        &self,
        voice_mode: bool,
        extra_system_blocks: &[String],
        context_window_tokens: Option<u64>,
    ) -> Vec<serde_json::Value> {
        self.build_api_messages_inner(voice_mode, extra_system_blocks, context_window_tokens, None)
    }

    pub fn build_api_messages_with_attachments(
        &self,
        voice_mode: bool,
        extra_system_blocks: &[String],
        context_window_tokens: Option<u64>,
        data_dir: &std::path::Path,
        session_id: &str,
        privacy: crate::sessions::ChatPrivacy,
    ) -> Vec<serde_json::Value> {
        self.build_api_messages_inner(
            voice_mode,
            extra_system_blocks,
            context_window_tokens,
            Some((data_dir, session_id, privacy)),
        )
    }

    fn build_api_messages_inner(
        &self,
        voice_mode: bool,
        extra_system_blocks: &[String],
        context_window_tokens: Option<u64>,
        attachment_ctx: Option<(&std::path::Path, &str, crate::sessions::ChatPrivacy)>,
    ) -> Vec<serde_json::Value> {
        let budget = history_token_budget(context_window_tokens);
        let turn_att_char_budget = ((budget * 4) / 2)
            .min(crate::attachments::MAX_TURN_INJECT_CHARS as u64)
            .max(2_048) as usize;

        let expanded: Vec<String> = self
            .messages
            .iter()
            .map(|m| {
                if m.attachments.is_empty() {
                    return m.content.clone();
                }
                let block = if let Some((dir, sid, priv_mode)) = attachment_ctx {
                    crate::attachments::build_message_attachment_blocks(
                        dir,
                        sid,
                        priv_mode,
                        &m.attachments,
                        turn_att_char_budget,
                    )
                } else {
                    crate::attachments::compact_attachment_note(&m.attachments)
                };
                if block.is_empty() {
                    m.content.clone()
                } else if m.content.trim().is_empty() {
                    block
                } else {
                    format!("{}\n\n{}", m.content, block)
                }
            })
            .collect();

        let mut keep_start = self.messages.len();
        let mut used_tokens: u64 = 0;
        let min_keep = self.messages.len().min(2);
        for (idx, text) in expanded.iter().enumerate().rev() {
            let cost = estimate_message_tokens(text);
            let kept_so_far = self.messages.len() - keep_start;
            if kept_so_far >= min_keep && used_tokens + cost > budget {
                break;
            }
            used_tokens += cost;
            keep_start = idx;
        }

        let effective_summary = if keep_start > 0 {
            let overflow: Vec<(String, String)> = self.messages[..keep_start]
                .iter()
                .map(|m| {
                    let mut c = m.content.clone();
                    if !m.attachments.is_empty() {
                        let note = crate::attachments::compact_attachment_note(&m.attachments);
                        if !note.is_empty() {
                            if !c.is_empty() { c.push(' '); }
                            c.push_str(&note);
                        }
                    }
                    (m.role.clone(), c)
                })
                .collect();
            let s = summarize_dropped_turns(self.session_summary.as_deref(), &overflow);
            if s.trim().is_empty() {
                None
            } else {
                Some(s)
            }
        } else {
            self.session_summary.clone()
        };

        let mut sys = self.system_prompt_for_mode(voice_mode);
        for block in extra_system_blocks {
            if !block.trim().is_empty() {
                sys.push_str("\n\n");
                sys.push_str(block.trim());
            }
        }
        if let Some(summary) = effective_summary {
            sys.push_str(
                "\n\nSession Context & Active Plan Summary (earlier turns in this session):\n",
            );
            sys.push_str(&summary);
        }

        let mut out = Vec::with_capacity(self.messages.len() - keep_start + 1);
        out.push(serde_json::json!({
            "role": "system",
            "content": sys
        }));
        for (m, text) in self.messages[keep_start..].iter().zip(&expanded[keep_start..]) {
            out.push(serde_json::json!({
                "role": m.role,
                "content": text
            }));
        }
        out
    }
}

pub fn personality_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("personality.json")
}

pub fn load_personality(data_dir: &std::path::Path) -> PersonalitySettings {
    let mut s = std::fs::read_to_string(personality_path(data_dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<PersonalitySettings>(&raw).ok())
        .unwrap_or_default();
    s.humor = s.humor.min(100);
    s.honesty = s.honesty.min(100);
    s.discretion = s.discretion.min(100);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_recent_messages_and_compacts_overflow_into_summary() {
        let mut store = ConversationStore::default();
        store.push(
            "user",
            "Overall project goal: build the Example LLC dry-run filing pipeline on Services VM.".to_string(),
        );
        store.push(
            "assistant",
            "Here's the plan. Step 1: build input pipeline. Step 2: wire Firefox login.".to_string(),
        );
        for i in 0..(MAX_HISTORY_MESSAGES + 8) {
            store.push("user", format!("follow-up turn {}", i));
        }
        assert_eq!(store.messages.len(), MAX_HISTORY_MESSAGES);
        let summary = store.session_summary.as_deref().unwrap_or("");
        assert!(summary.contains("Example LLC dry-run filing pipeline"));
        assert!(summary.contains("Step 1: build input pipeline"));
        assert!(summary.chars().count() <= MAX_SESSION_SUMMARY_CHARS);

        store.push_tool_summary("web_search", "Sunny 74F in Florida");
        assert!(store.messages.last().unwrap().content.starts_with("[Tool result: web_search]"));
        let api_msgs = store.build_api_messages_with_budget(false, &[], None);
        assert_eq!(api_msgs[0]["role"], "system");
        assert!(api_msgs[0]["content"]
            .as_str()
            .unwrap()
            .contains("Example LLC dry-run filing pipeline"));
        assert_eq!(api_msgs.len(), MAX_HISTORY_MESSAGES + 1);
    }

    #[test]
    fn token_budget_scales_with_context_window_and_preserves_opening_plan() {
        let mut store = ConversationStore::default();
        store.push(
            "user",
            "Project goal: automate Acme filing dry-run on VM 100 Services.".to_string(),
        );
        store.push(
            "assistant",
            "Here's the plan. Step 1: validate packet. Step 2: map portal fields.".to_string(),
        );
        for i in 0..20 {
            store.push("user", format!("turn {} {}", i, "x".repeat(400)));
        }
        // Small context window forces dynamic compaction of overflow turns into system prompt
        let small = store.build_api_messages_with_budget(false, &[], Some(2048));
        assert!(small.len() < store.messages.len() + 1);
        let sys = small[0]["content"].as_str().unwrap();
        assert!(sys.contains("Session Context & Active Plan Summary"));
        assert!(sys.contains("Acme filing dry-run"));
        assert!(sys.contains("Step 1: validate packet"));

        // 131K context window keeps all 22 messages directly without dropping any
        let large = store.build_api_messages_with_budget(false, &[], Some(131_072));
        assert_eq!(large.len(), store.messages.len() + 1);
        assert_eq!(history_token_budget(Some(131_072)), MAX_HISTORY_TOKEN_BUDGET);
    }

    #[test]
    fn sync_from_session_entries_restores_compaction_and_recent_turns_after_restart() {
        let dir = std::env::temp_dir().join(format!("bary-conv-sync-{}", uuid::Uuid::new_v4()));
        let mut sess = crate::sessions::SessionStore::load_or_init(dir.clone());
        sess.append_message(
            "user",
            "Worker handoff: Example VM 100 Services, build Example LLC filing pipeline.",
        )
        .unwrap();
        sess.append_message(
            "assistant",
            "Here's the plan. Step 1: input pipeline. Step 2: browser login. Step 3: form fill.",
        )
        .unwrap();
        for i in 0..8 {
            sess.append_message("user", &format!("Progress check {}", i)).unwrap();
        }
        sess.compact_active_branch(4).unwrap();

        // Simulate app restart by reloading SessionStore from disk
        let reloaded = crate::sessions::SessionStore::load_or_init(dir.clone());
        let mut conv = ConversationStore::default();
        conv.sync_from_session_entries(&reloaded.active_messages());

        assert_eq!(conv.messages.len(), 4);
        assert!(conv
            .session_summary
            .as_deref()
            .unwrap_or("")
            .contains("Example LLC filing pipeline"));
        let api_msgs = conv.build_api_messages_with_budget(false, &[], Some(131_072));
        let sys = api_msgs[0]["content"].as_str().unwrap();
        assert!(sys.contains("Example LLC filing pipeline"));
        assert!(sys.contains("Step 1: input pipeline"));
        assert_eq!(api_msgs.len(), 5); // 1 system + 4 recent messages

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_injection_includes_saved_project_facts_within_bounded_size() {
        let dir = std::env::temp_dir().join(format!("bary-mem-inj-{}", uuid::Uuid::new_v4()));
        let mem = crate::memory::MemoryStore::new(dir.clone());
        mem.remember(
            "project",
            "Acme filing dry-run runs on Example VM 100 Services; 8-step plan stopping before final submit.",
        )
        .unwrap();
        let block = mem
            .prompt_block("Whats next on the Acme filing worker?", 8)
            .expect("memory prompt block should be present");
        assert!(block.contains("Acme filing dry-run"));
        assert!(block.len() <= 1_500);

        let mut conv = ConversationStore::default();
        conv.push("user", "Whats next?".to_string());
        let api_msgs = conv.build_api_messages_with_budget(false, &[block], Some(131_072));
        let sys = api_msgs[0]["content"].as_str().unwrap();
        assert!(sys.contains("Acme filing dry-run"));
        assert!(std::fs::metadata(dir.join("memory.json")).unwrap().len() < 4_096);

        let _ = std::fs::remove_dir_all(&dir);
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
