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
pub const DEFAULT_KEEP_RECENT: usize = 6;
pub const MAX_COMPACTION_SUMMARY_CHARS: usize = 1_400;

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

pub struct SessionStore {
    data_dir: PathBuf,
    index: SessionIndex,
    entries: Vec<SessionEntry>,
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
            }
        };
        let _ = store.save_index();
        store
    }

    fn active_meta(&self) -> &SessionMeta {
        self.index
            .sessions
            .iter()
            .find(|s| s.id == self.index.active_session_id)
            .unwrap_or(&self.index.sessions[0])
    }

    fn active_meta_mut(&mut self) -> &mut SessionMeta {
        let id = self.index.active_session_id.clone();
        if let Some(pos) = self.index.sessions.iter().position(|s| s.id == id) {
            &mut self.index.sessions[pos]
        } else {
            &mut self.index.sessions[0]
        }
    }

    fn save_index(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(&self.index).map_err(|e| e.to_string())?;
        std::fs::write(index_path(&self.data_dir), json).map_err(|e| e.to_string())
    }

    fn persist_active(&mut self) -> Result<(), String> {
        self.enforce_session_bounds();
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
        // Ensure active_leaf_id still exists.
        let valid_leaf = self
            .active_meta()
            .active_leaf_id
            .as_ref()
            .is_some_and(|lid| self.entries.iter().any(|e| &e.id == lid));
        if !valid_leaf {
            let fallback = self.entries.last().map(|e| e.id.clone());
            self.active_meta_mut().active_leaf_id = fallback;
        }
    }

    pub fn append_message(&mut self, role: &str, content: &str) -> Result<SessionEntry, String> {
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
        let Some(mut cur_id) = self.active_meta().active_leaf_id.clone() else {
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
                Some(pid) => cur_id = pid.clone(),
                None => break,
            }
        }
        chain.reverse();
        chain
    }

    /// Active path from the latest Compaction checkpoint (inclusive) onward, omitting BranchLabel markers.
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

        let mut lines = Vec::new();
        lines.push(format!(
            "[Compacted {} earlier turn(s) on branch '{}']",
            older.len(),
            self.active_meta().active_branch
        ));
        for e in older {
            let role_tag = match e.role.as_str() {
                "user" => "User",
                "assistant" => "Assistant",
                _ => "Note",
            };
            let snippet = truncate_chars(e.content.split_whitespace().collect::<Vec<_>>().join(" ").as_str(), 120);
            lines.push(format!("- {}: {}", role_tag, snippet));
        }
        let summary = truncate_chars(&lines.join("\n"), MAX_COMPACTION_SUMMARY_CHARS);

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

    pub fn new_session(&mut self, title: Option<&str>) -> Result<SessionStateView, String> {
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

    pub fn switch_session(&mut self, session_id: &str) -> Result<SessionStateView, String> {
        if !self.index.sessions.iter().any(|s| s.id == session_id) {
            return Err(format!("Session '{}' not found", session_id));
        }
        self.index.active_session_id = session_id.to_string();
        self.entries = read_jsonl(&session_jsonl_path(&self.data_dir, session_id));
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
        SessionStateView {
            session_id: meta.id.clone(),
            title: meta.title.clone(),
            active_branch: meta.active_branch.clone(),
            active_leaf_id: meta.active_leaf_id.clone(),
            branches: self.list_branches(),
            entries: self.active_messages(),
            sessions: self.index.sessions.clone(),
        }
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
}
