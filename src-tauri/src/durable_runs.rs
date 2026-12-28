use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Hard storage caps so durable run checkpoints remain small and bounded.
pub const MAX_RUNS: usize = 30;
pub const MAX_STEPS_PER_RUN: usize = 150;
pub const MAX_RUN_FILE_BYTES: usize = 32 * 1024;
pub const MAX_STEP_SUMMARY_CHARS: usize = 400;
pub const MAX_CONTEXT_SUMMARY_CHARS: usize = 1_600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Interrupted,
    Waiting,
    Completed,
    Failed,
    Dismissed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunStep {
    pub index: usize,
    pub tool: String,
    pub summary: String,
    pub status: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DurableRun {
    pub run_id: String,
    pub goal: String,
    pub status: RunStatus,
    #[serde(default)]
    pub steps: Vec<RunStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
    #[serde(default)]
    pub context_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn now_iso() -> String {
    Utc::now().to_rfc3339()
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

pub fn sanitize_run_id(id: &str) -> String {
    let cleaned: String = id
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    if cleaned.is_empty() {
        format!("run_{}", &Uuid::new_v4().simple().to_string()[..10])
    } else {
        cleaned
    }
}

pub fn runs_dir(data_dir: &Path) -> PathBuf {
    let dir = data_dir.join("runs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn run_path(data_dir: &Path, run_id: &str) -> PathBuf {
    runs_dir(data_dir).join(format!("{}.json", sanitize_run_id(run_id)))
}

fn write_run(data_dir: &Path, run: &mut DurableRun) -> Result<(), String> {
    run.goal = truncate_chars(run.goal.trim(), 500);
    run.context_summary = truncate_chars(run.context_summary.trim(), MAX_CONTEXT_SUMMARY_CHARS);
    if let Some(ref ns) = run.next_step {
        run.next_step = Some(truncate_chars(ns.trim(), 400));
    }
    if run.steps.len() > MAX_STEPS_PER_RUN {
        let drop = run.steps.len() - MAX_STEPS_PER_RUN;
        run.steps.drain(0..drop);
    }
    for s in &mut run.steps {
        s.summary = truncate_chars(&s.summary, MAX_STEP_SUMMARY_CHARS);
    }
    run.updated_at = now_iso();
    let json = serde_json::to_string_pretty(run).map_err(|e| e.to_string())?;
    if json.len() > MAX_RUN_FILE_BYTES {
        // Trim oldest steps until under cap
        while run.steps.len() > 4 {
            run.steps.remove(0);
            if let Ok(j) = serde_json::to_string_pretty(run) {
                if j.len() <= MAX_RUN_FILE_BYTES {
                    std::fs::write(run_path(data_dir, &run.run_id), j).map_err(|e| e.to_string())?;
                    prune_runs(data_dir);
                    return Ok(());
                }
            }
        }
        return Err("Durable run exceeds storage cap.".to_string());
    }
    std::fs::write(run_path(data_dir, &run.run_id), json).map_err(|e| e.to_string())?;
    prune_runs(data_dir);
    Ok(())
}

pub fn get_run(data_dir: &Path, run_id: &str) -> Result<DurableRun, String> {
    let raw = std::fs::read_to_string(run_path(data_dir, run_id))
        .map_err(|_| format!("Durable run '{}' not found.", run_id))?;
    serde_json::from_str(&raw).map_err(|e| format!("Corrupt durable run: {}", e))
}

pub fn list_runs(data_dir: &Path) -> Vec<DurableRun> {
    let Ok(entries) = std::fs::read_dir(runs_dir(data_dir)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&p) {
            if let Ok(r) = serde_json::from_str::<DurableRun>(&raw) {
                out.push(r);
            }
        }
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    out
}

pub fn list_recoverable_runs(data_dir: &Path) -> Vec<DurableRun> {
    list_runs(data_dir)
        .into_iter()
        .filter(|r| matches!(r.status, RunStatus::Interrupted | RunStatus::Waiting))
        .collect()
}

pub fn start_run(data_dir: &Path, goal: &str, provider: Option<String>) -> Result<DurableRun, String> {
    let now = now_iso();
    let mut run = DurableRun {
        run_id: format!("run_{}", &Uuid::new_v4().simple().to_string()[..10]),
        goal: truncate_chars(goal.trim(), 500),
        status: RunStatus::Running,
        steps: Vec::new(),
        next_step: Some("Executing initial step".to_string()),
        context_summary: String::new(),
        provider,
        created_at: now.clone(),
        updated_at: now,
    };
    write_run(data_dir, &mut run)?;
    Ok(run)
}

pub fn record_step(
    data_dir: &Path,
    run_id: &str,
    tool: &str,
    summary: &str,
    status: &str,
    next_step: Option<String>,
) -> Result<DurableRun, String> {
    let mut run = get_run(data_dir, run_id)?;
    let idx = run.steps.len() + 1;
    run.steps.push(RunStep {
        index: idx,
        tool: truncate_chars(tool, 64),
        summary: truncate_chars(summary, MAX_STEP_SUMMARY_CHARS),
        status: status.to_string(),
        timestamp: now_iso(),
    });
    if let Some(ns) = next_step {
        run.next_step = Some(ns);
    }
    // Keep a concise rolling context summary from recent steps
    let tail: Vec<String> = run
        .steps
        .iter()
        .rev()
        .take(5)
        .rev()
        .map(|s| format!("{}. [{} {}] {}", s.index, s.tool, s.status, s.summary))
        .collect();
    run.context_summary = truncate_chars(&tail.join("\n"), MAX_CONTEXT_SUMMARY_CHARS);
    write_run(data_dir, &mut run)?;
    Ok(run)
}

pub fn update_status(
    data_dir: &Path,
    run_id: &str,
    status: RunStatus,
    next_step: Option<String>,
    context_note: Option<String>,
) -> Result<DurableRun, String> {
    let mut run = get_run(data_dir, run_id)?;
    run.status = status;
    if next_step.is_some() {
        run.next_step = next_step;
    } else if matches!(status, RunStatus::Completed | RunStatus::Dismissed) {
        run.next_step = None;
    }
    if let Some(note) = context_note {
        run.context_summary = truncate_chars(&note, MAX_CONTEXT_SUMMARY_CHARS);
    }
    write_run(data_dir, &mut run)?;
    Ok(run)
}

/// On app startup, any run still marked `Running` was interrupted by a crash/restart.
/// Mark it `Interrupted` so the user can resume or dismiss it cleanly.
pub fn recover_interrupted_runs(data_dir: &Path) -> Vec<DurableRun> {
    let mut recovered = Vec::new();
    for mut run in list_runs(data_dir) {
        if run.status == RunStatus::Running {
            run.status = RunStatus::Interrupted;
            if run.next_step.is_none() {
                run.next_step = Some("Resume from last completed step".to_string());
            }
            if write_run(data_dir, &mut run).is_ok() {
                recovered.push(run);
            }
        }
    }
    recovered
}

pub fn build_resume_prompt(run: &DurableRun) -> String {
    let mut out = format!(
        "Resume interrupted durable run {} cleanly from where it left off.\nGoal: {}\n",
        run.run_id, run.goal
    );
    if !run.steps.is_empty() {
        out.push_str("Completed steps so far:\n");
        for s in &run.steps {
            out.push_str(&format!("- Step {} ({} — {}): {}\n", s.index, s.tool, s.status, s.summary));
        }
    }
    if let Some(ref ns) = run.next_step {
        out.push_str(&format!("Next step: {}\n", ns));
    }
    if !run.context_summary.is_empty() {
        out.push_str(&format!("Context summary:\n{}\n", run.context_summary));
    }
    out.push_str("Continue from the next needed step without redoing already-completed work.");
    out
}

pub fn dismiss_run(data_dir: &Path, run_id: &str) -> Result<DurableRun, String> {
    update_status(data_dir, run_id, RunStatus::Dismissed, None, None)
}

pub fn delete_run(data_dir: &Path, run_id: &str) -> Result<bool, String> {
    let path = run_path(data_dir, run_id);
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
        Ok(true)
    } else {
        Ok(false)
    }
}

pub fn prune_runs(data_dir: &Path) {
    let all = list_runs(data_dir);
    if all.len() <= MAX_RUNS {
        return;
    }
    // Prefer pruning finished/dismissed runs first, oldest first
    let mut removable: Vec<&DurableRun> = all
        .iter()
        .filter(|r| !matches!(r.status, RunStatus::Running | RunStatus::Interrupted | RunStatus::Waiting))
        .collect();
    removable.sort_by(|a, b| a.updated_at.cmp(&b.updated_at));
    let mut excess = all.len().saturating_sub(MAX_RUNS);
    for r in removable {
        if excess == 0 {
            break;
        }
        let _ = std::fs::remove_file(run_path(data_dir, &r.run_id));
        excess -= 1;
    }
    // If still above cap (e.g., >30 interrupted runs), drop oldest overall
    if excess > 0 {
        let mut rest = list_runs(data_dir);
        rest.sort_by(|a, b| a.updated_at.cmp(&b.updated_at));
        for r in rest.into_iter().take(excess) {
            let _ = std::fs::remove_file(run_path(data_dir, &r.run_id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("barycenter_runs_test_{}_{}", tag, Uuid::new_v4().simple()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn checkpoint_crash_recovery_and_resume_prompt() {
        let dir = temp_dir("recover");
        let run = start_run(&dir, "Audit local services and summarize", Some("ollama".into())).unwrap();
        assert_eq!(run.status, RunStatus::Running);

        let updated = record_step(
            &dir,
            &run.run_id,
            "fleet_status",
            "Checked Halo & LinuxServer",
            "done",
            Some("Summarize findings".into()),
        )
        .unwrap();
        assert_eq!(updated.steps.len(), 1);

        // Simulate app restart / crash recovery
        let recovered = recover_interrupted_runs(&dir);
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].run_id, run.run_id);
        assert_eq!(recovered[0].status, RunStatus::Interrupted);

        let prompt = build_resume_prompt(&recovered[0]);
        assert!(prompt.contains("Audit local services and summarize"));
        assert!(prompt.contains("fleet_status"));
        assert!(prompt.contains("Summarize findings"));

        // Dismiss clears it from recoverable list
        dismiss_run(&dir, &run.run_id).unwrap();
        assert!(list_recoverable_runs(&dir).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prunes_oldest_completed_runs_to_cap() {
        let dir = temp_dir("prune");
        for i in 0..(MAX_RUNS + 8) {
            let r = start_run(&dir, &format!("Goal {}", i), None).unwrap();
            update_status(&dir, &r.run_id, RunStatus::Completed, None, None).unwrap();
        }
        assert!(list_runs(&dir).len() <= MAX_RUNS);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
