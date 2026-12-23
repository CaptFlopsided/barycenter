use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

/// Hard storage caps so durable memory stays tiny on disk and in RAM.
pub const MAX_MEMORY_ENTRIES: usize = 500;
pub const MAX_MEMORY_CHARS: usize = 500;

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect::<String>().trim_end().to_string()
}

/// Drop the oldest entries (by updated_at) until at most MAX_MEMORY_ENTRIES remain.
/// Returns true if anything was removed.
fn enforce_entry_cap(entries: &mut Vec<MemoryEntry>) -> bool {
    if entries.len() <= MAX_MEMORY_ENTRIES {
        return false;
    }
    let drop_count = entries.len() - MAX_MEMORY_ENTRIES;
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|&a, &b| entries[a].updated_at.cmp(&entries[b].updated_at));
    let victims: HashSet<usize> = order.into_iter().take(drop_count).collect();
    let mut idx = 0usize;
    entries.retain(|_| {
        let keep = !victims.contains(&idx);
        idx += 1;
        keep
    });
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryEntry {
    pub id: String,
    pub category: String,
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
}

pub struct MemoryStore {
    path: PathBuf,
    entries: Mutex<Vec<MemoryEntry>>,
}

fn normalize_category(cat: &str) -> String {
    let trimmed = cat.trim().to_lowercase();
    match trimmed.as_str() {
        "preference" | "fact" | "project" | "system" => trimmed,
        "" => "fact".to_string(),
        other => other.chars().take(32).collect(),
    }
}

fn normalize_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(|t| t.to_string())
        .collect()
}

fn write_json_atomic(path: &Path, entries: &[MemoryEntry]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string(entries).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, &json).map_err(|e| e.to_string())?;
    if std::fs::rename(&tmp, path).is_err() {
        std::fs::write(path, &json).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

impl MemoryStore {
    pub fn new(data_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        let path = data_dir.join("memory.json");
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<MemoryEntry>>(&s).ok())
            .unwrap_or_default();
        let mut entries = entries;
        let pruned = enforce_entry_cap(&mut entries);
        if pruned || !path.exists() {
            let _ = write_json_atomic(&path, &entries);
        }
        Self {
            path,
            entries: Mutex::new(entries),
        }
    }

    pub fn list(&self) -> Vec<MemoryEntry> {
        let mut items = self.entries.lock().unwrap().clone();
        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        items
    }

    pub fn remember(&self, category: &str, content: &str) -> Result<MemoryEntry, String> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err("Memory content cannot be empty.".to_string());
        }
        let truncated = truncate_chars(trimmed, MAX_MEMORY_CHARS);
        let clean = truncated.as_str();
        let cat = normalize_category(category);
        let key = normalize_key(clean);
        let now = Utc::now().to_rfc3339();

        let mut guard = self.entries.lock().unwrap();
        if let Some(existing) = guard.iter_mut().find(|e| normalize_key(&e.content) == key) {
            existing.category = cat;
            existing.content = clean.to_string();
            existing.updated_at = now;
            let updated = existing.clone();
            write_json_atomic(&self.path, &guard)?;
            return Ok(updated);
        }

        let entry = MemoryEntry {
            id: Uuid::new_v4().to_string(),
            category: cat,
            content: clean.to_string(),
            created_at: now.clone(),
            updated_at: now,
        };
        guard.push(entry.clone());
        enforce_entry_cap(&mut guard);
        write_json_atomic(&self.path, &guard)?;
        Ok(entry)
    }

    pub fn recall(&self, query: &str, limit: usize) -> Vec<MemoryEntry> {
        let guard = self.entries.lock().unwrap();
        if guard.is_empty() || limit == 0 {
            return Vec::new();
        }
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            let mut all = guard.clone();
            all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            all.truncate(limit);
            return all;
        }

        let tokens = tokenize(&q);
        let mut scored: Vec<(usize, &MemoryEntry)> = guard
            .iter()
            .filter_map(|e| {
                let hay = format!("{} {}", e.category.to_lowercase(), e.content.to_lowercase());
                let mut score = 0usize;
                if hay.contains(&q) {
                    score += 10;
                }
                for tok in &tokens {
                    if hay.contains(tok.as_str()) {
                        score += 2;
                    }
                }
                if score > 0 {
                    Some((score, e))
                } else {
                    None
                }
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.updated_at.cmp(&a.1.updated_at)));
        scored.into_iter().take(limit).map(|(_, e)| e.clone()).collect()
    }

    pub fn delete_by_id(&self, id: &str) -> Result<bool, String> {
        let target = id.trim();
        let mut guard = self.entries.lock().unwrap();
        let before = guard.len();
        guard.retain(|e| e.id != target);
        let removed = guard.len() < before;
        if removed {
            write_json_atomic(&self.path, &guard)?;
        }
        Ok(removed)
    }

    pub fn forget(&self, id_or_query: &str) -> Result<usize, String> {
        let q = id_or_query.trim();
        if q.is_empty() {
            return Err("Provide a memory ID or search phrase to forget.".to_string());
        }
        let mut guard = self.entries.lock().unwrap();
        let before = guard.len();
        if guard.iter().any(|e| e.id == q) {
            guard.retain(|e| e.id != q);
        } else {
            let lower = q.to_lowercase();
            let tokens = tokenize(&lower);
            guard.retain(|e| {
                let hay = format!("{} {}", e.category.to_lowercase(), e.content.to_lowercase());
                if hay.contains(&lower) {
                    return false;
                }
                if tokens.len() >= 2 && tokens.iter().all(|t| hay.contains(t.as_str())) {
                    return false;
                }
                true
            });
        }
        let removed = before.saturating_sub(guard.len());
        if removed > 0 {
            write_json_atomic(&self.path, &guard)?;
        }
        Ok(removed)
    }

    /// Build a compact memory block for system prompt injection (relevant + recent, capped).
    pub fn prompt_block(&self, user_prompt: &str, max_entries: usize) -> Option<String> {
        if max_entries == 0 {
            return None;
        }
        let mut selected: Vec<MemoryEntry> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for item in self.recall(user_prompt, max_entries) {
            if seen.insert(item.id.clone()) {
                selected.push(item);
            }
        }
        if selected.len() < max_entries {
            for item in self.list() {
                if selected.len() >= max_entries {
                    break;
                }
                if seen.insert(item.id.clone()) {
                    selected.push(item);
                }
            }
        }
        if selected.is_empty() {
            return None;
        }

        let mut out = String::from("Durable memories about the user and this setup:
");
        let mut total_chars = out.len();
        for m in selected {
            let line = format!("- [{}] {}
", m.category, m.content);
            if total_chars + line.len() > 1400 {
                break;
            }
            out.push_str(&line);
            total_chars += line.len();
        }
        Some(out.trim_end().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("barycenter_mem_test_{}_{}", name, Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn remember_dedupes_searches_forgets_and_persists() {
        let dir = temp_dir("crud");
        let store = MemoryStore::new(dir.clone());
        assert!(store.list().is_empty());

        let m1 = store.remember("preference", "The user prefers concise answers").unwrap();
        let m2 = store.remember("project", "Barycenter runs natively in Rust with Tauri v2").unwrap();
        // Deduplication (case & whitespace insensitive)
        let m1_dup = store.remember("system", "  the user prefers   concise answers ").unwrap();
        assert_eq!(m1.id, m1_dup.id);
        assert_eq!(m1_dup.category, "system");
        assert_eq!(store.list().len(), 2);

        // Recall by keyword
        let hits = store.recall("Rust Tauri", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, m2.id);

        // Prompt block formatting
        let block = store.prompt_block("Tell me about Rust", 4).unwrap();
        assert!(block.contains("Durable memories"));
        assert!(block.contains("[project] Barycenter runs natively in Rust"));

        // Persistence across reload
        let reloaded = MemoryStore::new(dir.clone());
        assert_eq!(reloaded.list().len(), 2);

        // Forget by query and by id
        assert_eq!(reloaded.forget("concise answers").unwrap(), 1);
        assert_eq!(reloaded.list().len(), 1);
        assert!(reloaded.delete_by_id(&m2.id).unwrap());
        assert!(reloaded.list().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_char_limit_and_evicts_oldest_beyond_entry_cap() {
        let dir = temp_dir("caps");
        let store = MemoryStore::new(dir.clone());

        // Per-entry truncation (char-safe).
        let long = "e".repeat(MAX_MEMORY_CHARS + 250);
        let m = store.remember("fact", &long).unwrap();
        assert_eq!(m.content.chars().count(), MAX_MEMORY_CHARS);
        let exact = "x".repeat(MAX_MEMORY_CHARS);
        let m2 = store.remember("fact", &exact).unwrap();
        assert_eq!(m2.content, exact);
        assert!(store.delete_by_id(&m.id).unwrap());
        assert!(store.delete_by_id(&m2.id).unwrap());

        // Fill exactly to the cap.
        for i in 0..MAX_MEMORY_ENTRIES {
            store.remember("fact", &format!("memory number {}", i)).unwrap();
        }
        assert_eq!(store.list().len(), MAX_MEMORY_ENTRIES);

        // One more new entry evicts the oldest one ("memory number 0").
        std::thread::sleep(std::time::Duration::from_millis(5));
        store.remember("fact", "the newest memory").unwrap();
        let items = store.list();
        assert_eq!(items.len(), MAX_MEMORY_ENTRIES);
        assert!(items.iter().any(|e| e.content == "the newest memory"));
        assert!(!items.iter().any(|e| e.content == "memory number 0"));
        assert!(items.iter().any(|e| e.content == "memory number 1"));

        // Dedupe updates do not grow the store.
        store.remember("system", "the newest memory").unwrap();
        assert_eq!(store.list().len(), MAX_MEMORY_ENTRIES);

        // Compact JSON on disk (no pretty-print indentation).
        let raw = std::fs::read_to_string(dir.join("memory.json")).unwrap();
        assert!(!raw.contains('\n'));

        // Oversized legacy file is pruned on load (oldest legacy extras dropped).
        let mut legacy: Vec<MemoryEntry> = items.clone();
        for i in 0..25 {
            legacy.push(MemoryEntry {
                id: Uuid::new_v4().to_string(),
                category: "fact".into(),
                content: format!("legacy extra {}", i),
                created_at: "2000-01-01T00:00:00+00:00".into(),
                updated_at: "2000-01-01T00:00:00+00:00".into(),
            });
        }
        std::fs::write(dir.join("memory.json"), serde_json::to_string(&legacy).unwrap()).unwrap();
        let reloaded = MemoryStore::new(dir.clone());
        let after = reloaded.list();
        assert_eq!(after.len(), MAX_MEMORY_ENTRIES);
        assert!(!after.iter().any(|e| e.content.starts_with("legacy extra")));
        let raw = std::fs::read_to_string(dir.join("memory.json")).unwrap();
        let on_disk: Vec<MemoryEntry> = serde_json::from_str(&raw).unwrap();
        assert_eq!(on_disk.len(), MAX_MEMORY_ENTRIES);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
