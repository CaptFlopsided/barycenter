use crate::agent_progress::{redact, SavedProgress};
use crate::memory::MemoryStore;
use crate::sessions::{EntryKind, SessionEntry};
use chrono::Utc;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Hard storage caps so project memory stays tiny and bounded on disk and in prompts.
pub const MAX_PROJECTS: usize = 24;
pub const MAX_PROJECT_FILE_BYTES: usize = 4_096;
pub const MAX_PLAN_STEPS: usize = 16;
pub const MAX_MILESTONES: usize = 12;
pub const MAX_KEY_REFS: usize = 12;
pub const MAX_SESSION_IDS: usize = 12;
pub const MAX_PROMPT_BLOCK_CHARS: usize = 1_800;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    #[default]
    Active,
    Paused,
    Done,
}

impl ProjectStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProjectStatus::Active => "active",
            ProjectStatus::Paused => "paused",
            ProjectStatus::Done => "done",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "paused" | "hold" | "on_hold" | "waiting" => ProjectStatus::Paused,
            "done" | "completed" | "complete" | "finished" | "archived" => ProjectStatus::Done,
            _ => ProjectStatus::Active,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanStep {
    pub text: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectMemory {
    pub slug: String,
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub status: ProjectStatus,
    #[serde(default)]
    pub plan_steps: Vec<PlanStep>,
    #[serde(default)]
    pub completed_milestones: Vec<String>,
    #[serde(default)]
    pub next_step: String,
    #[serde(default)]
    pub key_refs: Vec<String>,
    pub updated_at: String,
    #[serde(default)]
    pub session_ids: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ProjectSaveInput {
    pub slug: Option<String>,
    pub title: Option<String>,
    pub goal: Option<String>,
    pub status: Option<ProjectStatus>,
    pub plan_steps: Option<Vec<PlanStep>>,
    pub completed_milestones: Option<Vec<String>>,
    pub next_step: Option<String>,
    pub key_refs: Option<Vec<String>>,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionSearchHit {
    pub source: String,
    pub role: String,
    pub timestamp: String,
    pub score: usize,
    pub snippet: String,
}

pub struct ProjectMemoryStore {
    data_dir: PathBuf,
    lock: Mutex<()>,
}

fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else if max_chars <= 1 {
        trimmed.chars().take(max_chars).collect()
    } else {
        let mut out: String = trimmed.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

fn clean_inline(s: &str, max_chars: usize) -> String {
    let redacted = redact(s);
    let compact = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    let stripped = compact
        .trim_matches(['*', '`', '-', ' ', '\t'])
        .to_string();
    truncate_chars(&stripped, max_chars)
}

pub fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "project".to_string()
    } else {
        out
    }
}

fn tokenize(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let tok = raw.trim_matches(['_', '-']).to_ascii_lowercase();
        if tok.len() >= 2 && !is_stopword(&tok) && seen.insert(tok.clone()) {
            out.push(tok);
        }
    }
    out
}

fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "the" | "and" | "for" | "that" | "this" | "with" | "from" | "have" | "will"
            | "your" | "you" | "are" | "was" | "were" | "what" | "when" | "where"
            | "into" | "onto" | "about" | "just" | "like" | "make" | "need" | "want"
            | "can" | "could" | "should" | "would" | "please" | "here" | "there"
            | "next" | "step" | "steps" | "plan" | "done" | "project"
    )
}

fn push_unique(vec: &mut Vec<String>, item: String, max_len: usize) {
    let cleaned = item.trim();
    if cleaned.is_empty() {
        return;
    }
    if vec.iter().any(|existing| existing.eq_ignore_ascii_case(cleaned)) {
        return;
    }
    vec.push(cleaned.to_string());
    if vec.len() > max_len {
        let excess = vec.len() - max_len;
        vec.drain(0..excess);
    }
}

fn enforce_bounds(proj: &mut ProjectMemory) {
    proj.slug = slugify(&proj.slug);
    proj.title = clean_inline(&proj.title, 96);
    if proj.title.is_empty() {
        proj.title = proj.slug.replace('-', " ");
    }
    proj.goal = clean_inline(&proj.goal, 340);
    proj.next_step = clean_inline(&proj.next_step, 190);

    let mut clean_steps = Vec::new();
    for step in proj.plan_steps.drain(..) {
        let text = clean_inline(&step.text, 150);
        if text.is_empty() {
            continue;
        }
        if let Some(existing) = clean_steps
            .iter_mut()
            .find(|s: &&mut PlanStep| s.text.eq_ignore_ascii_case(&text))
        {
            existing.done = existing.done || step.done;
        } else {
            clean_steps.push(PlanStep { text, done: step.done });
        }
    }
    if clean_steps.len() > MAX_PLAN_STEPS {
        clean_steps.truncate(MAX_PLAN_STEPS);
    }
    proj.plan_steps = clean_steps;

    let mut clean_milestones = Vec::new();
    for m in proj.completed_milestones.drain(..) {
        let text = clean_inline(&m, 140);
        push_unique(&mut clean_milestones, text, MAX_MILESTONES);
    }
    proj.completed_milestones = clean_milestones;

    let mut clean_refs = Vec::new();
    for r in proj.key_refs.drain(..) {
        let text = clean_inline(&r, 120);
        push_unique(&mut clean_refs, text, MAX_KEY_REFS);
    }
    proj.key_refs = clean_refs;

    let mut clean_sessions = Vec::new();
    for sid in proj.session_ids.drain(..) {
        let s = sid.trim().to_string();
        if !s.is_empty() {
            push_unique(&mut clean_sessions, s, MAX_SESSION_IDS);
        }
    }
    proj.session_ids = clean_sessions;

    if proj.next_step.is_empty() {
        if let Some(open) = proj.plan_steps.iter().find(|s| !s.done) {
            proj.next_step = truncate_chars(&open.text, 190);
        }
    }
}

fn serialize_bounded(proj: &mut ProjectMemory) -> Result<String, String> {
    enforce_bounds(proj);

    if let Ok(pretty) = serde_json::to_string_pretty(proj) {
        if pretty.len() <= MAX_PROJECT_FILE_BYTES {
            return Ok(pretty);
        }
    }

    let mut compact = serde_json::to_string(proj).map_err(|e| e.to_string())?;
    if compact.len() <= MAX_PROJECT_FILE_BYTES {
        return Ok(compact);
    }

    // Progressively trim least-critical history until strictly <= MAX_PROJECT_FILE_BYTES.
    for _ in 0..32 {
        if compact.len() <= MAX_PROJECT_FILE_BYTES {
            break;
        }
        if proj.completed_milestones.len() > 3 {
            proj.completed_milestones.remove(0);
        } else if proj.key_refs.len() > 4 {
            proj.key_refs.pop();
        } else if proj.plan_steps.len() > 6 {
            proj.plan_steps.pop();
        } else if proj.goal.chars().count() > 140 {
            proj.goal = truncate_chars(&proj.goal, 140);
        } else {
            for s in &mut proj.plan_steps {
                s.text = truncate_chars(&s.text, 80);
            }
            for m in &mut proj.completed_milestones {
                *m = truncate_chars(m, 80);
            }
            proj.next_step = truncate_chars(&proj.next_step, 100);
            if proj.session_ids.len() > 4 {
                proj.session_ids.drain(0..proj.session_ids.len() - 4);
            }
        }
        compact = serde_json::to_string(proj).map_err(|e| e.to_string())?;
    }

    if compact.len() > MAX_PROJECT_FILE_BYTES {
        proj.completed_milestones.clear();
        proj.key_refs.truncate(3);
        proj.plan_steps.truncate(4);
        proj.goal = truncate_chars(&proj.goal, 120);
        proj.next_step = truncate_chars(&proj.next_step, 90);
        compact = serde_json::to_string(proj).map_err(|e| e.to_string())?;
    }
    Ok(compact)
}

impl ProjectMemoryStore {
    pub fn new(data_dir: PathBuf) -> Self {
        let dir = data_dir.join("projects");
        let _ = std::fs::create_dir_all(&dir);
        Self {
            data_dir,
            lock: Mutex::new(()),
        }
    }

    pub fn projects_dir(&self) -> PathBuf {
        self.data_dir.join("projects")
    }

    fn project_path(&self, slug: &str) -> PathBuf {
        self.projects_dir().join(format!("{}.json", slugify(slug)))
    }

    fn list_unlocked(&self) -> Vec<ProjectMemory> {
        let dir = self.projects_dir();
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&p) {
                if let Ok(proj) = serde_json::from_str::<ProjectMemory>(&raw) {
                    items.push(proj);
                }
            }
        }
        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        items
    }

    pub fn list(&self) -> Vec<ProjectMemory> {
        let _g = self.lock.lock().unwrap();
        self.list_unlocked()
    }

    pub fn get(&self, slug_or_query: &str) -> Option<ProjectMemory> {
        let _g = self.lock.lock().unwrap();
        let q = slug_or_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return None;
        }
        let target_slug = slugify(&q);
        let items = self.list_unlocked();
        items
            .iter()
            .find(|p| p.slug.eq_ignore_ascii_case(&q) || p.slug == target_slug)
            .or_else(|| {
                items.iter().find(|p| {
                    p.title.to_ascii_lowercase().contains(&q)
                        || p.slug.contains(&target_slug)
                        || p.goal.to_ascii_lowercase().contains(&q)
                })
            })
            .cloned()
    }

    fn write_unlocked(&self, proj: &mut ProjectMemory) -> Result<ProjectMemory, String> {
        let dir = self.projects_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let body = serialize_bounded(proj)?;
        let path = self.project_path(&proj.slug);
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, body.as_bytes()).map_err(|e| e.to_string())?;
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        self.enforce_max_projects_unlocked(&proj.slug);
        Ok(proj.clone())
    }

    fn enforce_max_projects_unlocked(&self, keep_slug: &str) {
        let mut items = self.list_unlocked();
        if items.len() <= MAX_PROJECTS {
            return;
        }
        items.sort_by(|a, b| {
            let rank = |s: ProjectStatus| match s {
                ProjectStatus::Done => 0u8,
                ProjectStatus::Paused => 1u8,
                ProjectStatus::Active => 2u8,
            };
            rank(a.status)
                .cmp(&rank(b.status))
                .then_with(|| a.updated_at.cmp(&b.updated_at))
        });
        let mut count = items.len();
        for proj in items {
            if count <= MAX_PROJECTS {
                break;
            }
            if proj.slug == keep_slug {
                continue;
            }
            let _ = std::fs::remove_file(self.project_path(&proj.slug));
            count -= 1;
        }
    }

    pub fn save(&self, input: ProjectSaveInput) -> Result<ProjectMemory, String> {
        let _g = self.lock.lock().unwrap();
        let existing_items = self.list_unlocked();

        let desired_slug = input
            .slug
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(slugify)
            .or_else(|| {
                input
                    .title
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(slugify)
            })
            .or_else(|| {
                input
                    .goal
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|g| slugify(&truncate_chars(g, 42)))
            })
            .ok_or_else(|| "Provide at least a slug, title, or goal for project_save.".to_string())?;

        let mut proj = existing_items
            .into_iter()
            .find(|p| p.slug == desired_slug)
            .unwrap_or_else(|| ProjectMemory {
                slug: desired_slug.clone(),
                title: input
                    .title
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| desired_slug.replace('-', " ")),
                goal: String::new(),
                status: ProjectStatus::Active,
                plan_steps: Vec::new(),
                completed_milestones: Vec::new(),
                next_step: String::new(),
                key_refs: Vec::new(),
                updated_at: now_iso(),
                session_ids: Vec::new(),
            });

        if let Some(t) = input.title.filter(|s| !s.trim().is_empty()) {
            proj.title = t;
        }
        if let Some(g) = input.goal.filter(|s| !s.trim().is_empty()) {
            proj.goal = g;
        }
        if let Some(st) = input.status {
            proj.status = st;
        }
        if let Some(steps) = input.plan_steps {
            if !steps.is_empty() {
                proj.plan_steps = steps;
            }
        }
        if let Some(milestones) = input.completed_milestones {
            for m in milestones {
                push_unique(&mut proj.completed_milestones, m, MAX_MILESTONES);
            }
        }
        if let Some(ns) = input.next_step.filter(|s| !s.trim().is_empty()) {
            proj.next_step = ns;
        }
        if let Some(refs) = input.key_refs {
            for r in refs {
                push_unique(&mut proj.key_refs, r, MAX_KEY_REFS);
            }
        }
        if let Some(sid) = input.session_id.filter(|s| !s.trim().is_empty()) {
            push_unique(&mut proj.session_ids, sid, MAX_SESSION_IDS);
        }
        proj.updated_at = now_iso();

        self.write_unlocked(&mut proj)
    }

    pub fn prompt_block(&self) -> Option<String> {
        let items: Vec<ProjectMemory> = self
            .list()
            .into_iter()
            .filter(|p| p.status == ProjectStatus::Active)
            .take(3)
            .collect();
        if items.is_empty() {
            return None;
        }
        let mut out = String::from(
            "[Active Projects & Plans (persistent across sessions; use project_get/project_save/session_search for full details)]\n",
        );
        for proj in items {
            let date = proj.updated_at.get(0..10).unwrap_or(&proj.updated_at);
            let mut block = format!(
                "- {} (slug: {}, updated: {})\n",
                truncate_chars(&proj.title, 70),
                proj.slug,
                date
            );
            if !proj.goal.is_empty() {
                block.push_str(&format!("  Goal: {}\n", truncate_chars(&proj.goal, 180)));
            }
            if !proj.plan_steps.is_empty() {
                let done_count = proj.plan_steps.iter().filter(|s| s.done).count();
                let steps_inline = proj
                    .plan_steps
                    .iter()
                    .take(8)
                    .enumerate()
                    .map(|(i, s)| {
                        format!(
                            "{}.{} {}",
                            i + 1,
                            if s.done { "[x]" } else { "[ ]" },
                            truncate_chars(&s.text, 54)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" | ");
                block.push_str(&format!(
                    "  Plan ({}/{} done): {}\n",
                    done_count,
                    proj.plan_steps.len(),
                    steps_inline
                ));
            }
            if !proj.next_step.is_empty() {
                block.push_str(&format!("  Next: {}\n", truncate_chars(&proj.next_step, 120)));
            }
            if !proj.key_refs.is_empty() {
                let refs = proj
                    .key_refs
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                block.push_str(&format!("  Refs: {}\n", truncate_chars(&refs, 140)));
            }

            if out.chars().count() + block.chars().count() > MAX_PROMPT_BLOCK_CHARS {
                let remaining = MAX_PROMPT_BLOCK_CHARS.saturating_sub(out.chars().count());
                if remaining > 60 {
                    out.push_str(&truncate_chars(&block, remaining));
                }
                break;
            }
            out.push_str(&block);
        }
        Some(out.trim_end().to_string())
    }

    /// Fast, deterministic extractor that updates or creates a matching active project
    /// after a completed turn without making any extra LLM call.
    pub fn extract_and_update_from_turn(
        &self,
        session_id: &str,
        session_title: &str,
        user_text: &str,
        assistant_text: &str,
        saved_progress: Option<&SavedProgress>,
    ) -> Option<ProjectMemory> {
        let signal = extract_turn_signal(user_text, assistant_text, saved_progress);
        if signal.is_empty() {
            return None;
        }

        let _g = self.lock.lock().unwrap();
        let existing = self.list_unlocked();

        let matched_existing = existing
            .iter()
            .find(|p| p.session_ids.iter().any(|sid| sid == session_id))
            .or_else(|| find_overlapping_project(&existing, &signal))
            .cloned();

        let mut proj = if let Some(p) = matched_existing {
            p
        } else {
            if !signal.is_substantive_new_project() {
                return None;
            }
            let title = derive_project_title(&signal, session_title);
            let slug = slugify(&title);
            ProjectMemory {
                slug,
                title,
                goal: String::new(),
                status: ProjectStatus::Active,
                plan_steps: Vec::new(),
                completed_milestones: Vec::new(),
                next_step: String::new(),
                key_refs: Vec::new(),
                updated_at: now_iso(),
                session_ids: Vec::new(),
            }
        };

        merge_signal_into_project(&mut proj, &signal, session_id);
        proj.updated_at = now_iso();
        self.write_unlocked(&mut proj).ok()
    }

    /// On boot, seed a project file from an existing session's messages (read-only) if no
    /// project references that session yet. Never modifies the session JSONL file.
    pub fn seed_from_session_if_missing(
        &self,
        session_id: &str,
        session_title: &str,
        entries: &[SessionEntry],
    ) -> Option<ProjectMemory> {
        if session_id.trim().is_empty() || entries.is_empty() {
            return None;
        }
        let _g = self.lock.lock().unwrap();
        let existing = self.list_unlocked();
        if existing
            .iter()
            .any(|p| p.session_ids.iter().any(|sid| sid == session_id))
        {
            return None;
        }

        let mut combined = TurnSignal::default();
        let mut last_user = String::new();
        for entry in entries {
            if entry.kind != EntryKind::Message {
                continue;
            }
            if entry.role == "user" {
                last_user = entry.content.clone();
                let sig = extract_turn_signal(&last_user, "", None);
                combined.absorb(sig);
            } else if entry.role == "assistant" {
                let sig = extract_turn_signal(
                    &last_user,
                    &entry.content,
                    entry.saved_progress.as_ref(),
                );
                combined.absorb(sig);
            }
        }

        if !combined.is_substantive_new_project() {
            return None;
        }

        let title = derive_project_title(&combined, session_title);
        let slug = slugify(&title);
        let mut proj = existing
            .into_iter()
            .find(|p| p.slug == slug)
            .unwrap_or_else(|| ProjectMemory {
                slug,
                title,
                goal: String::new(),
                status: ProjectStatus::Active,
                plan_steps: Vec::new(),
                completed_milestones: Vec::new(),
                next_step: String::new(),
                key_refs: Vec::new(),
                updated_at: now_iso(),
                session_ids: Vec::new(),
            });

        merge_signal_into_project(&mut proj, &combined, session_id);
        proj.updated_at = now_iso();
        self.write_unlocked(&mut proj).ok()
    }
}

#[derive(Debug, Default)]
struct TurnSignal {
    explicit_title: Option<String>,
    goal: Option<String>,
    plan_steps: Vec<PlanStep>,
    completed_milestones: Vec<String>,
    next_step: Option<String>,
    key_refs: Vec<String>,
    has_durable_progress: bool,
    has_handoff_or_project_cue: bool,
}

impl TurnSignal {
    fn is_empty(&self) -> bool {
        self.goal.is_none()
            && self.plan_steps.is_empty()
            && self.completed_milestones.is_empty()
            && self.next_step.is_none()
            && self.key_refs.is_empty()
    }

    fn is_substantive_new_project(&self) -> bool {
        self.plan_steps.len() >= 3
            || (self.has_handoff_or_project_cue && (self.goal.is_some() || !self.key_refs.is_empty()))
            || (self.has_durable_progress && (self.goal.is_some() || self.next_step.is_some()))
    }

    fn absorb(&mut self, other: TurnSignal) {
        if self.explicit_title.is_none() && other.explicit_title.is_some() {
            self.explicit_title = other.explicit_title;
        }
        if let Some(g) = other.goal {
            if self.goal.as_ref().is_none_or(|old| old.len() < 30 && g.len() > old.len()) {
                self.goal = Some(g);
            }
        }
        if other.plan_steps.len() >= 3 {
            let done_texts: Vec<String> = self
                .plan_steps
                .iter()
                .filter(|s| s.done)
                .map(|s| s.text.to_ascii_lowercase())
                .collect();
            let mut next_steps = other.plan_steps;
            for s in &mut next_steps {
                if done_texts.iter().any(|d| d == &s.text.to_ascii_lowercase()) {
                    s.done = true;
                }
            }
            self.plan_steps = next_steps;
        }
        for m in other.completed_milestones {
            push_unique(&mut self.completed_milestones, m, MAX_MILESTONES);
        }
        if let Some(ns) = other.next_step {
            self.next_step = Some(ns);
        }
        for r in other.key_refs {
            push_unique(&mut self.key_refs, r, MAX_KEY_REFS);
        }
        self.has_durable_progress |= other.has_durable_progress;
        self.has_handoff_or_project_cue |= other.has_handoff_or_project_cue;
    }
}

static RE_NUMBERED: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\s*(?:[-*]\s+)?(?:Step\s+)?(\d{1,2})[.)\]:]\s+(.+)$").expect("valid numbered regex")
});
static RE_CHECKBOX: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\s*[-*]\s+\[([ xX])\]\s+(.+)$").expect("valid checkbox regex")
});
static RE_SSH_REF: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"\b([a-zA-Z0-9._-]+@[a-zA-Z0-9._-]+(?::(?:~/|/)[^\s,`'\x22\)]+)?)\b"#)
        .expect("valid ssh ref regex")
});
static RE_WIN_PATH: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"\b([A-Za-z]:\\[^\s,`'\"\)\]]{3,110})"#).expect("valid win path regex")
});
static RE_UNIX_PATH: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?:^|[\s(`'\"])((?:~/|/(?:home|opt|srv|etc|var|workspace)/)[^\s,`'\"\)\]]{2,110})"#)
        .expect("valid unix path regex")
});
static RE_GH_URL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+").expect("valid github url regex")
});

fn extract_turn_signal(
    user_text: &str,
    assistant_text: &str,
    saved_progress: Option<&SavedProgress>,
) -> TurnSignal {
    let mut sig = TurnSignal::default();

    let combined_lower = format!(
        "{}\n{}",
        user_text.to_ascii_lowercase(),
        assistant_text.to_ascii_lowercase()
    );
    if [
        "handoff",
        "end-to-end",
        "overall goal",
        "project:",
        "plan:",
        "multi-step",
        "pipeline",
        "worker",
        "deploy",
        "build ",
        "implement ",
    ]
    .iter()
    .any(|kw| combined_lower.contains(kw))
    {
        sig.has_handoff_or_project_cue = true;
    }

    for (is_user, text) in [(true, user_text), (false, assistant_text)] {
        if text.trim().is_empty() {
            continue;
        }
        extract_refs(text, &mut sig.key_refs);

        let mut numbered_block: Vec<PlanStep> = Vec::new();
        let mut best_plan: Vec<PlanStep> = Vec::new();

        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                if numbered_block.len() >= 3 && numbered_block.len() >= best_plan.len() {
                    best_plan = numbered_block.clone();
                }
                numbered_block.clear();
                continue;
            }
            let lower = line.to_ascii_lowercase();

            if let Some(rest) = strip_prefix_ci(line, &["project:", "project name:"]) {
                let cleaned = clean_inline(rest, 80);
                if !cleaned.is_empty() {
                    sig.explicit_title = Some(cleaned);
                    sig.has_handoff_or_project_cue = true;
                }
            }

            if let Some(rest) = strip_prefix_ci(
                line,
                &[
                    "goal:",
                    "overall goal:",
                    "objective:",
                    "end-to-end goal:",
                    "mission:",
                ],
            ) {
                let cleaned = clean_inline(rest, 300);
                if cleaned.len() >= 12 {
                    sig.goal = Some(cleaned);
                    sig.has_handoff_or_project_cue = true;
                }
            }

            if let Some(rest) = strip_prefix_ci(
                line,
                &[
                    "next unfinished step:",
                    "next step:",
                    "next action:",
                    "up next:",
                ],
            ) {
                let cleaned = clean_inline(rest, 190);
                if !cleaned.is_empty() {
                    sig.next_step = Some(cleaned);
                }
            }

            if let Some(rest) = strip_prefix_ci(line, &["completed:", "milestone:", "finished:"]) {
                let cleaned = clean_inline(rest, 140);
                if cleaned.len() >= 6 {
                    push_unique(&mut sig.completed_milestones, cleaned, MAX_MILESTONES);
                }
            }

            if let Some(cap) = RE_CHECKBOX.captures(line) {
                let done = cap[1].eq_ignore_ascii_case("x");
                let step_text = clean_inline(&cap[2], 150);
                if !step_text.is_empty() {
                    if done {
                        push_unique(&mut sig.completed_milestones, step_text.clone(), MAX_MILESTONES);
                    }
                    numbered_block.push(PlanStep {
                        text: step_text,
                        done,
                    });
                }
                continue;
            }

            if let Some(cap) = RE_NUMBERED.captures(line) {
                let raw_step = cap[2].trim();
                let step_lower = raw_step.to_ascii_lowercase();
                let done = step_lower.contains("[x]")
                    || raw_step.contains("✅")
                    || step_lower.contains("(done)")
                    || step_lower.contains("(completed)")
                    || step_lower.starts_with("done:")
                    || step_lower.starts_with("done —");
                let cleaned_step = clean_inline(
                    &raw_step
                        .replace("[x]", "")
                        .replace("[X]", "")
                        .replace("[ ]", "")
                        .replace("✅", ""),
                    150,
                );
                if !cleaned_step.is_empty() {
                    if done {
                        push_unique(
                            &mut sig.completed_milestones,
                            cleaned_step.clone(),
                            MAX_MILESTONES,
                        );
                    }
                    numbered_block.push(PlanStep {
                        text: cleaned_step,
                        done,
                    });
                }
                continue;
            }

            if numbered_block.len() >= 3 && numbered_block.len() >= best_plan.len() {
                best_plan = numbered_block.clone();
            }
            numbered_block.clear();

            if is_user
                && sig.goal.is_none()
                && line.len() >= 30
                && (lower.starts_with("we need ")
                    || lower.starts_with("i need ")
                    || lower.starts_with("let's build ")
                    || lower.starts_with("build ")
                    || lower.contains("from beginning to end")
                    || lower.contains("end-to-end"))
            {
                sig.goal = Some(clean_inline(line, 300));
                sig.has_handoff_or_project_cue = true;
            }
        }

        if numbered_block.len() >= 3 && numbered_block.len() >= best_plan.len() {
            best_plan = numbered_block;
        }
        if best_plan.len() >= 3 && best_plan.len() >= sig.plan_steps.len() {
            sig.plan_steps = best_plan;
        }
    }

    if let Some(sp) = saved_progress {
        sig.has_durable_progress = true;
        if sig.goal.is_none() && !sp.original_goal.trim().is_empty() {
            sig.goal = Some(clean_inline(&sp.original_goal, 300));
        }
        for line in sp.journal.lines() {
            let trimmed = line.trim();
            if trimmed.contains("[ok]") {
                let cleaned = clean_inline(trimmed, 140);
                if cleaned.len() >= 8 {
                    push_unique(&mut sig.completed_milestones, cleaned, MAX_MILESTONES);
                }
            }
        }
    }

    sig
}

fn strip_prefix_ci<'a>(line: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    let stripped = line.trim_start_matches(['*', '#', '-', ' ', '\t']);
    let lower = stripped.to_ascii_lowercase();
    for pref in prefixes {
        if lower.starts_with(pref) {
            return Some(stripped[pref.len()..].trim());
        }
    }
    None
}

fn extract_refs(text: &str, out: &mut Vec<String>) {
    let safe = redact(text);
    for cap in RE_SSH_REF.captures_iter(&safe) {
        let candidate = cap[1].trim_end_matches(['.', ',', ';', ':', ')']);
        let has_path = candidate.contains(":/") || candidate.contains(":~/");
        let after_at = candidate.split('@').nth(1).unwrap_or("");
        let looks_like_email = !has_path && after_at.contains('.');
        if !looks_like_email && candidate.len() >= 5 {
            push_unique(out, candidate.to_string(), MAX_KEY_REFS);
        }
    }
    for cap in RE_WIN_PATH.captures_iter(&safe) {
        let candidate = cap[1].trim_end_matches(['.', ',', ';', ')']);
        push_unique(out, candidate.to_string(), MAX_KEY_REFS);
    }
    for cap in RE_UNIX_PATH.captures_iter(&safe) {
        let candidate = cap[1].trim_end_matches(['.', ',', ';', ')']);
        push_unique(out, candidate.to_string(), MAX_KEY_REFS);
    }
    for m in RE_GH_URL.find_iter(&safe) {
        push_unique(out, m.as_str().to_string(), MAX_KEY_REFS);
    }
}

fn find_overlapping_project<'a>(
    existing: &'a [ProjectMemory],
    signal: &TurnSignal,
) -> Option<&'a ProjectMemory> {
    let sig_tokens: HashSet<String> = {
        let mut s = String::new();
        if let Some(ref t) = signal.explicit_title {
            s.push_str(t);
            s.push(' ');
        }
        if let Some(ref g) = signal.goal {
            s.push_str(g);
            s.push(' ');
        }
        for r in &signal.key_refs {
            s.push_str(r);
            s.push(' ');
        }
        tokenize(&s).into_iter().collect()
    };

    let mut best: Option<(usize, &ProjectMemory)> = None;
    for proj in existing.iter().filter(|p| p.status == ProjectStatus::Active) {
        let mut score = 0usize;
        for r in &signal.key_refs {
            if proj
                .key_refs
                .iter()
                .any(|pr| pr.eq_ignore_ascii_case(r) || pr.contains(r) || r.contains(pr))
            {
                score += 4;
            }
        }
        let proj_tokens: HashSet<String> =
            tokenize(&format!("{} {}", proj.title, proj.goal))
                .into_iter()
                .collect();
        let overlap = sig_tokens.intersection(&proj_tokens).count();
        score += overlap;
        if score >= 3 && best.as_ref().is_none_or(|(b, _)| score > *b) {
            best = Some((score, proj));
        }
    }
    best.map(|(_, p)| p)
}

fn derive_project_title(signal: &TurnSignal, session_title: &str) -> String {
    if let Some(ref t) = signal.explicit_title {
        return truncate_chars(t, 72);
    }
    let clean_sess = clean_inline(session_title, 72);
    if !clean_sess.is_empty()
        && !clean_sess.eq_ignore_ascii_case("new chat")
        && !clean_sess.eq_ignore_ascii_case("default")
        && !clean_sess.eq_ignore_ascii_case("main")
    {
        return clean_sess;
    }
    if let Some(ref g) = signal.goal {
        let first_clause = g.split(['.', '\n', '—']).next().unwrap_or(g).trim();
        let t = truncate_chars(first_clause, 64);
        if !t.is_empty() {
            return t;
        }
    }
    if let Some(first_step) = signal.plan_steps.first() {
        return truncate_chars(&first_step.text, 64);
    }
    "Active Project".to_string()
}

fn merge_signal_into_project(proj: &mut ProjectMemory, signal: &TurnSignal, session_id: &str) {
    if proj.goal.is_empty() {
        if let Some(ref g) = signal.goal {
            proj.goal = g.clone();
        }
    }
    if signal.plan_steps.len() >= 3 {
        let prev_done: Vec<String> = proj
            .plan_steps
            .iter()
            .filter(|s| s.done)
            .map(|s| s.text.to_ascii_lowercase())
            .collect();
        let mut merged_steps = signal.plan_steps.clone();
        for s in &mut merged_steps {
            if prev_done.iter().any(|d| d == &s.text.to_ascii_lowercase()) {
                s.done = true;
            }
        }
        proj.plan_steps = merged_steps;
    }
    for m in &signal.completed_milestones {
        push_unique(&mut proj.completed_milestones, m.clone(), MAX_MILESTONES);
    }
    if let Some(ref ns) = signal.next_step {
        proj.next_step = ns.clone();
    } else if proj.next_step.is_empty() {
        if let Some(open) = proj.plan_steps.iter().find(|s| !s.done) {
            proj.next_step = open.text.clone();
        }
    }
    for r in &signal.key_refs {
        push_unique(&mut proj.key_refs, r.clone(), MAX_KEY_REFS);
    }
    if !session_id.trim().is_empty() {
        push_unique(&mut proj.session_ids, session_id.to_string(), MAX_SESSION_IDS);
    }
}

/// Cross-session search across all sessions/*.jsonl, projects/*.json, and memory.json.
pub fn search_all_history(
    data_dir: &Path,
    memory: &MemoryStore,
    query: &str,
    limit: usize,
) -> Vec<SessionSearchHit> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let cap = limit.clamp(1, 12);
    let q_lower = q.to_ascii_lowercase();
    let tokens: Vec<String> = q_lower
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(|s| s.trim_matches(['_', '-']))
        .filter(|s| s.len() >= 2)
        .map(|s| s.to_string())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut hits: Vec<SessionSearchHit> = Vec::new();

    // 1) Search all saved session .jsonl files
    let sessions_dir = data_dir.join("sessions");
    if let Ok(rd) = std::fs::read_dir(&sessions_dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let session_id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("session")
                .to_string();
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in raw.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(se) = serde_json::from_str::<SessionEntry>(line) else {
                    continue;
                };
                if se.content.trim().is_empty() {
                    continue;
                }
                let score = score_text(&se.content, &q_lower, &tokens);
                if score > 0 {
                    hits.push(SessionSearchHit {
                        source: format!("session:{}", session_id),
                        role: se.role,
                        timestamp: se.timestamp,
                        score,
                        snippet: excerpt_around(&se.content, &q_lower, &tokens, 220),
                    });
                }
            }
        }
    }

    // 2) Search all project memory files
    let proj_store = ProjectMemoryStore::new(data_dir.to_path_buf());
    for proj in proj_store.list() {
        let mut blob = format!(
            "{} | status: {} | goal: {} | next: {}",
            proj.title,
            proj.status.as_str(),
            proj.goal,
            proj.next_step
        );
        if !proj.plan_steps.is_empty() {
            blob.push_str(" | steps: ");
            blob.push_str(
                &proj
                    .plan_steps
                    .iter()
                    .map(|s| format!("{} {}", if s.done { "[x]" } else { "[ ]" }, s.text))
                    .collect::<Vec<_>>()
                    .join("; "),
            );
        }
        if !proj.key_refs.is_empty() {
            blob.push_str(" | refs: ");
            blob.push_str(&proj.key_refs.join(", "));
        }
        let score = score_text(&blob, &q_lower, &tokens);
        if score > 0 {
            hits.push(SessionSearchHit {
                source: format!("project:{}", proj.slug),
                role: "project".to_string(),
                timestamp: proj.updated_at,
                score: score + 2,
                snippet: excerpt_around(&blob, &q_lower, &tokens, 220),
            });
        }
    }

    // 3) Search flat long-term memory.json
    for mem in memory.recall(q, cap) {
        let score = score_text(&mem.content, &q_lower, &tokens).max(1);
        hits.push(SessionSearchHit {
            source: format!("memory:{}", mem.category),
            role: "memory".to_string(),
            timestamp: mem.updated_at,
            score,
            snippet: excerpt_around(&mem.content, &q_lower, &tokens, 220),
        });
    }

    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| b.timestamp.cmp(&a.timestamp)));
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for hit in hits {
        let key = format!("{}|{}", hit.source, hit.snippet.to_ascii_lowercase());
        if seen.contains_key(&key) {
            continue;
        }
        seen.insert(key, 1);
        out.push(hit);
        if out.len() >= cap {
            break;
        }
    }
    out
}

fn score_text(text: &str, q_lower: &str, tokens: &[String]) -> usize {
    let lower = text.to_ascii_lowercase();
    let mut score = 0usize;
    if lower.contains(q_lower) {
        score += 6;
    }
    let mut matched = 0usize;
    for tok in tokens {
        if lower.contains(tok.as_str()) {
            matched += 1;
            score += 2;
        }
    }
    if !tokens.is_empty() && matched == tokens.len() {
        score += 3;
    }
    score
}

fn excerpt_around(text: &str, q_lower: &str, tokens: &[String], max_chars: usize) -> String {
    let safe = redact(text);
    let compact = safe.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        return compact;
    }
    let lower = compact.to_ascii_lowercase();
    let byte_pos = lower
        .find(q_lower)
        .or_else(|| tokens.iter().filter_map(|t| lower.find(t.as_str())).min())
        .unwrap_or(0);
    let char_pos = compact[..byte_pos].chars().count();
    let start = char_pos.saturating_sub(max_chars / 3);
    let chars: Vec<char> = compact.chars().collect();
    let end = (start + max_chars).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

pub fn format_project_detail(proj: &ProjectMemory) -> String {
    let mut lines = vec![
        format!("Project: {} (slug: {})", proj.title, proj.slug),
        format!("Status: {} | Updated: {}", proj.status.as_str(), proj.updated_at),
    ];
    if !proj.goal.is_empty() {
        lines.push(format!("Goal: {}", proj.goal));
    }
    if !proj.plan_steps.is_empty() {
        lines.push("Plan steps:".to_string());
        for (i, s) in proj.plan_steps.iter().enumerate() {
            lines.push(format!(
                "  {}. [{}] {}",
                i + 1,
                if s.done { "x" } else { " " },
                s.text
            ));
        }
    }
    if !proj.completed_milestones.is_empty() {
        lines.push("Completed milestones:".to_string());
        for m in &proj.completed_milestones {
            lines.push(format!("  - {}", m));
        }
    }
    if !proj.next_step.is_empty() {
        lines.push(format!("Next step: {}", proj.next_step));
    }
    if !proj.key_refs.is_empty() {
        lines.push(format!("Key refs: {}", proj.key_refs.join(", ")));
    }
    if !proj.session_ids.is_empty() {
        lines.push(format!("Sessions: {}", proj.session_ids.join(", ")));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir(label: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("barycenter-proj-mem-{}-{}", label, Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn saves_reloads_and_enforces_4kb_file_cap() {
        let dir = temp_dir("cap4k");
        let store = ProjectMemoryStore::new(dir.clone());

        let big_steps: Vec<PlanStep> = (1..=30)
            .map(|i| PlanStep {
                text: format!("Step {} {}", i, "detail ".repeat(40)),
                done: i % 2 == 0,
            })
            .collect();
        let big_milestones: Vec<String> = (1..=25)
            .map(|i| format!("Milestone {} {}", i, "completed ".repeat(35)))
            .collect();
        let big_refs: Vec<String> = (1..=20)
            .map(|i| format!("alex@services:~/very-long-path-segment-{}/dir/file.mjs", i))
            .collect();

        let saved = store
            .save(ProjectSaveInput {
                slug: Some("Example LLC Worker".to_string()),
                title: Some("Example LLC Filing Worker".to_string()),
                goal: Some("End-to-end automation ".repeat(30)),
                status: Some(ProjectStatus::Active),
                plan_steps: Some(big_steps),
                completed_milestones: Some(big_milestones),
                next_step: Some("Run dry-run validator ".repeat(20)),
                key_refs: Some(big_refs),
                session_id: Some("sess_123".to_string()),
            })
            .unwrap();

        let path = dir.join("projects").join(format!("{}.json", saved.slug));
        let meta = std::fs::metadata(&path).unwrap();
        assert!(
            meta.len() as usize <= MAX_PROJECT_FILE_BYTES,
            "project file exceeded 4KB: {} bytes",
            meta.len()
        );
        assert!(saved.plan_steps.len() <= MAX_PLAN_STEPS);
        assert!(saved.completed_milestones.len() <= MAX_MILESTONES);
        assert!(saved.key_refs.len() <= MAX_KEY_REFS);

        let reloaded = ProjectMemoryStore::new(dir.clone());
        let fetched = reloaded.get("example-llc-worker").unwrap();
        assert_eq!(fetched.title, "Example LLC Filing Worker");
        assert_eq!(fetched.status, ProjectStatus::Active);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_max_24_projects_with_lru_eviction() {
        let dir = temp_dir("max24");
        let store = ProjectMemoryStore::new(dir.clone());

        for i in 1..=28 {
            let status = if i <= 5 {
                ProjectStatus::Done
            } else {
                ProjectStatus::Active
            };
            store
                .save(ProjectSaveInput {
                    slug: Some(format!("proj-{:02}", i)),
                    title: Some(format!("Project {:02}", i)),
                    goal: Some(format!("Goal for project {}", i)),
                    status: Some(status),
                    ..Default::default()
                })
                .unwrap();
        }

        let all = store.list();
        assert_eq!(all.len(), MAX_PROJECTS);
        assert!(store.get("proj-28").is_some());
        assert!(store.get("proj-01").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_extracts_numbered_plan_next_step_and_refs_and_injects_prompt() {
        let dir = temp_dir("extract");
        let store = ProjectMemoryStore::new(dir.clone());

        let user = "We need that worker on alex@services:~/acme-filing-dryrun/ to login and submit a Example LLC form from beginning to end.";
        let assistant = concat!(
            "Goal: Build the end-to-end Example SOS LLC filing pipeline on Services.\n\n",
            "Here is the 8-step plan:\n",
            "1. [x] Verify SSH access to alex@services:~/acme-filing-dryrun/\n",
            "2. [x] Upload validate.mjs to ~/acme-filing-dryrun/validate.mjs\n",
            "3. [ ] Update manifest.json with required fields\n",
            "4. [ ] Run node validate.mjs against test-packet-001\n",
            "5. [ ] Wire Playwright login step for Example SOS\n",
            "6. [ ] Map website/iPhone payload fields to portal inputs\n",
            "7. [ ] Capture dry-run confirmation screenshot\n",
            "8. [ ] Run end-to-end dry-run verification\n\n",
            "Next unfinished step: Update manifest.json with required fields and re-run validate.mjs."
        );

        let proj = store
            .extract_and_update_from_turn("sess_abc", "Example LLC Worker", user, assistant, None)
            .expect("should create project from multi-step plan");

        assert_eq!(proj.plan_steps.len(), 8);
        assert!(proj.plan_steps[0].done);
        assert!(proj.plan_steps[1].done);
        assert!(!proj.plan_steps[2].done);
        assert!(proj.next_step.contains("manifest.json"));
        assert!(proj
            .key_refs
            .iter()
            .any(|r| r.contains("alex@services:~/acme-filing-dryrun")));

        let block = store.prompt_block().expect("should emit prompt block");
        assert!(block.contains("Active Projects & Plans"));
        assert!(block.contains("Example LLC Worker"));
        assert!(block.contains("manifest.json"));
        assert!(block.chars().count() <= MAX_PROMPT_BLOCK_CHARS);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn seeds_from_session_entries_without_touching_jsonl() {
        let dir = temp_dir("seed");
        let store = ProjectMemoryStore::new(dir.clone());
        let entries = vec![
            SessionEntry {
                id: "e1".into(),
                parent_id: None,
                role: "user".into(),
                content: "Here is the worker handoff for alex@services:~/acme-filing-dryrun/. We need it to submit an LLC form end-to-end.".into(),
                timestamp: now_iso(),
                kind: EntryKind::Message,
                branch: "main".into(),
                label: None,
                saved_progress: None,
                attachments: Vec::new(),
            },
            SessionEntry {
                id: "e2".into(),
                parent_id: Some("e1".into()),
                role: "assistant".into(),
                content: "Plan:\n1. Inspect worker\n2. Upload validator\n3. Validate manifest\nNext step: Upload validator".into(),
                timestamp: now_iso(),
                kind: EntryKind::Message,
                branch: "main".into(),
                label: None,
                saved_progress: None,
                attachments: Vec::new(),
            },
        ];

        let seeded = store
            .seed_from_session_if_missing("sess_4a516c878a", "Worker Handoff", &entries)
            .expect("should seed project");
        assert!(seeded.session_ids.contains(&"sess_4a516c878a".to_string()));
        assert_eq!(seeded.plan_steps.len(), 3);

        assert!(store
            .seed_from_session_if_missing("sess_4a516c878a", "Worker Handoff", &entries)
            .is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cross_session_search_finds_matches_across_sessions_projects_and_memory() {
        let dir = temp_dir("search");
        let sessions_dir = dir.join("sessions");
        std::fs::create_dir_all(&sessions_dir).unwrap();

        let e1 = SessionEntry {
            id: "m1".into(),
            parent_id: None,
            role: "user".into(),
            content: "Let's deploy the Valheim dedicated server on homeserver with password=supersecret123".into(),
            timestamp: "2026-12-27T10:00:00Z".into(),
            kind: EntryKind::Message,
            branch: "main".into(),
            label: None,
            saved_progress: None,
            attachments: Vec::new(),
        };
        let e2 = SessionEntry {
            id: "m2".into(),
            parent_id: None,
            role: "assistant".into(),
            content: "Verified Example SOS validator at ~/acme-filing-dryrun/validate.mjs".into(),
            timestamp: "2026-12-28T11:00:00Z".into(),
            kind: EntryKind::Message,
            branch: "main".into(),
            label: None,
            saved_progress: None,
            attachments: Vec::new(),
        };
        std::fs::write(
            sessions_dir.join("sess_old.jsonl"),
            format!("{}\n", serde_json::to_string(&e1).unwrap()),
        )
        .unwrap();
        std::fs::write(
            sessions_dir.join("sess_new.jsonl"),
            format!("{}\n", serde_json::to_string(&e2).unwrap()),
        )
        .unwrap();

        let proj_store = ProjectMemoryStore::new(dir.clone());
        proj_store
            .save(ProjectSaveInput {
                slug: Some("example-sos".into()),
                title: Some("Example SOS Pipeline".into()),
                goal: Some("Validate and submit Example LLC filings".into()),
                ..Default::default()
            })
            .unwrap();

        let mem = MemoryStore::new(dir.clone());
        mem.remember("project", "Example SOS dry-run uses test-packet-001")
            .unwrap();

        let hits = search_all_history(&dir, &mem, "Example SOS", 6);
        assert!(hits.iter().any(|h| h.source == "session:sess_new"));
        assert!(hits.iter().any(|h| h.source == "project:example-sos"));
        assert!(hits.iter().any(|h| h.source == "memory:project"));

        let secret_hits = search_all_history(&dir, &mem, "Valheim homeserver", 6);
        assert_eq!(secret_hits.len(), 1);
        assert_eq!(secret_hits[0].source, "session:sess_old");
        assert!(
            !secret_hits[0].snippet.contains("supersecret123"),
            "snippet should redact secrets: {}",
            secret_hits[0].snippet
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
