use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Hard storage caps so the skills library stays tiny on disk.
pub const MAX_SKILLS: usize = 100;
pub const MAX_SKILL_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub triggers: Vec<String>,
    pub filename: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDetail {
    pub name: String,
    pub description: String,
    pub triggers: Vec<String>,
    pub filename: String,
    pub body: String,
    pub raw: String,
}

pub fn skills_dir(data_dir: &Path) -> PathBuf {
    let dir = data_dir.join("skills");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn sanitize_slug(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch == ' ') && !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "untitled-skill".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

pub fn parse_skill_markdown(filename: &str, raw: &str) -> SkillDetail {
    let default_name = filename.trim_end_matches(".md").to_string();
    let mut name = default_name.clone();
    let mut description = String::new();
    let mut triggers: Vec<String> = Vec::new();
    let normalized = raw.replace("\r\n", "\n");
    let mut body = normalized.clone();

    if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end_idx) = rest.find("\n---") {
            let fm = &rest[..end_idx];
            let after = &rest[end_idx + 4..];
            body = after.trim_start_matches(['\n', '\r']).to_string();

            for line in fm.lines() {
                let l = line.trim();
                if let Some(v) = l.strip_prefix("name:") {
                    let val = v.trim().trim_matches(['"', '\'']);
                    if !val.is_empty() {
                        name = val.to_string();
                    }
                } else if let Some(v) = l.strip_prefix("description:") {
                    description = v.trim().trim_matches(['"', '\'']).to_string();
                } else if let Some(v) = l.strip_prefix("triggers:") {
                    let cleaned = v.trim().trim_start_matches('[').trim_end_matches(']');
                    triggers = cleaned
                        .split(',')
                        .map(|s| s.trim().trim_matches(['"', '\'']).to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            }
        }
    }

    if description.is_empty() {
        description = body
            .lines()
            .map(|l| l.trim().trim_start_matches('#').trim())
            .find(|l| !l.is_empty())
            .unwrap_or("Reusable Barycenter skill")
            .chars()
            .take(140)
            .collect();
    }

    SkillDetail {
        name,
        description,
        triggers,
        filename: filename.to_string(),
        body,
        raw: raw.to_string(),
    }
}

pub fn render_skill_markdown(name: &str, description: &str, triggers: &[String], body: &str) -> String {
    let trig_line = triggers
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "---\nname: {}\ndescription: {}\ntriggers: [{}]\n---\n\n{}\n",
        name.trim(),
        description.trim(),
        trig_line,
        body.trim()
    )
}

pub fn ensure_starter_skills(data_dir: &Path) {
    let dir = skills_dir(data_dir);
    let has_any = std::fs::read_dir(&dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
        })
        .unwrap_or(false);
    if has_any {
        return;
    }

    let starters: [(&str, &str); 3] = [
        (
            "daily-brief.md",
            r#"---
name: daily-brief
description: Daily briefing covering local services, optional Home Assistant status, and remembered priorities
triggers: [morning brief, daily brief, start my day]
---

# Daily Brief

When the user asks for a daily brief:
1. Call `fleet_status` to check the desktop host, the active model provider, and any optional integrations.
2. If Home Assistant is configured, call `ha_status` and summarize notable home states.
3. Call `memory_recall` with query `project` or `preference` to surface active priorities.
4. Deliver a crisp, scannable 4-6 bullet briefing with status indicators and any action items.
"#,
        ),
        (
            "workspace-audit.md",
            r#"---
name: workspace-audit
description: Inspect a local project directory, git status, and recent workspace notes
triggers: [workspace audit, check the repo, project status]
---

# Workspace Audit

1. Ask for or reuse the current project directory.
2. Call `list_dir` and `search_files` for the files that matter to the question.
3. Summarize git status if the folder is a repository.
4. Keep the report short: what changed, what looks unfinished, and the next useful step.
"#,
        ),
        (
            "smart-home-helper.md",
            r#"---
name: smart-home-helper
description: Inspect Home Assistant entities and safely control lights, switches, climate, and scenes
triggers: [lights, thermostat, home assistant, turn on, turn off]
---

# Smart Home Helper

1. If Home Assistant is not configured, say so and stop.
2. Before toggling a device, call `ha_list_entities` (filtering by domain like `light`, `switch`, or `climate`) to verify the exact `entity_id` and current state.
3. Never guess an `entity_id`.
4. Call `ha_call_service` with the exact `domain`, `service`, and `entity_id` (this will prompt the user for quick confirmation).
5. Confirm the resulting action concisely.
"#,
        ),
    ];

    for (fname, content) in starters {
        let _ = std::fs::write(dir.join(fname), content);
    }
}

/// Count ".md" files in the skills directory without reading their contents.
pub fn count_skill_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    e.path().is_file()
                        && e.path().extension().and_then(|s| s.to_str()) == Some("md")
                })
                .count()
        })
        .unwrap_or(0)
}

pub fn list_skills(data_dir: &Path) -> Vec<SkillSummary> {
    let dir = skills_dir(data_dir);
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(raw) = std::fs::read_to_string(&path) {
                let d = parse_skill_markdown(fname, &raw);
                out.push(SkillSummary {
                    name: d.name,
                    description: d.description,
                    triggers: d.triggers,
                    filename: d.filename,
                });
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

pub fn get_skill(data_dir: &Path, name_or_file: &str) -> Result<SkillDetail, String> {
    let dir = skills_dir(data_dir);
    let q = name_or_file.trim().to_lowercase();
    if q.is_empty() {
        return Err("Skill name is required.".to_string());
    }
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(raw) = std::fs::read_to_string(&path) {
                let d = parse_skill_markdown(fname, &raw);
                if d.name.to_lowercase() == q
                    || d.filename.to_lowercase() == q
                    || d.filename.trim_end_matches(".md").to_lowercase() == q
                {
                    return Ok(d);
                }
            }
        }
    }
    Err(format!("Skill '{}' not found.", name_or_file))
}

pub fn save_skill(
    data_dir: &Path,
    name: &str,
    description: &str,
    triggers: Vec<String>,
    body: &str,
) -> Result<SkillDetail, String> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Skill name cannot be empty.".to_string());
    }
    let dir = skills_dir(data_dir);
    let filename = format!("{}.md", sanitize_slug(clean_name));
    let raw = render_skill_markdown(clean_name, description, &triggers, body);
    if raw.len() > MAX_SKILL_BYTES {
        return Err(format!(
            "Skill is too large ({} bytes). Each skill must be at most {} KB; please shorten it.",
            raw.len(),
            MAX_SKILL_BYTES / 1024
        ));
    }
    let path = dir.join(&filename);
    if !path.exists() && count_skill_files(&dir) >= MAX_SKILLS {
        return Err(format!(
            "Skills library is full ({} skills max). Please delete an unused skill first.",
            MAX_SKILLS
        ));
    }
    std::fs::write(&path, &raw).map_err(|e| e.to_string())?;
    Ok(parse_skill_markdown(&filename, &raw))
}

pub fn delete_skill(data_dir: &Path, name_or_file: &str) -> Result<bool, String> {
    let dir = skills_dir(data_dir);
    let detail = get_skill(data_dir, name_or_file)?;
    let path = dir.join(&detail.filename);
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(false)
}

pub fn catalog_prompt_block(data_dir: &Path) -> Option<String> {
    let skills = list_skills(data_dir);
    if skills.is_empty() {
        return None;
    }
    let mut out = String::from("Available reusable skills (call load_skill to read full instructions):
");
    for s in skills.into_iter().take(20) {
        out.push_str(&format!("- {}: {}
", s.name, s.description));
    }
    Some(out.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("barycenter_skills_test_{}_{}", name, Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn parses_frontmatter_and_manages_skills() {
        let dir = temp_dir("crud");
        ensure_starter_skills(&dir);
        let initial = list_skills(&dir);
        assert_eq!(initial.len(), 3);

        let saved = save_skill(
            &dir,
            "Deploy Check",
            "Verify release builds cleanly",
            vec!["deploy".into(), "release".into()],
            "# Steps\n1. Run cargo test.",
        )
        .unwrap();
        assert_eq!(saved.filename, "deploy-check.md");
        assert_eq!(saved.triggers.len(), 2);

        let fetched = get_skill(&dir, "Deploy Check").unwrap();
        assert_eq!(fetched.description, "Verify release builds cleanly");
        assert!(fetched.body.contains("Run cargo test."));

        let catalog = catalog_prompt_block(&dir).unwrap();
        assert!(catalog.contains("Deploy Check: Verify release builds cleanly"));

        assert!(delete_skill(&dir, "deploy-check").unwrap());
        assert_eq!(list_skills(&dir).len(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_skills_larger_than_16kb() {
        let dir = temp_dir("sizecap");
        ensure_starter_skills(&dir);
        let big_body = "a".repeat(MAX_SKILL_BYTES);
        let err = save_skill(&dir, "Huge Skill", "too big", vec![], &big_body).unwrap_err();
        assert!(err.contains("too large"), "{}", err);
        assert!(!skills_dir(&dir).join("huge-skill.md").exists());

        // A skill just under the cap is accepted.
        let ok_body = "b".repeat(MAX_SKILL_BYTES - 200);
        save_skill(&dir, "Big Enough", "fits", vec![], &ok_body).unwrap();
        let size = std::fs::metadata(skills_dir(&dir).join("big-enough.md")).unwrap().len();
        assert!(size <= MAX_SKILL_BYTES as u64);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_new_skills_beyond_100_but_allows_updates() {
        let dir = temp_dir("countcap");
        ensure_starter_skills(&dir);
        let mut n = list_skills(&dir).len();
        while n < MAX_SKILLS {
            save_skill(&dir, &format!("Skill {}", n), "filler", vec![], "body").unwrap();
            n += 1;
        }
        assert_eq!(count_skill_files(&skills_dir(&dir)), MAX_SKILLS);

        let err = save_skill(&dir, "One Too Many", "overflow", vec![], "body").unwrap_err();
        assert!(err.contains("delete an unused skill"), "{}", err);
        assert_eq!(count_skill_files(&skills_dir(&dir)), MAX_SKILLS);

        // Updating an existing skill at the cap is still allowed.
        let updated = save_skill(&dir, "Skill 5", "updated description", vec![], "new body").unwrap();
        assert_eq!(updated.description, "updated description");
        assert_eq!(count_skill_files(&skills_dir(&dir)), MAX_SKILLS);

        // After deleting one, a new skill can be added again.
        assert!(delete_skill(&dir, "skill-5").unwrap());
        save_skill(&dir, "One Too Many", "now fits", vec![], "body").unwrap();
        assert_eq!(count_skill_files(&skills_dir(&dir)), MAX_SKILLS);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
