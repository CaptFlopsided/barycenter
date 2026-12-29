use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Hard storage caps so session trees stay tiny and bounded on disk.
pub const MAX_SESSIONS: usize = 24;
pub const MAX_ENTRIES_PER_SESSION: usize = 300;
pub const MAX_ENTRY_CONTENT_CHARS: usize = 8_000;
pub const MAX_SESSION_FILE_BYTES: usize = 256 * 1024;
pub const DEFAULT_KEEP_RECENT: usize = 24;
pub const MAX_COMPACTION_SUMMARY_CHARS: usize = 3_600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    #[default]
    Message,
    Compaction,
    BranchLabel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionEntry {
    pub id: String,
    pub parent_id: Option<String>,
    pub role: String,
    pub content: String,
    pub timestamp: String,
    #[serde(default)]
    pub kind: EntryKind,
    #[serde(default = "default_branch_name")]
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_progress: Option<crate::agent_progress::SavedProgress>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::attachments::AttachmentRef>,
}

fn default_branch_name() -> String {
    "main".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    pub active_branch: String,
    pub active_leaf_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub entry_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionIndex {
    pub active_session_id: String,
    pub sessions: Vec<SessionMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchInfo {
    pub name: String,
    pub leaf_id: Option<String>,
    pub message_count: usize,
    pub updated_at: String,
    pub preview: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStateView {
    pub session_id: String,
    pub title: String,
    pub active_branch: String,
    pub active_leaf_id: Option<String>,
    pub branches: Vec<BranchInfo>,
    pub entries: Vec<SessionEntry>,
    pub sessions: Vec<SessionMeta>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatPrivacy {
    Normal,
    Hidden,
    OffRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryBranch {
    pub name: String,
    pub label: String,
    pub message_count: usize,
    pub started_at: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryConversation {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub message_count: usize,
    pub is_active: bool,
    pub hidden: bool,
    pub active_branch: String,
    pub branches: Vec<HistoryBranch>,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryView {
    pub conversations: Vec<HistoryConversation>,
    pub hidden: Vec<HistoryConversation>,
    pub privacy: String,
    pub active_id: String,
    pub active_branch: String,
    pub pin_set: bool,
    pub hidden_unlocked: bool,
}

pub struct SessionStore {
    data_dir: PathBuf,
    index: SessionIndex,
    entries: Vec<SessionEntry>,
    privacy: ChatPrivacy,
    /// Metadata for hidden chats; only populated while the Hidden section is unlocked.
    hidden_sessions: Vec<SessionMeta>,
    hidden_active_id: String,
    offrecord_meta: Option<SessionMeta>,
    /// Normal conversation to return to when leaving a hidden or off-the-record chat.
    return_session_id: Option<String>,
}

fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

fn short_id(prefix: &str) -> String {
    let raw = Uuid::new_v4().simple().to_string();
    format!("{}_{}", prefix, &raw[..10])
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub fn sanitize_id(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    if cleaned.is_empty() {
        short_id("s")
    } else {
        cleaned
    }
}

pub fn sanitize_branch_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch == ' ') && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "branch".to_string()
    } else {
        trimmed.chars().take(32).collect()
    }
}

fn sessions_dir(data_dir: &Path) -> PathBuf {
    let dir = data_dir.join("sessions");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn index_path(data_dir: &Path) -> PathBuf {
    sessions_dir(data_dir).join("index.json")
}

fn session_jsonl_path(data_dir: &Path, session_id: &str) -> PathBuf {
    sessions_dir(data_dir).join(format!("{}.jsonl", sanitize_id(session_id)))
}

fn read_jsonl(path: &Path) -> Vec<SessionEntry> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<SessionEntry>(l).ok())
        .map(|mut e| {
            if e.role == "assistant" && e.content.contains(crate::agent_progress::PROGRESS_MARKER) {
                let (clean, saved) = crate::agent_progress::migrate_legacy_reply(&e.content);
                if e.saved_progress.is_none() {
                    e.saved_progress = saved;
                }
                e.content = clean;
            }
            e
        })
        .collect()
}

fn entries_to_jsonl(entries: &[SessionEntry]) -> Result<String, String> {
    let mut buf = String::new();
    for e in entries {
        let line = serde_json::to_string(e).map_err(|err| err.to_string())?;
        buf.push_str(&line);
        buf.push('\n');
    }
    Ok(buf)
}

fn parse_jsonl(raw: &str) -> Vec<SessionEntry> {
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<SessionEntry>(l).ok())
        .collect()
}

fn write_jsonl(path: &Path, entries: &[SessionEntry]) -> Result<(), String> {
    let mut buf = String::new();
    for e in entries {
        let line = serde_json::to_string(e).map_err(|err| err.to_string())?;
        buf.push_str(&line);
        buf.push('\n');
    }
    std::fs::write(path, buf).map_err(|err| err.to_string())
}

impl SessionStore {
    pub fn load_or_init(data_dir: PathBuf) -> Self {
        let _ = sessions_dir(&data_dir);
        let idx_path = index_path(&data_dir);
        let loaded_index = std::fs::read_to_string(&idx_path)
            .ok()
            .and_then(|s| serde_json::from_str::<SessionIndex>(&s).ok())
            .filter(|idx| !idx.sessions.is_empty());

        let store = if let Some(idx) = loaded_index {
            let active_id = if idx.sessions.iter().any(|s| s.id == idx.active_session_id) {
                idx.active_session_id.clone()
            } else {
                idx.sessions[0].id.clone()
            };
            let entries = read_jsonl(&session_jsonl_path(&data_dir, &active_id));
            let mut idx = idx;
            idx.active_session_id = active_id;
            Self {
                data_dir,
                index: idx,
                entries,
                privacy: ChatPrivacy::Normal,
                hidden_sessions: Vec::new(),
                hidden_active_id: String::new(),
                offrecord_meta: None,
                return_session_id: None,
            }
        } else {
            let id = short_id("sess");
            let now = now_iso();
            let meta = SessionMeta {
                id: id.clone(),
                title: "Main Session".to_string(),
                active_branch: "main".to_string(),
                active_leaf_id: None,
                created_at: now.clone(),
                updated_at: now,
                entry_count: 0,
            };
            Self {
                data_dir,
                index: SessionIndex {
                    active_session_id: id,
                    sessions: vec![meta],
                },
                entries: Vec::new(),
                privacy: ChatPrivacy::Normal,
                hidden_sessions: Vec::new(),
                hidden_active_id: String::new(),
                offrecord_meta: None,
                return_session_id: None,
            }
        };
        let mut store = store;
        store.repair_active_leaf();
        let _ = store.save_index();
        store
    }

    fn active_meta(&self) -> &SessionMeta {
        match self.privacy {
            ChatPrivacy::Hidden => {
                if let Some(m) = self.hidden_sessions.iter().find(|s| s.id == self.hidden_active_id) {
                    return m;
                }
            }
            ChatPrivacy::OffRecord => {
                if let Some(m) = self.offrecord_meta.as_ref() {
                    return m;
                }
            }
            ChatPrivacy::Normal => {}
        }
        self.index
            .sessions
            .iter()
            .find(|s| s.id == self.index.active_session_id)
            .unwrap_or(&self.index.sessions[0])
    }

    fn active_meta_mut(&mut self) -> &mut SessionMeta {
        match self.privacy {
            ChatPrivacy::Hidden => {
                let id = self.hidden_active_id.clone();
                if let Some(pos) = self.hidden_sessions.iter().position(|s| s.id == id) {
                    return &mut self.hidden_sessions[pos];
                }
            }
            ChatPrivacy::OffRecord => {
                if let Some(m) = self.offrecord_meta.as_mut() {
                    return m;
                }
            }
            ChatPrivacy::Normal => {}
        }
        let id = self.index.active_session_id.clone();
        if let Some(pos) = self.index.sessions.iter().position(|s| s.id == id) {
            &mut self.index.sessions[pos]
        } else {
            &mut self.index.sessions[0]
        }
    }

    fn save_index(&self) -> Result<(), String> {
        match self.privacy {
            ChatPrivacy::OffRecord => return Ok(()),
            ChatPrivacy::Hidden => return self.save_hidden_index(),
            ChatPrivacy::Normal => {}
        }
        let json = serde_json::to_string_pretty(&self.index).map_err(|e| e.to_string())?;
        std::fs::write(index_path(&self.data_dir), json).map_err(|e| e.to_string())
    }

    fn persist_active(&mut self) -> Result<(), String> {
        self.enforce_session_bounds();
        if self.privacy == ChatPrivacy::OffRecord {
            let count = self.entries.len();
            let now = now_iso();
            let meta = self.active_meta_mut();
            meta.entry_count = count;
            meta.updated_at = now;
            return Ok(());
        }
        if self.privacy == ChatPrivacy::Hidden {
            let active_id = self.hidden_active_id.clone();
            let raw = entries_to_jsonl(&self.entries)?;
            crate::privacy::write_encrypted(
                &crate::privacy::hidden_session_path(&self.data_dir, &active_id),
                raw.as_bytes(),
            )?;
            let count = self.entries.len();
            let now = now_iso();
            {
                let meta = self.active_meta_mut();
                meta.entry_count = count;
                meta.updated_at = now;
            }
            return self.save_hidden_index();
        }
        let active_id = self.index.active_session_id.clone();
        let path = session_jsonl_path(&self.data_dir, &active_id);
        write_jsonl(&path, &self.entries)?;
        let count = self.entries.len();
        let now = now_iso();
        {
            let meta = self.active_meta_mut();
            meta.entry_count = count;
            meta.updated_at = now;
        }
        self.prune_old_sessions();
        self.save_index()
    }

    fn prune_old_sessions(&mut self) {
        if self.privacy != ChatPrivacy::Normal {
            return;
        }
        if self.index.sessions.len() <= MAX_SESSIONS {
            return;
        }
        let active_id = self.index.active_session_id.clone();
        let mut removable: Vec<(String, String)> = self
            .index
            .sessions
            .iter()
            .filter(|s| s.id != active_id)
            .map(|s| (s.id.clone(), s.updated_at.clone()))
            .collect();
        removable.sort_by(|a, b| a.1.cmp(&b.1));
        let excess = self.index.sessions.len().saturating_sub(MAX_SESSIONS);
        let to_drop: HashSet<String> = removable
            .into_iter()
            .take(excess)
            .map(|(id, _)| id)
            .collect();
        for id in &to_drop {
            let _ = std::fs::remove_file(session_jsonl_path(&self.data_dir, id));
        }
        self.index.sessions.retain(|s| !to_drop.contains(&s.id));
    }

    fn estimate_jsonl_bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|e| serde_json::to_string(e).map(|s| s.len() + 1).unwrap_or(0))
            .sum()
    }

    fn enforce_session_bounds(&mut self) {
        for e in &mut self.entries {
            if e.content.chars().count() > MAX_ENTRY_CONTENT_CHARS {
                e.content = truncate_chars(&e.content, MAX_ENTRY_CONTENT_CHARS);
            }
        }
        // Keep active path protected while trimming oldest non-active entries first, then oldest entries overall.
        while self.entries.len() > MAX_ENTRIES_PER_SESSION
            || self.estimate_jsonl_bytes() > MAX_SESSION_FILE_BYTES
        {
            if self.entries.len() <= 2 {
                break;
            }
            let active_ids: HashSet<String> = self
                .active_path_all()
                .into_iter()
                .map(|e| e.id)
                .collect();
            let drop_idx = self
                .entries
                .iter()
                .position(|e| !active_ids.contains(&e.id))
                .unwrap_or(0);
            let removed = self.entries.remove(drop_idx);
            // Re-root any direct children of the dropped node so tree remains valid.
            for e in &mut self.entries {
                if e.parent_id.as_deref() == Some(removed.id.as_str()) {
                    e.parent_id = None;
                }
            }
        }
        // Ensure active_leaf_id still exists, preferring the active branch.
        self.repair_active_leaf();
    }

    pub fn append_message(&mut self, role: &str, content: &str) -> Result<SessionEntry, String> {
        self.append_message_full(role, content, None, Vec::new())
    }

    pub fn append_message_with_attachments(
        &mut self,
        role: &str,
        content: &str,
        attachments: Vec<crate::attachments::AttachmentRef>,
    ) -> Result<SessionEntry, String> {
        self.append_message_full(role, content, None, attachments)
    }

    /// Resolve a missing or stale leaf to the newest entry on the active branch.
    fn resolved_active_leaf(&self) -> Option<&SessionEntry> {
        let meta = self.active_meta();
        if let Some(id) = &meta.active_leaf_id {
            if let Some(entry) = self.entries.iter().find(|e| &e.id == id) {
                return Some(entry);
            }
        }
        self.entries
            .iter()
            .rev()
            .find(|e| e.branch == meta.active_branch)
            .or_else(|| self.entries.last())
    }

    fn repair_active_leaf(&mut self) {
        let Some(entry) = self.resolved_active_leaf() else {
            return;
        };
        let id = entry.id.clone();
        let branch = entry.branch.clone();
        let meta = self.active_meta();
        if meta.active_leaf_id.as_deref() == Some(id.as_str()) {
            return;
        }
        let has_branch = self.entries.iter().any(|e| e.branch == meta.active_branch);
        let meta = self.active_meta_mut();
        meta.active_leaf_id = Some(id);
        if !has_branch {
            meta.active_branch = branch;
        }
    }

    pub fn append_message_with_progress(
        &mut self,
        role: &str,
        content: &str,
        saved_progress: Option<crate::agent_progress::SavedProgress>,
    ) -> Result<SessionEntry, String> {
        self.append_message_full(role, content, saved_progress, Vec::new())
    }

    pub fn append_message_full(
        &mut self,
        role: &str,
        content: &str,
        saved_progress: Option<crate::agent_progress::SavedProgress>,
        attachments: Vec<crate::attachments::AttachmentRef>,
    ) -> Result<SessionEntry, String> {
        self.repair_active_leaf();
        let parent_id = self.active_meta().active_leaf_id.clone();
        let branch = self.active_meta().active_branch.clone();
        let entry = SessionEntry {
            id: short_id("n"),
            parent_id,
            role: role.to_string(),
            content: truncate_chars(content, MAX_ENTRY_CONTENT_CHARS),
            timestamp: now_iso(),
            kind: EntryKind::Message,
            branch,
            label: None,
            saved_progress,
            attachments,
        };
        self.entries.push(entry.clone());
        {
            let meta = self.active_meta_mut();
            meta.active_leaf_id = Some(entry.id.clone());
            if meta.title == "Main Session" && role == "user" && !content.trim().is_empty() {
                meta.title = truncate_chars(content.trim(), 42);
            }
        }
        self.persist_active()?;
        Ok(entry)
    }

    /// Walk from active_leaf_id back through parent_id to root (oldest -> newest).
    pub fn active_path_all(&self) -> Vec<SessionEntry> {
        let Some(mut cur_id) = self.resolved_active_leaf().map(|e| e.id.clone()) else {
            return Vec::new();
        };
        let by_id: HashMap<&str, &SessionEntry> = self
            .entries
            .iter()
            .map(|e| (e.id.as_str(), e))
            .collect();
        let mut chain = Vec::new();
        let mut visited = HashSet::new();
        while let Some(entry) = by_id.get(cur_id.as_str()) {
            if !visited.insert(entry.id.clone()) {
                break;
            }
            chain.push((*entry).clone());
            match &entry.parent_id {
                Some(pid) if by_id.contains_key(pid.as_str()) => cur_id = pid.clone(),
                Some(_) => {
                    // Recover earlier retained history if a parent link is broken.
                    let pos = self.entries.iter().position(|e| e.id == entry.id).unwrap_or(0);
                    let earlier = &self.entries[..pos];
                    let previous = earlier
                        .iter()
                        .rev()
                        .find(|e| e.branch == entry.branch && !visited.contains(&e.id))
                        .or_else(|| {
                            earlier
                                .iter()
                                .rev()
                                .find(|e| e.branch == "main" && !visited.contains(&e.id))
                        });
                    match previous {
                        Some(prev) => cur_id = prev.id.clone(),
                        None => break,
                    }
                }
                None => break,
            }
        }
        chain.reverse();
        chain
    }

    /// Active path from the latest Compaction checkpoint (inclusive) onward, omitting BranchLabel markers.
    pub fn active_session_meta(&self) -> (String, String) {
        if self.privacy != ChatPrivacy::Normal {
            let meta = self.active_meta();
            return (meta.id.clone(), meta.title.clone());
        }
        let id = self.index.active_session_id.clone();
        let title = self
            .index
            .sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "New Chat".to_string());
        (id, title)
    }

    pub fn active_messages(&self) -> Vec<SessionEntry> {
        let all = self.active_path_all();
        let start = all
            .iter()
            .rposition(|e| e.kind == EntryKind::Compaction)
            .unwrap_or(0);
        all.into_iter()
            .skip(start)
            .filter(|e| e.kind != EntryKind::BranchLabel)
            .collect()
    }

    pub fn fork_from(
        &mut self,
        entry_id: &str,
        branch_name: Option<&str>,
    ) -> Result<SessionStateView, String> {
        if !self.entries.iter().any(|e| e.id == entry_id) {
            return Err(format!("Message node '{}' not found in active session", entry_id));
        }
        let existing: HashSet<String> = self
            .list_branches()
            .into_iter()
            .map(|b| b.name)
            .collect();
        let base = branch_name
            .map(sanitize_branch_name)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                let mut n = existing.len() + 1;
                loop {
                    let candidate = format!("branch-{}", n);
                    if !existing.contains(&candidate) {
                        return candidate;
                    }
                    n += 1;
                }
            });
        let mut unique = base.clone();
        let mut suffix = 2usize;
        while existing.contains(&unique) {
            unique = format!("{}-{}", base, suffix);
            suffix += 1;
        }
        let marker = SessionEntry {
            id: short_id("b"),
            parent_id: Some(entry_id.to_string()),
            role: "system".to_string(),
            content: format!("Branched to {}", unique),
            timestamp: now_iso(),
            kind: EntryKind::BranchLabel,
            branch: unique.clone(),
            label: Some(unique.clone()),
            saved_progress: None,
            attachments: Vec::new(),
        };
        self.entries.push(marker.clone());
        {
            let meta = self.active_meta_mut();
            meta.active_branch = unique;
            meta.active_leaf_id = Some(marker.id);
        }
        self.persist_active()?;
        Ok(self.state_view())
    }

    pub fn switch_branch(&mut self, branch_name: &str) -> Result<SessionStateView, String> {
        let target = branch_name.trim();
        let leaf = self
            .entries
            .iter()
            .rev()
            .find(|e| e.branch == target)
            .map(|e| e.id.clone());
        if leaf.is_none() && target != "main" {
            return Err(format!("Branch '{}' not found", target));
        }
        {
            let meta = self.active_meta_mut();
            meta.active_branch = target.to_string();
            meta.active_leaf_id = leaf;
        }
        self.save_index()?;
        Ok(self.state_view())
    }

    pub fn rewind_to(&mut self, entry_id: &str) -> Result<SessionStateView, String> {
        let Some(target) = self.entries.iter().find(|e| e.id == entry_id).cloned() else {
            return Err(format!("Node '{}' not found", entry_id));
        };
        {
            let meta = self.active_meta_mut();
            meta.active_branch = target.branch;
            meta.active_leaf_id = Some(target.id);
        }
        self.save_index()?;
        Ok(self.state_view())
    }

    /// Summarize older turns along the active branch into a compact Compaction checkpoint node,
    /// keeping the most recent `keep_recent` messages intact and pruning superseded nodes.
    pub fn compact_active_branch(&mut self, keep_recent: usize) -> Result<SessionStateView, String> {
        let keep = keep_recent.max(2);
        let active_msgs = self.active_messages();
        if active_msgs.len() <= keep {
            return Ok(self.state_view());
        }
        let split_at = active_msgs.len() - keep;
        let older = &active_msgs[..split_at];
        let recent = &active_msgs[split_at..];

        let prior_summary = older
            .iter()
            .filter(|e| e.kind == EntryKind::Compaction)
            .map(|e| e.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let dropped_pairs: Vec<(String, String)> = older
            .iter()
            .filter(|e| e.kind != EntryKind::Compaction)
            .map(|e| {
                let mut c = e.content.clone();
                if !e.attachments.is_empty() {
                    let note = crate::attachments::compact_attachment_note(&e.attachments);
                    if !note.is_empty() {
                        if !c.is_empty() { c.push(' '); }
                        c.push_str(&note);
                    }
                }
                (e.role.clone(), c)
            })
            .collect();
        let header = format!(
            "[Compacted {} earlier turn(s) on branch '{}']",
            older.len(),
            self.active_meta().active_branch
        );
        let body = crate::conversation::summarize_dropped_turns(
            if prior_summary.trim().is_empty() {
                None
            } else {
                Some(prior_summary.as_str())
            },
            &dropped_pairs,
        );
        let summary = truncate_chars(&format!("{}\n{}", header, body), MAX_COMPACTION_SUMMARY_CHARS);

        let branch = self.active_meta().active_branch.clone();
        let checkpoint = SessionEntry {
            id: short_id("c"),
            parent_id: older.first().and_then(|e| e.parent_id.clone()),
            role: "system".to_string(),
            content: summary,
            timestamp: now_iso(),
            kind: EntryKind::Compaction,
            branch: branch.clone(),
            label: Some(format!("Compacted {} turns", older.len())),
            saved_progress: None,
            attachments: Vec::new(),
        };
        let checkpoint_id = checkpoint.id.clone();

        // Re-parent the first kept recent message onto the compaction checkpoint so the active path
        // starts at the checkpoint and continues cleanly through recent turns.
        let first_recent_id = recent[0].id.clone();
        self.entries.push(checkpoint);
        if let Some(first_recent) = self.entries.iter_mut().find(|e| e.id == first_recent_id) {
            first_recent.parent_id = Some(checkpoint_id);
        }

        // Remove older nodes that are NOT referenced as parents by any other branch.
        let older_ids: HashSet<String> = older.iter().map(|e| e.id.clone()).collect();
        let referenced_by_other: HashSet<String> = self
            .entries
            .iter()
            .filter(|e| !older_ids.contains(&e.id))
            .filter_map(|e| e.parent_id.clone())
            .collect();
        self.entries
            .retain(|e| !older_ids.contains(&e.id) || referenced_by_other.contains(&e.id));

        self.persist_active()?;
        Ok(self.state_view())
    }

    /// Automatically compact older turns into a durable checkpoint when the active path
    /// grows beyond max_active_entries, keeping recent turns intact and files bounded.
    pub fn maybe_auto_compact(&mut self, max_active_entries: usize, keep_recent: usize) -> bool {
        if self.active_messages().len() <= max_active_entries {
            return false;
        }
        self.compact_active_branch(keep_recent).is_ok()
    }

    pub fn new_session(&mut self, title: Option<&str>) -> Result<SessionStateView, String> {
        if self.privacy != ChatPrivacy::Normal {
            self.leave_private()?;
        }
        let id = short_id("sess");
        let now = now_iso();
        let clean_title = title
            .map(|t| truncate_chars(t.trim(), 48))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Main Session".to_string());
        let meta = SessionMeta {
            id: id.clone(),
            title: clean_title,
            active_branch: "main".to_string(),
            active_leaf_id: None,
            created_at: now.clone(),
            updated_at: now,
            entry_count: 0,
        };
        self.index.sessions.push(meta);
        self.index.active_session_id = id;
        self.entries.clear();
        self.prune_old_sessions();
        self.save_index()?;
        Ok(self.state_view())
    }

    /// Start a new chat, reusing the current one if it is already empty.
    pub fn open_new_session(&mut self, title: Option<&str>) -> Result<SessionStateView, String> {
        let untitled = title.is_none_or(|t| t.trim().is_empty());
        if untitled && self.entries.is_empty() {
            let path = session_jsonl_path(&self.data_dir, &self.index.active_session_id);
            match std::fs::read(&path) {
                Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => {
                    return Ok(self.state_view());
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(self.state_view());
                }
                Err(e) => return Err(format!("Could not read session: {}", e)),
            }
        }
        self.new_session(title)
    }

    pub fn switch_session(&mut self, session_id: &str) -> Result<SessionStateView, String> {
        if self.privacy != ChatPrivacy::Normal {
            self.leave_private()?;
        }
        if !self.index.sessions.iter().any(|s| s.id == session_id) {
            return Err(format!("Session '{}' not found", session_id));
        }
        let path = session_jsonl_path(&self.data_dir, session_id);
        if self.index.active_session_id != session_id || self.entries.is_empty() {
            // Check the file before changing state so an unreadable chat is never
            // treated as empty and overwritten by a later message.
            let has_data = match std::fs::read_to_string(&path) {
                Ok(raw) => !raw.trim().is_empty(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => return Err(format!("Could not read session: {}", e)),
            };
            let entries = read_jsonl(&path);
            if has_data && entries.is_empty() {
                return Err("Could not read any saved messages from this session.".to_string());
            }
            self.index.active_session_id = session_id.to_string();
            self.entries = entries;
        }
        self.repair_active_leaf();
        self.save_index()?;
        Ok(self.state_view())
    }

    pub fn list_branches(&self) -> Vec<BranchInfo> {
        let active_branch = self.active_meta().active_branch.clone();
        let mut names: Vec<String> = Vec::new();
        names.push("main".to_string());
        for e in &self.entries {
            if !names.contains(&e.branch) {
                names.push(e.branch.clone());
            }
        }
        if !names.contains(&active_branch) {
            names.push(active_branch.clone());
        }
        names
            .into_iter()
            .map(|name| {
                let branch_entries: Vec<&SessionEntry> =
                    self.entries.iter().filter(|e| e.branch == name).collect();
                let leaf = branch_entries.last().copied();
                let last_msg = branch_entries
                    .iter()
                    .rev()
                    .find(|e| e.kind == EntryKind::Message)
                    .copied();
                let msg_count = branch_entries
                    .iter()
                    .filter(|e| e.kind == EntryKind::Message)
                    .count();
                BranchInfo {
                    is_active: name == active_branch,
                    leaf_id: leaf.map(|e| e.id.clone()),
                    message_count: msg_count,
                    updated_at: leaf
                        .map(|e| e.timestamp.clone())
                        .unwrap_or_else(|| self.active_meta().updated_at.clone()),
                    preview: last_msg
                        .map(|e| truncate_chars(&e.content, 56))
                        .unwrap_or_else(|| "Empty branch".to_string()),
                    name,
                }
            })
            .collect()
    }

    pub fn state_view(&self) -> SessionStateView {
        let meta = self.active_meta();
        let mut entries = self.active_messages();
        for entry in &mut entries {
            entry.saved_progress = None;
        }
        SessionStateView {
            session_id: meta.id.clone(),
            title: meta.title.clone(),
            active_branch: meta.active_branch.clone(),
            active_leaf_id: meta.active_leaf_id.clone(),
            branches: self.list_branches(),
            entries,
            sessions: self.index.sessions.clone(),
        }
    }

    // ===== Conversation history panel, hidden chats, off-the-record =====

    pub fn privacy(&self) -> ChatPrivacy {
        self.privacy
    }

    #[allow(dead_code)]
    pub fn is_private(&self) -> bool {
        self.privacy != ChatPrivacy::Normal
    }

    fn save_hidden_index(&self) -> Result<(), String> {
        let raw = serde_json::to_vec_pretty(&self.hidden_sessions).map_err(|e| e.to_string())?;
        crate::privacy::write_encrypted(&crate::privacy::hidden_index_path(&self.data_dir), &raw)
    }

    fn save_normal_index(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(&self.index).map_err(|e| e.to_string())?;
        std::fs::write(index_path(&self.data_dir), json).map_err(|e| e.to_string())
    }

    /// Load hidden-chat metadata. Caller must have unlocked the Hidden section.
    pub fn load_hidden_index(&mut self) -> Result<(), String> {
        let raw = crate::privacy::read_encrypted(&crate::privacy::hidden_index_path(&self.data_dir))?;
        self.hidden_sessions = match raw {
            Some(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            None => Vec::new(),
        };
        Ok(())
    }

    fn remember_return_session(&mut self) {
        if self.privacy == ChatPrivacy::Normal {
            self.return_session_id = Some(self.index.active_session_id.clone());
        }
    }

    /// Leave a hidden or off-the-record chat and return to the previous normal conversation.
    pub fn leave_private(&mut self) -> Result<(), String> {
        match self.privacy {
            ChatPrivacy::Normal => return Ok(()),
            ChatPrivacy::Hidden => {
                let _ = self.persist_active();
            }
            ChatPrivacy::OffRecord => {}
        }
        self.privacy = ChatPrivacy::Normal;
        self.offrecord_meta = None;
        self.hidden_active_id.clear();
        crate::privacy::set_private_active(false);
        let target = self
            .return_session_id
            .take()
            .filter(|id| self.index.sessions.iter().any(|s| &s.id == id))
            .unwrap_or_else(|| self.index.active_session_id.clone());
        self.index.active_session_id = target.clone();
        self.entries = read_jsonl(&session_jsonl_path(&self.data_dir, &target));
        self.repair_active_leaf();
        self.save_index()
    }

    fn fresh_meta(title: &str) -> SessionMeta {
        let now = now_iso();
        SessionMeta {
            id: short_id("sess"),
            title: title.to_string(),
            active_branch: "main".to_string(),
            active_leaf_id: None,
            created_at: now.clone(),
            updated_at: now,
            entry_count: 0,
        }
    }

    /// Start a temporary chat that is never written to disk.
    pub fn start_offrecord(&mut self) -> Result<SessionStateView, String> {
        if self.privacy == ChatPrivacy::OffRecord {
            return Ok(self.state_view());
        }
        if self.privacy == ChatPrivacy::Hidden {
            self.persist_active()?;
        }
        self.remember_return_session();
        self.privacy = ChatPrivacy::OffRecord;
        self.hidden_active_id.clear();
        let mut meta = Self::fresh_meta("Off-the-record chat");
        meta.id = "offrecord".to_string();
        self.offrecord_meta = Some(meta);
        self.entries.clear();
        crate::privacy::set_private_active(true);
        Ok(self.state_view())
    }

    /// Start a new hidden chat. Requires the Hidden section to be unlocked.
    pub fn start_hidden(&mut self) -> Result<SessionStateView, String> {
        if !crate::privacy::is_unlocked() {
            return Err("Unlock Hidden chats first.".to_string());
        }
        if self.privacy == ChatPrivacy::Hidden && self.entries.is_empty() {
            return Ok(self.state_view());
        }
        if self.privacy == ChatPrivacy::Hidden {
            self.persist_active()?;
        }
        self.load_hidden_index()?;
        self.remember_return_session();
        let meta = Self::fresh_meta("Hidden chat");
        self.hidden_active_id = meta.id.clone();
        self.hidden_sessions.push(meta);
        self.privacy = ChatPrivacy::Hidden;
        self.offrecord_meta = None;
        self.entries.clear();
        crate::privacy::set_private_active(true);
        self.persist_active()?;
        Ok(self.state_view())
    }

    pub fn open_hidden(&mut self, session_id: &str) -> Result<SessionStateView, String> {
        if !crate::privacy::is_unlocked() {
            return Err("Unlock Hidden chats first.".to_string());
        }
        if self.privacy == ChatPrivacy::Hidden && self.hidden_active_id == session_id {
            return Ok(self.state_view());
        }
        if self.privacy == ChatPrivacy::Hidden {
            self.persist_active()?;
        }
        self.load_hidden_index()?;
        if !self.hidden_sessions.iter().any(|s| s.id == session_id) {
            return Err("Hidden chat not found.".to_string());
        }
        let raw = crate::privacy::read_encrypted(&crate::privacy::hidden_session_path(
            &self.data_dir,
            session_id,
        ))?;
        let entries = raw
            .map(|b| parse_jsonl(&String::from_utf8_lossy(&b)))
            .unwrap_or_default();
        self.remember_return_session();
        self.privacy = ChatPrivacy::Hidden;
        self.offrecord_meta = None;
        self.hidden_active_id = session_id.to_string();
        self.entries = entries;
        crate::privacy::set_private_active(true);
        self.repair_active_leaf();
        Ok(self.state_view())
    }

    /// Move the current normal conversation into Hidden (encrypted), removing the plaintext file.
    pub fn hide_current(&mut self) -> Result<SessionStateView, String> {
        if !crate::privacy::is_unlocked() {
            return Err("Unlock Hidden chats first.".to_string());
        }
        if self.privacy != ChatPrivacy::Normal {
            return Err("Only a normal conversation can be hidden.".to_string());
        }
        let id = self.index.active_session_id.clone();
        let meta = self.active_meta().clone();
        self.load_hidden_index()?;
        let raw = entries_to_jsonl(&self.entries)?;
        crate::privacy::write_encrypted(
            &crate::privacy::hidden_session_path(&self.data_dir, &id),
            raw.as_bytes(),
        )?;
        self.hidden_sessions.retain(|s| s.id != id);
        self.hidden_sessions.push(meta);
        self.save_hidden_index()?;
        // Remove the plaintext copy only after the encrypted copy is written.
        let _ = std::fs::remove_file(session_jsonl_path(&self.data_dir, &id));
        self.index.sessions.retain(|s| s.id != id);
        let next = self
            .index
            .sessions
            .iter()
            .max_by(|a, b| a.updated_at.cmp(&b.updated_at))
            .map(|s| s.id.clone());
        match next {
            Some(n) => {
                self.return_session_id = Some(n.clone());
                self.index.active_session_id = n;
            }
            None => {
                let fresh = Self::fresh_meta("Main Session");
                self.return_session_id = Some(fresh.id.clone());
                self.index.active_session_id = fresh.id.clone();
                self.index.sessions.push(fresh);
            }
        }
        self.save_normal_index()?;
        self.privacy = ChatPrivacy::Hidden;
        self.hidden_active_id = id;
        crate::privacy::set_private_active(true);
        self.repair_active_leaf();
        Ok(self.state_view())
    }

    /// Move the open hidden chat back to the normal list.
    pub fn unhide_current(&mut self) -> Result<SessionStateView, String> {
        if self.privacy != ChatPrivacy::Hidden {
            return Err("Open a hidden chat first.".to_string());
        }
        let id = self.hidden_active_id.clone();
        let mut meta = self.active_meta().clone();
        meta.entry_count = self.entries.len();
        write_jsonl(&session_jsonl_path(&self.data_dir, &id), &self.entries)?;
        self.index.sessions.retain(|s| s.id != id);
        self.index.sessions.push(meta);
        self.hidden_sessions.retain(|s| s.id != id);
        self.save_hidden_index()?;
        let _ = std::fs::remove_file(crate::privacy::hidden_session_path(&self.data_dir, &id));
        self.privacy = ChatPrivacy::Normal;
        self.hidden_active_id.clear();
        self.index.active_session_id = id;
        self.return_session_id = None;
        crate::privacy::set_private_active(false);
        self.save_normal_index()?;
        Ok(self.state_view())
    }

    /// Lock the Hidden section. If a hidden chat is open, leave it so its content leaves the screen.
    pub fn lock_hidden(&mut self) -> Result<bool, String> {
        let left = self.privacy == ChatPrivacy::Hidden;
        if left {
            self.leave_private()?;
        }
        self.hidden_sessions.clear();
        crate::privacy::lock();
        Ok(left)
    }

    pub fn rename_session(&mut self, session_id: &str, title: &str) -> Result<(), String> {
        let clean = truncate_chars(title.trim(), 60);
        if clean.is_empty() {
            return Err("Enter a name.".to_string());
        }
        if let Some(m) = self.index.sessions.iter_mut().find(|s| s.id == session_id) {
            m.title = clean;
            return self.save_normal_index();
        }
        if crate::privacy::is_unlocked() {
            if self.privacy != ChatPrivacy::Hidden {
                self.load_hidden_index()?;
            }
            if let Some(m) = self.hidden_sessions.iter_mut().find(|s| s.id == session_id) {
                m.title = clean;
                return self.save_hidden_index();
            }
        }
        Err("Conversation not found.".to_string())
    }

    pub fn delete_session(&mut self, session_id: &str) -> Result<SessionStateView, String> {
        if self.index.sessions.iter().any(|s| s.id == session_id) {
            if self.privacy != ChatPrivacy::Normal {
                return Err("Leave the hidden or off-the-record chat first.".to_string());
            }
            let _ = std::fs::remove_file(session_jsonl_path(&self.data_dir, session_id));
            self.index.sessions.retain(|s| s.id != session_id);
            if self.index.active_session_id == session_id {
                let next = self
                    .index
                    .sessions
                    .iter()
                    .filter(|s| s.entry_count > 0)
                    .max_by(|a, b| a.updated_at.cmp(&b.updated_at))
                    .or_else(|| {
                        self.index
                            .sessions
                            .iter()
                            .max_by(|a, b| a.updated_at.cmp(&b.updated_at))
                    })
                    .map(|s| s.id.clone());
                match next {
                    Some(n) => {
                        self.index.active_session_id = n.clone();
                        self.entries = read_jsonl(&session_jsonl_path(&self.data_dir, &n));
                    }
                    None => {
                        let fresh = Self::fresh_meta("Main Session");
                        self.index.active_session_id = fresh.id.clone();
                        self.index.sessions.push(fresh);
                        self.entries.clear();
                    }
                }
                self.repair_active_leaf();
            }
            self.save_normal_index()?;
            return Ok(self.state_view());
        }
        if crate::privacy::is_unlocked() {
            if self.privacy != ChatPrivacy::Hidden {
                self.load_hidden_index()?;
            }
            if self.hidden_sessions.iter().any(|s| s.id == session_id) {
                let was_open =
                    self.privacy == ChatPrivacy::Hidden && self.hidden_active_id == session_id;
                let _ = std::fs::remove_file(crate::privacy::hidden_session_path(
                    &self.data_dir,
                    session_id,
                ));
                self.hidden_sessions.retain(|s| s.id != session_id);
                self.save_hidden_index()?;
                if was_open {
                    self.entries.clear();
                    self.leave_private()?;
                }
                return Ok(self.state_view());
            }
        }
        Err("Conversation not found.".to_string())
    }

    fn display_title(meta: &SessionMeta, entries: &[SessionEntry]) -> String {
        let t = meta.title.trim();
        let generic = t.is_empty()
            || t == "Main Session"
            || t == "Hidden chat"
            || t.starts_with("sess_");
        if !generic {
            return t.to_string();
        }
        entries
            .iter()
            .find(|e| {
                e.role == "user" && e.kind == EntryKind::Message && !e.content.trim().is_empty()
            })
            .map(|e| {
                truncate_chars(
                    &e.content.split_whitespace().collect::<Vec<_>>().join(" "),
                    60,
                )
            })
            .unwrap_or_else(|| {
                if t.is_empty() {
                    "Untitled conversation".to_string()
                } else {
                    t.to_string()
                }
            })
    }

    fn branch_summaries(entries: &[SessionEntry], active_branch: &str) -> Vec<HistoryBranch> {
        let mut names: Vec<String> = vec!["main".to_string()];
        for e in entries {
            if !names.contains(&e.branch) {
                names.push(e.branch.clone());
            }
        }
        names
            .into_iter()
            .map(|name| {
                let mine: Vec<&SessionEntry> = entries.iter().filter(|e| e.branch == name).collect();
                let count = mine.iter().filter(|e| e.kind == EntryKind::Message).count();
                let marker = mine.iter().find(|e| e.kind == EntryKind::BranchLabel).copied();
                let label = if name == "main" {
                    "Main".to_string()
                } else {
                    let fork_point = marker
                        .and_then(|m| m.parent_id.as_deref())
                        .and_then(|pid| entries.iter().find(|e| e.id == pid));
                    let words = mine
                        .iter()
                        .find(|e| e.kind == EntryKind::Message && e.role == "user")
                        .copied()
                        .or(fork_point)
                        .map(|e| {
                            truncate_chars(
                                &e.content.split_whitespace().collect::<Vec<_>>().join(" "),
                                48,
                            )
                        })
                        .unwrap_or_default();
                    let custom = !name.starts_with("branch-") && name != "branch";
                    let mut label = if custom {
                        name.clone()
                    } else {
                        "Edited".to_string()
                    };
                    if !words.is_empty() {
                        label.push_str(": ");
                        label.push_str(&words);
                    }
                    label
                };
                let started_at = marker
                    .or_else(|| mine.first().copied())
                    .map(|e| e.timestamp.clone())
                    .unwrap_or_default();
                HistoryBranch {
                    is_active: name == active_branch,
                    name,
                    label,
                    message_count: count,
                    started_at,
                }
            })
            .collect()
    }

    fn content_snippet(entries: &[SessionEntry], q: &str) -> Option<String> {
        let hit = entries.iter().find(|e| {
            e.kind == EntryKind::Message && e.content.to_lowercase().contains(q)
        })?;
        let flat = hit.content.split_whitespace().collect::<Vec<_>>().join(" ");
        let lower = flat.to_lowercase();
        let pos = lower.find(q).unwrap_or(0);
        let start = flat[..pos.min(flat.len())]
            .char_indices()
            .rev()
            .nth(40)
            .map(|(i, _)| i)
            .unwrap_or(0);
        Some(truncate_chars(flat[start..].trim(), 100))
    }

    /// List conversations for the history panel. Hidden chats are included only
    /// when include_hidden is true and the Hidden section is unlocked.
    pub fn history_list(
        &mut self,
        query: Option<&str>,
        include_hidden: bool,
    ) -> Result<HistoryView, String> {
        let q = query
            .map(|q| q.trim().to_lowercase())
            .filter(|q| !q.is_empty());
        let active_id = self.active_meta().id.clone();
        let mut items: Vec<HistoryConversation> = Vec::new();
        for meta in self.index.sessions.clone() {
            let path = session_jsonl_path(&self.data_dir, &meta.id);
            let is_active = self.privacy == ChatPrivacy::Normal && meta.id == active_id;
            let entries = if is_active {
                self.entries.clone()
            } else {
                read_jsonl(&path)
            };
            let msg_count = entries
                .iter()
                .filter(|e| e.kind == EntryKind::Message)
                .count();
            // Hide empty placeholder conversations (never delete files here).
            if msg_count == 0 {
                continue;
            }
            let title = Self::display_title(&meta, &entries);
            let mut snippet = None;
            if let Some(q) = &q {
                let title_hit = title.to_lowercase().contains(q);
                snippet = Self::content_snippet(&entries, q);
                if !title_hit && snippet.is_none() {
                    continue;
                }
            }
            items.push(HistoryConversation {
                id: meta.id.clone(),
                title,
                created_at: meta.created_at.clone(),
                updated_at: meta.updated_at.clone(),
                message_count: msg_count,
                is_active,
                hidden: false,
                active_branch: meta.active_branch.clone(),
                branches: Self::branch_summaries(&entries, &meta.active_branch),
                snippet,
            });
        }
        let mut hidden_items = Vec::new();
        if include_hidden && crate::privacy::is_unlocked() {
            if self.privacy != ChatPrivacy::Hidden {
                self.load_hidden_index()?;
            }
            for meta in self.hidden_sessions.clone() {
                let is_active =
                    self.privacy == ChatPrivacy::Hidden && meta.id == self.hidden_active_id;
                let entries = if is_active {
                    self.entries.clone()
                } else {
                    crate::privacy::read_encrypted(&crate::privacy::hidden_session_path(
                        &self.data_dir,
                        &meta.id,
                    ))?
                    .map(|b| parse_jsonl(&String::from_utf8_lossy(&b)))
                    .unwrap_or_default()
                };
                let msg_count = entries
                    .iter()
                    .filter(|e| e.kind == EntryKind::Message)
                    .count();
                if msg_count == 0 && !is_active {
                    continue;
                }
                let title = Self::display_title(&meta, &entries);
                let mut snippet = None;
                if let Some(q) = &q {
                    snippet = Self::content_snippet(&entries, q);
                    if !title.to_lowercase().contains(q) && snippet.is_none() {
                        continue;
                    }
                }
                hidden_items.push(HistoryConversation {
                    id: meta.id.clone(),
                    title,
                    created_at: meta.created_at.clone(),
                    updated_at: meta.updated_at.clone(),
                    message_count: msg_count,
                    is_active,
                    hidden: true,
                    active_branch: meta.active_branch.clone(),
                    branches: Self::branch_summaries(&entries, &meta.active_branch),
                    snippet,
                });
            }
        }
        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        hidden_items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(HistoryView {
            conversations: items,
            hidden: hidden_items,
            privacy: match self.privacy {
                ChatPrivacy::Normal => "normal",
                ChatPrivacy::Hidden => "hidden",
                ChatPrivacy::OffRecord => "offrecord",
            }
            .to_string(),
            active_id,
            active_branch: self.active_meta().active_branch.clone(),
            pin_set: crate::privacy::pin_is_set(&self.data_dir),
            hidden_unlocked: crate::privacy::is_unlocked(),
        })
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("barycenter_sessions_test_{}_{}", tag, Uuid::new_v4().simple()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn tree_branching_switching_and_rewind() {
        let dir = temp_dir("branch");
        let mut store = SessionStore::load_or_init(dir.clone());
        let u1 = store.append_message("user", "Hello Barycenter").unwrap();
        let a1 = store.append_message("assistant", "Hello User").unwrap();
        let _u2 = store.append_message("user", "Main path question").unwrap();
        let _a2 = store.append_message("assistant", "Main path answer").unwrap();
        assert_eq!(store.active_messages().len(), 4);

        // Fork from a1 without losing main branch
        let forked = store.fork_from(&a1.id, Some("alt-plan")).unwrap();
        assert_eq!(forked.active_branch, "alt-plan");
        assert_eq!(forked.entries.len(), 2);
        assert_eq!(forked.entries[0].id, u1.id);
        assert_eq!(forked.entries[1].id, a1.id);

        store.append_message("user", "Alt path question").unwrap();
        assert_eq!(store.active_messages().len(), 3);
        assert_eq!(store.list_branches().len(), 2);

        // Switch back to main and verify original 4 messages are intact
        let back = store.switch_branch("main").unwrap();
        assert_eq!(back.active_branch, "main");
        assert_eq!(back.entries.len(), 4);
        assert_eq!(back.entries[2].content, "Main path question");

        // Rewind to u1
        let rewound = store.rewind_to(&u1.id).unwrap();
        assert_eq!(rewound.entries.len(), 1);
        assert_eq!(rewound.entries[0].id, u1.id);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compaction_creates_checkpoint_and_keeps_recent() {
        let dir = temp_dir("compact");
        let mut store = SessionStore::load_or_init(dir.clone());
        for i in 0..10 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            store.append_message(role, &format!("Turn message number {}", i)).unwrap();
        }
        assert_eq!(store.active_messages().len(), 10);

        let compacted = store.compact_active_branch(4).unwrap();
        // 1 compaction node + 4 kept recent messages = 5 entries on active path
        assert_eq!(compacted.entries.len(), 5);
        assert_eq!(compacted.entries[0].kind, EntryKind::Compaction);
        assert!(compacted.entries[0].content.contains("Compacted 6 earlier turn(s)"));
        assert_eq!(compacted.entries[1].content, "Turn message number 6");
        assert_eq!(compacted.entries[4].content, "Turn message number 9");

        // Persisted JSONL reloads identically
        let reloaded = SessionStore::load_or_init(dir.clone());
        assert_eq!(reloaded.active_messages().len(), 5);
        assert_eq!(reloaded.active_messages()[0].kind, EntryKind::Compaction);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_max_sessions_and_entry_bounds() {
        let dir = temp_dir("bounds");
        let mut store = SessionStore::load_or_init(dir.clone());
        for i in 0..(MAX_SESSIONS + 6) {
            store.new_session(Some(&format!("Session {}", i))).unwrap();
        }
        assert!(store.state_view().sessions.len() <= MAX_SESSIONS);

        // Long content is truncated cleanly
        let huge = "x".repeat(MAX_ENTRY_CONTENT_CHARS + 500);
        let e = store.append_message("user", &huge).unwrap();
        assert!(e.content.chars().count() <= MAX_ENTRY_CONTENT_CHARS);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_compact_preserves_opening_goal_and_plan_across_reload() {
        let dir = temp_dir("auto_compact");
        let mut store = SessionStore::load_or_init(dir.clone());
        store
            .append_message(
                "user",
                "Verified worker handoff: Example VM 100 Services, Example LLC filing dry-run.",
            )
            .unwrap();
        store
            .append_message(
                "assistant",
                "Here's the plan. Step 1: Build input pipeline. Step 2: Browser login.",
            )
            .unwrap();
        for i in 0..14 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            store.append_message(role, &format!("Step 1 follow-up {}", i)).unwrap();
        }
        assert!(!store.maybe_auto_compact(20, 6));
        assert!(store.maybe_auto_compact(12, 6));

        let reloaded = SessionStore::load_or_init(dir.clone());
        let active = reloaded.active_messages();
        assert_eq!(active.len(), 7); // 1 compaction checkpoint + 6 recent
        assert_eq!(active[0].kind, EntryKind::Compaction);
        assert!(active[0].content.contains("Example LLC filing dry-run"));
        assert!(active[0].content.contains("Step 1: Build input pipeline"));
        assert!(active[0].content.chars().count() <= MAX_COMPACTION_SUMMARY_CHARS);

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn switching_sessions_restores_full_history_and_syncs_conversation() {
        let dir = temp_dir("switch_full");
        let mut store = SessionStore::load_or_init(dir.clone());
        let first = store.active_session_meta().0;
        for i in 0..65 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            store.append_message(role, &format!("Original message {}", i)).unwrap();
        }
        let original = std::fs::read(session_jsonl_path(&dir, &first)).unwrap();
        let second = store.new_session(None).unwrap().session_id;
        store.append_message("user", "Another chat").unwrap();
        let mut conv = crate::conversation::ConversationStore::default();

        for _ in 0..2 {
            let view = crate::switch_session_and_sync(&mut store, &mut conv, &first).unwrap();
            assert_eq!(view.session_id, first);
            assert_eq!(view.entries.len(), 65);
            assert_eq!(conv.messages.len(), 65);
            assert_eq!(conv.messages[0].content, "Original message 0");
            assert_eq!(conv.messages[64].content, "Original message 64");

            crate::switch_session_and_sync(&mut store, &mut conv, &second).unwrap();
            assert_eq!(conv.messages.len(), 1);
            assert_eq!(conv.messages[0].content, "Another chat");
        }
        crate::switch_session_and_sync(&mut store, &mut conv, &first).unwrap();
        crate::switch_session_and_sync(&mut store, &mut conv, &first).unwrap();
        assert_eq!(conv.messages.len(), 65);
        assert!(crate::switch_session_and_sync(&mut store, &mut conv, "missing").is_err());
        assert_eq!(store.active_session_meta().0, first);
        assert_eq!(conv.messages.len(), 65);
        assert_eq!(store.state_view().sessions.len(), 2);
        assert_eq!(std::fs::read(session_jsonl_path(&dir, &first)).unwrap(), original);

        conv.clear();
        assert_eq!(crate::current_display_messages(&store, &mut conv).len(), 65);
        assert_eq!(conv.messages.len(), 65);

        let reloaded = SessionStore::load_or_init(dir.clone());
        assert_eq!(reloaded.active_session_meta().0, first);
        assert_eq!(reloaded.active_messages().len(), 65);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_or_missing_active_leaf_falls_back_to_active_branch() {
        let dir = temp_dir("stale_leaf");
        let mut store = SessionStore::load_or_init(dir.clone());
        let first = store.active_session_meta().0;
        let u1 = store.append_message("user", "First").unwrap();
        let a1 = store.append_message("assistant", "Second").unwrap();
        store.fork_from(&u1.id, Some("other")).unwrap();
        store.append_message("user", "Other branch").unwrap();
        store.switch_branch("main").unwrap();
        let second = store.new_session(None).unwrap().session_id;

        for stale in [Some("n_missing".to_string()), None] {
            store.switch_session(&first).unwrap();
            store.active_meta_mut().active_leaf_id = stale.clone();
            assert_eq!(store.active_messages().len(), 2);
            assert_eq!(store.active_messages().last().unwrap().id, a1.id);
            store.save_index().unwrap();

            let reloaded = SessionStore::load_or_init(dir.clone());
            assert_eq!(reloaded.active_messages().len(), 2);
            assert_eq!(reloaded.state_view().active_leaf_id.as_deref(), Some(a1.id.as_str()));

            store.switch_session(&second).unwrap();
            store
                .index
                .sessions
                .iter_mut()
                .find(|s| s.id == first)
                .unwrap()
                .active_leaf_id = stale;
            let mut conv = crate::conversation::ConversationStore::default();
            let view = crate::switch_session_and_sync(&mut store, &mut conv, &first).unwrap();
            assert_eq!(view.entries.len(), 2);
            assert_eq!(view.active_leaf_id.as_deref(), Some(a1.id.as_str()));
            assert_eq!(conv.messages.len(), 2);
            assert_eq!(conv.messages[1].content, "Second");
        }

        store.active_meta_mut().active_leaf_id = Some("n_missing".to_string());
        let appended = store.append_message("user", "Third").unwrap();
        assert_eq!(appended.parent_id.as_deref(), Some(a1.id.as_str()));
        assert_eq!(store.active_messages().len(), 3);

        store.rewind_to(&u1.id).unwrap();
        let rewound = store.switch_session(&first).unwrap();
        assert_eq!(rewound.entries.len(), 1);

        let empty = store.open_new_session(None).unwrap();
        assert!(empty.entries.is_empty());
        let reused = store.open_new_session(None).unwrap();
        assert_eq!(empty.session_id, reused.session_id);
        assert!(store.switch_session(&empty.session_id).unwrap().entries.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_parent_link_recovers_earlier_history() {
        let dir = temp_dir("broken_parent");
        let mut store = SessionStore::load_or_init(dir.clone());
        store.append_message("user", "First").unwrap();
        store.append_message("assistant", "Second").unwrap();
        store.append_message("user", "Third").unwrap();
        store.entries[2].parent_id = Some("n_missing".to_string());
        let contents: Vec<String> = store.active_messages().into_iter().map(|e| e.content).collect();
        assert_eq!(contents, vec!["First", "Second", "Third"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn snapshot_dir(dir: &std::path::Path) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        fn walk(p: &std::path::Path, out: &mut Vec<(String, u64)>) {
            if let Ok(rd) = std::fs::read_dir(p) {
                for e in rd.flatten() {
                    let path = e.path();
                    if path.is_dir() {
                        walk(&path, out);
                    } else {
                        out.push((
                            path.display().to_string(),
                            std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
                        ));
                    }
                }
            }
        }
        walk(dir, &mut out);
        out.sort();
        out
    }

    #[test]
    fn history_list_hides_empty_sessions_and_uses_readable_titles() {
        let dir = temp_dir("history");
        let mut store = SessionStore::load_or_init(dir.clone());
        store.append_message("user", "Plan the boat trip").unwrap();
        store.append_message("assistant", "Sure").unwrap();
        let first = store.active_session_meta().0;
        store.new_session(None).unwrap();
        store.new_session(None).unwrap();
        let view = store.history_list(None, false).unwrap();
        assert_eq!(view.conversations.len(), 1);
        assert_eq!(view.conversations[0].id, first);
        assert_eq!(view.conversations[0].title, "Plan the boat trip");
        assert_eq!(view.conversations[0].message_count, 2);
        let hits = store.history_list(Some("boat"), false).unwrap();
        assert_eq!(hits.conversations.len(), 1);
        let miss = store.history_list(Some("zzz-no-match"), false).unwrap();
        assert!(miss.conversations.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_chats_are_encrypted_and_excluded_from_normal_history_and_search() {
        let _g = crate::privacy::TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("hidden");
        let mut store = SessionStore::load_or_init(dir.clone());
        store.append_message("user", "Visible topic alpha").unwrap();
        crate::privacy::set_pin(&dir, "1234").unwrap();
        store.start_hidden().unwrap();
        assert_eq!(store.privacy(), ChatPrivacy::Hidden);
        store
            .append_message("user", "Hidden topic zephyr-secret")
            .unwrap();
        let hidden_id = store.active_session_meta().0;
        assert!(crate::privacy::is_private_active());

        // Encrypted at rest, stored outside sessions/, no plaintext anywhere.
        let blob = std::fs::read(crate::privacy::hidden_session_path(&dir, &hidden_id)).unwrap();
        assert!(!String::from_utf8_lossy(&blob).contains("zephyr-secret"));
        assert!(!session_jsonl_path(&dir, &hidden_id).exists());
        let index = std::fs::read_to_string(index_path(&dir)).unwrap();
        assert!(!index.contains(&hidden_id));

        // Normal history and cross-session search never show it.
        store.leave_private().unwrap();
        assert!(!crate::privacy::is_private_active());
        let view = store.history_list(None, false).unwrap();
        assert!(view.conversations.iter().all(|c| c.id != hidden_id));
        assert!(view.hidden.is_empty());
        let mem = crate::memory::MemoryStore::new(dir.clone());
        let hits = crate::project_memory::search_all_history(&dir, &mem, "zephyr-secret", 6);
        assert!(hits.is_empty());

        // Unlocked Hidden section lists it.
        let view = store.history_list(None, true).unwrap();
        assert_eq!(view.hidden.len(), 1);
        assert_eq!(view.hidden[0].id, hidden_id);
        store.open_hidden(&hidden_id).unwrap();
        assert!(store
            .active_messages()
            .iter()
            .any(|e| e.content.contains("zephyr-secret")));

        // Locking leaves the hidden chat and returns to the normal one.
        assert!(store.lock_hidden().unwrap());
        assert_eq!(store.privacy(), ChatPrivacy::Normal);
        assert!(!crate::privacy::is_unlocked());
        assert!(store.open_hidden(&hidden_id).is_err());
        assert!(store.history_list(None, true).unwrap().hidden.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hiding_a_conversation_removes_its_plaintext_file() {
        let _g = crate::privacy::TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("hide");
        let mut store = SessionStore::load_or_init(dir.clone());
        store.append_message("user", "Please hide quokka-topic").unwrap();
        let id = store.active_session_meta().0;
        crate::privacy::set_pin(&dir, "passphrase").unwrap();
        store.hide_current().unwrap();
        assert_eq!(store.privacy(), ChatPrivacy::Hidden);
        assert!(!session_jsonl_path(&dir, &id).exists());
        assert!(!std::fs::read_to_string(index_path(&dir)).unwrap().contains(&id));
        store.unhide_current().unwrap();
        assert_eq!(store.privacy(), ChatPrivacy::Normal);
        assert!(session_jsonl_path(&dir, &id).exists());
        crate::privacy::lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offrecord_chat_writes_no_files() {
        let dir = temp_dir("offrecord");
        let mut store = SessionStore::load_or_init(dir.clone());
        store.append_message("user", "Normal message").unwrap();
        let before = snapshot_dir(&dir);
        store.start_offrecord().unwrap();
        store
            .append_message("user", "Off record wombat-topic")
            .unwrap();
        store.append_message("assistant", "Understood").unwrap();
        store.compact_active_branch(2).ok();
        assert_eq!(snapshot_dir(&dir), before);
        assert!(store.history_list(None, false).unwrap().conversations.iter().all(|c| c.message_count > 0));
        store.leave_private().unwrap();
        assert_eq!(snapshot_dir(&dir), before);
        assert_eq!(store.active_messages().len(), 1);
        assert_eq!(store.privacy(), ChatPrivacy::Normal);
        let _ = std::fs::remove_dir_all(&dir);
    }

}
