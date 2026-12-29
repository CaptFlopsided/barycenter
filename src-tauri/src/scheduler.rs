use crate::AppState;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

/// Hard storage caps so scheduled jobs stay tiny on disk.
pub const MAX_JOBS: usize = 50;
pub const MAX_JOB_PROMPT_CHARS: usize = 2000;
pub const MAX_JOB_NAME_CHARS: usize = 120;
pub const MAX_JOB_OUTPUT_CHARS: usize = 1600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledJob {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub interval_minutes: u64,
    pub enabled: bool,
    #[serde(default)]
    pub last_run: Option<String>,
    #[serde(default)]
    pub last_status: Option<String>,
    #[serde(default)]
    pub last_output: Option<String>,
    #[serde(default)]
    pub next_run: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveJobInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub prompt: String,
    pub interval_minutes: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

pub struct SchedulerStore {
    path: PathBuf,
    jobs: Mutex<Vec<ScheduledJob>>,
}

fn write_jobs_atomic(path: &Path, jobs: &[ScheduledJob]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string(jobs).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, &json).map_err(|e| e.to_string())?;
    if std::fs::rename(&tmp, path).is_err() {
        std::fs::write(path, &json).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

pub fn compute_next_run(from: DateTime<Utc>, interval_minutes: u64) -> String {
    let mins = interval_minutes.max(1) as i64;
    (from + Duration::minutes(mins)).to_rfc3339()
}

pub fn is_job_due(job: &ScheduledJob, now: DateTime<Utc>) -> bool {
    if !job.enabled {
        return false;
    }
    match &job.next_run {
        Some(nr) => DateTime::parse_from_rfc3339(nr)
            .map(|dt| dt.with_timezone(&Utc) <= now)
            .unwrap_or(true),
        None => true,
    }
}

impl SchedulerStore {
    pub fn new(data_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        let path = data_dir.join("jobs.json");
        let jobs = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<ScheduledJob>>(&s).ok())
            .unwrap_or_default();
        let mut jobs: Vec<ScheduledJob> = jobs;
        let mut changed = false;
        for job in jobs.iter_mut() {
            if job.prompt.chars().count() > MAX_JOB_PROMPT_CHARS {
                job.prompt = job.prompt.chars().take(MAX_JOB_PROMPT_CHARS).collect();
                changed = true;
            }
            if let Some(out) = job.last_output.as_mut() {
                if out.chars().count() > MAX_JOB_OUTPUT_CHARS {
                    *out = out.chars().take(MAX_JOB_OUTPUT_CHARS).collect();
                    changed = true;
                }
            }
        }
        if changed || !path.exists() {
            let _ = write_jobs_atomic(&path, &jobs);
        }
        Self {
            path,
            jobs: Mutex::new(jobs),
        }
    }

    pub fn list(&self) -> Vec<ScheduledJob> {
        self.jobs.lock().unwrap().clone()
    }

    pub fn get(&self, id: &str) -> Option<ScheduledJob> {
        self.jobs.lock().unwrap().iter().find(|j| j.id == id).cloned()
    }

    pub fn save_job(&self, input: SaveJobInput) -> Result<ScheduledJob, String> {
        let name = input.name.trim();
        let prompt = input.prompt.trim();
        if name.is_empty() {
            return Err("Job name cannot be empty.".to_string());
        }
        if prompt.is_empty() {
            return Err("Job prompt cannot be empty.".to_string());
        }
        let prompt_chars = prompt.chars().count();
        if prompt_chars > MAX_JOB_PROMPT_CHARS {
            return Err(format!(
                "Job prompt is too long ({} characters). Please keep it to {} characters or fewer.",
                prompt_chars, MAX_JOB_PROMPT_CHARS
            ));
        }
        let name_owned: String = name.chars().take(MAX_JOB_NAME_CHARS).collect();
        let name = name_owned.trim();
        let interval = input.interval_minutes.max(1);
        let now = Utc::now();

        let mut guard = self.jobs.lock().unwrap();
        if let Some(ref existing_id) = input.id {
            if !existing_id.trim().is_empty() {
                if let Some(job) = guard.iter_mut().find(|j| j.id == existing_id.trim()) {
                    job.name = name.to_string();
                    job.prompt = prompt.to_string();
                    job.interval_minutes = interval;
                    job.enabled = input.enabled;
                    job.next_run = if input.enabled {
                        Some(compute_next_run(now, interval))
                    } else {
                        None
                    };
                    let updated = job.clone();
                    write_jobs_atomic(&self.path, &guard)?;
                    return Ok(updated);
                }
            }
        }

        let job = ScheduledJob {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            prompt: prompt.to_string(),
            interval_minutes: interval,
            enabled: input.enabled,
            last_run: None,
            last_status: None,
            last_output: None,
            next_run: if input.enabled {
                Some(compute_next_run(now, interval))
            } else {
                None
            },
        };
        if guard.len() >= MAX_JOBS {
            return Err(format!(
                "Scheduled jobs are full ({} jobs max). Please delete an unused job first.",
                MAX_JOBS
            ));
        }
        guard.push(job.clone());
        write_jobs_atomic(&self.path, &guard)?;
        Ok(job)
    }

    pub fn toggle_job(&self, id: &str, enabled: bool) -> Result<ScheduledJob, String> {
        let now = Utc::now();
        let mut guard = self.jobs.lock().unwrap();
        let job = guard
            .iter_mut()
            .find(|j| j.id == id)
            .ok_or_else(|| format!("Job '{}' not found.", id))?;
        job.enabled = enabled;
        job.next_run = if enabled {
            Some(compute_next_run(now, job.interval_minutes))
        } else {
            None
        };
        let updated = job.clone();
        write_jobs_atomic(&self.path, &guard)?;
        Ok(updated)
    }

    pub fn delete_job(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.jobs.lock().unwrap();
        let before = guard.len();
        guard.retain(|j| j.id != id);
        let removed = guard.len() < before;
        if removed {
            write_jobs_atomic(&self.path, &guard)?;
        }
        Ok(removed)
    }

    pub fn due_jobs(&self, now: DateTime<Utc>) -> Vec<ScheduledJob> {
        self.jobs
            .lock()
            .unwrap()
            .iter()
            .filter(|j| is_job_due(j, now))
            .cloned()
            .collect()
    }

    pub fn record_run(
        &self,
        id: &str,
        status: &str,
        output: &str,
        now: DateTime<Utc>,
    ) -> Option<ScheduledJob> {
        let mut guard = self.jobs.lock().unwrap();
        let job = guard.iter_mut().find(|j| j.id == id)?;
        job.last_run = Some(now.to_rfc3339());
        job.last_status = Some(status.to_string());
        // Overwritten in place on every run; run history is never appended.
        job.last_output = Some(output.chars().take(MAX_JOB_OUTPUT_CHARS).collect());
        if job.enabled {
            job.next_run = Some(compute_next_run(now, job.interval_minutes));
        }
        let updated = job.clone();
        let _ = write_jobs_atomic(&self.path, &guard);
        Some(updated)
    }
}

pub async fn execute_job(app: &AppHandle, job: ScheduledJob) -> Result<ScheduledJob, String> {
    let state = app.state::<AppState>();
    let outcome = crate::agent::run_background_agent(
        &state.llm,
        &state.memory,
        &crate::data_dir(),
        &job.prompt,
    )
    .await;

    let now = Utc::now();
    let (status, output) = match outcome {
        Ok(text) => ("ok", text),
        Err(err) => ("error", err),
    };

    let updated = state
        .scheduler
        .record_run(&job.id, status, &output, now)
        .unwrap_or(job);
    let _ = app.emit("job-completed", &updated);
    if status == "ok" {
        crate::laser_show::on_completion(app, crate::laser_show::Completion::JobSuccess, "scheduler");
    }
    crate::log_ui_diag(&format!(
        "SCHEDULER_JOB_DONE id={} name={} status={}",
        updated.id, updated.name, status
    ));
    Ok(updated)
}

pub fn start_scheduler(app: AppHandle) {
    crate::log_ui_diag("SCHEDULER_STARTED interval_sec=30");
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        // Skip the immediate first tick so startup stays completely snappy.
        interval.tick().await;
        loop {
            interval.tick().await;
            if crate::CHAT_BUSY.load(Ordering::SeqCst) {
                continue;
            }
            let due = {
                let state = app.state::<AppState>();
                state.scheduler.due_jobs(Utc::now())
            };
            for job in due {
                if crate::CHAT_BUSY.load(Ordering::SeqCst) {
                    break;
                }
                let _ = execute_job(&app, job).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("barycenter_sched_test_{}_{}", name, Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn saves_toggles_computes_due_and_persists_jobs() {
        let dir = temp_dir("crud");
        let store = SchedulerStore::new(dir.clone());
        assert!(store.list().is_empty());

        let job = store
            .save_job(SaveJobInput {
                id: None,
                name: "Fleet Pulse".into(),
                prompt: "Check fleet_status and summarize.".into(),
                interval_minutes: 30,
                enabled: true,
            })
            .unwrap();
        assert!(job.enabled);
        assert!(job.next_run.is_some());

        // Not due immediately, due 31 minutes later
        let now = Utc::now();
        assert!(store.due_jobs(now).is_empty());
        assert_eq!(store.due_jobs(now + Duration::minutes(31)).len(), 1);

        // Toggle off -> never due
        let disabled = store.toggle_job(&job.id, false).unwrap();
        assert!(!disabled.enabled);
        assert!(store.due_jobs(now + Duration::minutes(120)).is_empty());

        // Record run & persistence
        store.toggle_job(&job.id, true).unwrap();
        let ran = store.record_run(&job.id, "ok", "All 5 services HTTP 200", now).unwrap();
        assert_eq!(ran.last_status.as_deref(), Some("ok"));

        let reloaded = SchedulerStore::new(dir.clone());
        assert_eq!(reloaded.list().len(), 1);
        assert_eq!(reloaded.list()[0].last_output.as_deref(), Some("All 5 services HTTP 200"));

        assert!(reloaded.delete_job(&job.id).unwrap());
        assert!(reloaded.list().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn input(name: &str, prompt: &str) -> SaveJobInput {
        SaveJobInput {
            id: None,
            name: name.into(),
            prompt: prompt.into(),
            interval_minutes: 60,
            enabled: true,
        }
    }

    #[test]
    fn rejects_new_jobs_beyond_50_but_allows_updates() {
        let dir = temp_dir("jobcap");
        let store = SchedulerStore::new(dir.clone());
        let mut ids = Vec::new();
        for i in 0..MAX_JOBS {
            ids.push(store.save_job(input(&format!("Job {}", i), "do the thing")).unwrap().id);
        }
        assert_eq!(store.list().len(), MAX_JOBS);

        let err = store.save_job(input("One too many", "do the thing")).unwrap_err();
        assert!(err.contains("delete an unused job"), "{}", err);
        assert_eq!(store.list().len(), MAX_JOBS);

        // Updating an existing job at the cap is allowed.
        let mut upd = input("Job 0 renamed", "updated prompt");
        upd.id = Some(ids[0].clone());
        let updated = store.save_job(upd).unwrap();
        assert_eq!(updated.name, "Job 0 renamed");
        assert_eq!(store.list().len(), MAX_JOBS);

        // After deleting one, a new job fits again.
        assert!(store.delete_job(&ids[1]).unwrap());
        store.save_job(input("Replacement", "do the thing")).unwrap();
        assert_eq!(store.list().len(), MAX_JOBS);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_overlong_prompts_and_caps_last_output_in_place() {
        let dir = temp_dir("promptcap");
        let store = SchedulerStore::new(dir.clone());
        let ok_prompt = "p".repeat(MAX_JOB_PROMPT_CHARS);
        let job = store.save_job(input("Exact", &ok_prompt)).unwrap();
        assert_eq!(job.prompt.chars().count(), MAX_JOB_PROMPT_CHARS);

        let long_prompt = "p".repeat(MAX_JOB_PROMPT_CHARS + 1);
        let err = store.save_job(input("Too long", &long_prompt)).unwrap_err();
        assert!(err.contains("too long"), "{}", err);
        assert_eq!(store.list().len(), 1);

        // last_output is capped and overwritten, never appended.
        for run in 0..3 {
            let big = format!("run{}-", run) + &"o".repeat(5000);
            store.record_run(&job.id, "ok", &big, Utc::now()).unwrap();
        }
        let stored = store.get(&job.id).unwrap();
        let out = stored.last_output.unwrap();
        assert_eq!(out.chars().count(), MAX_JOB_OUTPUT_CHARS);
        assert!(out.starts_with("run2-"));

        // Compact JSON on disk.
        let raw = std::fs::read_to_string(dir.join("jobs.json")).unwrap();
        assert!(!raw.contains('\n'));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
