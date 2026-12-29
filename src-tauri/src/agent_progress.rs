use crate::agent::{ToolCall, MAX_AGENT_STEPS};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const PROGRESS_MARKER: &str = "[Saved tool progress]";
pub const LEGACY_LIMIT: &str =
    "I reached the tool-step limit before finishing this request. Ask me to continue if you want me to keep going.";
const MAX_FAILURES: usize = 2;
const MAX_IDENTICAL_FAILURES: usize = 3;
// Success repeats are handled by observe_repeat (nudge, then pause).
const MAX_IDENTICAL_RESULTS: usize = usize::MAX;

fn short(s: &str, max: usize) -> String {
    let compact = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max {
        compact
    } else {
        let mut out: String = compact.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Avoid persisting obvious credentials from tool output into chat history.
pub fn redact(s: &str) -> String {
    static KEY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PAIR: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let key = KEY.get_or_init(|| {
        regex::Regex::new(r"(?s)-----BEGIN [^-]*PRIVATE KEY-----.*?(-----END [^-]*PRIVATE KEY-----|$)")
            .expect("valid private key regex")
    });
    let pair = PAIR.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)((?:password|passwd|secret|token|api[_-]?key|authorization)["']?\s*[:=]\s*["']?)(?:bearer\s+)?[^\s"',}]+"#,
        )
        .expect("valid secret regex")
    });
    let s = key.replace_all(s, "[REDACTED]");
    pair.replace_all(&s, "1[REDACTED]").into_owned()
}

fn call_key(tc: &ToolCall) -> String {
    let mut args = tc.args.clone();
    if tc.name == "run_shell" {
        if let Some(obj) = args.as_object_mut() {
            if let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) {
                let normalized = normalize_command(cmd);
                obj.insert("command".to_string(), serde_json::Value::String(normalized));
            }
        }
    }
    serde_json::json!([tc.name, args]).to_string()
}

/// Treat simple SSH quoting differences as the same command.
fn normalize_command(cmd: &str) -> String {
    let compact = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    if crate::tool_approvals::extract_ssh_target(&compact).is_some() {
        compact.replace('"', "")
    } else {
        compact
    }
}

pub fn result_failed(tc: &ToolCall, result: &Result<String, String>) -> bool {
    match result {
        Err(_) => true,
        Ok(out) if tc.name == "run_shell" => out.lines().any(|line| {
            let t = line.trim();
            t.starts_with("exit_code=")
                && (!t.starts_with("exit_code=Some(0) ") || t.contains("timed_out=true"))
        }),
        Ok(_) => false,
    }
}

fn normalized_error_signature(tc: &ToolCall, result: &Result<String, String>) -> String {
    let raw = match result {
        Err(e) => e.as_str(),
        Ok(out) => {
            if let Some((_, stderr)) = out.split_once("stderr:\n") {
                let s = stderr.trim();
                if !s.is_empty() { s } else { out.as_str() }
            } else {
                out.as_str()
            }
        }
    };
    let first_line = raw
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("error");
    format!("{}: {}", tc.name, short(&redact(first_line), 90))
}

#[derive(Default)]
pub struct LoopGuard {
    failures: HashMap<String, usize>,
    failure_outputs: HashMap<(String, String), usize>,
    results: HashMap<String, (String, usize)>,
    denied: std::collections::HashSet<String>,
    last_error_sig: Option<(String, usize)>,
    repeat_hist: Vec<RepeatObs>,
    nudged: std::collections::HashMap<String, usize>,
    repeat_fired_in_block: bool,
}

impl LoopGuard {
    pub fn blocked(&self, tc: &ToolCall) -> Option<String> {
        let key = call_key(tc);
        if self.denied.contains(&key) {
            return Some("I stopped because the same tool action was requested again after you denied it.".to_string());
        }
        let repeated_error = self
            .failure_outputs
            .iter()
            .any(|((call, _), count)| call == &key && *count >= MAX_IDENTICAL_FAILURES);
        if self.failures.get(&key).copied().unwrap_or(0) >= MAX_FAILURES || repeated_error {
            return Some(
                "I stopped because the same tool call failed repeatedly. The repeated call was not run again."
                    .to_string(),
            );
        }
        None
    }

    pub fn denied(&mut self, tc: &ToolCall) {
        self.denied.insert(call_key(tc));
    }

    /// Record a result and return a stop reason if the turn is looping.
    pub fn record(&mut self, tc: &ToolCall, result: &Result<String, String>) -> Option<String> {
        let key = call_key(tc);
        if result_failed(tc, result) {
            let sig = normalized_error_signature(tc, result);
            match &mut self.last_error_sig {
                Some((prev, n)) if prev == &sig => *n += 1,
                slot => *slot = Some((sig.clone(), 1)),
            }
            let count = self.failures.entry(key.clone()).or_insert(0);
            *count += 1;
            let consecutive = *count;
            let output = match result {
                Ok(out) | Err(out) => out.clone(),
            };
            let total = self.failure_outputs.entry((key, output)).or_insert(0);
            *total += 1;
            if consecutive >= MAX_FAILURES || *total >= MAX_IDENTICAL_FAILURES {
                let times = consecutive.max(*total);
                return Some(format!("same {} error {} times", short(&sig, 72), times));
            }
            return None;
        }
        // A successful call, such as an edit, allows another attempt at earlier failures.
        // Per-error totals remain for the whole turn to catch cycles that make no progress.
        self.failures.clear();
        self.last_error_sig = None;
        let out = result.as_ref().map(|s| s.as_str()).unwrap_or("");
        let entry = self.results.entry(key).or_insert_with(|| (out.to_string(), 0));
        if entry.0 == out {
            entry.1 += 1;
        } else {
            *entry = (out.to_string(), 1);
        }
        let _ = MAX_IDENTICAL_RESULTS;
        None
    }

    pub fn repeated(&self, tc: &ToolCall) -> bool {
        self.results
            .get(&call_key(tc))
            .is_some_and(|(_, count)| *count >= 2)
    }

    /// Returns (count, signature) when the most recent consecutive calls all failed the same way.
    pub fn repeated_failure_streak(&self) -> Option<(usize, &str)> {
        self.last_error_sig
            .as_ref()
            .filter(|(_, n)| *n >= 3)
            .map(|(sig, n)| (*n, sig.as_str()))
    }

    pub fn repeat_fired_in_block(&self) -> bool {
        self.repeat_fired_in_block
    }


    /// Detect successful (or any) calls that keep repeating with no new result.
    pub fn observe_repeat(&mut self, tc: &ToolCall, result: &Result<String, String>) -> RepeatAction {
        let (call_fp, probe, label) = call_fingerprint(tc);
        let out_fp = output_fingerprint(result);
        self.repeat_hist.push(RepeatObs {
            call_fp: call_fp.clone(),
            out_fp,
        });
        if self.repeat_hist.len() > 32 {
            let drop = self.repeat_hist.len() - 32;
            self.repeat_hist.drain(0..drop);
        }

        let window = self.repeat_hist.iter().rev().take(8);
        let in_window = window.filter(|o| o.call_fp == call_fp).count();
        let mut consecutive_same_out = 0usize;
        for obs in self.repeat_hist.iter().rev() {
            if obs.call_fp == call_fp && obs.out_fp == out_fp {
                consecutive_same_out += 1;
            } else {
                break;
            }
        }
        let window_need = if probe { 2 } else { 4 };
        let consec_need = if probe { 2 } else { 3 };
        let tripped = in_window >= window_need || consecutive_same_out >= consec_need;
        if !tripped {
            return RepeatAction::None;
        }

        let seen = in_window.max(consecutive_same_out);
        match self.nudged.get_mut(&call_fp) {
            None => {
                self.nudged.insert(call_fp, 0);
                self.repeat_fired_in_block = true;
                RepeatAction::Nudge(format!(
                    "You've run this {} times with the same result; change approach or finish and report.",
                    seen
                ))
            }
            Some(after) => {
                *after += 1;
                self.repeat_fired_in_block = true;
                if *after >= 2 {
                    let total = seen.max(*after + 1);
                    RepeatAction::Pause(format!(
                        "Paused: repeated the same {} {} times with no new result",
                        label, total
                    ))
                } else {
                    RepeatAction::None
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepeatAction {
    None,
    Nudge(String),
    Pause(String),
}

#[derive(Debug, Clone)]
struct RepeatObs {
    call_fp: String,
    out_fp: u64,
}

fn normalize_repeat_text(s: &str) -> String {
    static TS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ts = TS.get_or_init(|| {
        regex::Regex::new(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?")
            .expect("timestamp regex")
    });
    let stripped = ts.replace_all(s, " ");
    let mut out = String::new();
    let mut prev_space = false;
    for ch in stripped.chars() {
        if ch.is_ascii_digit() {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn hash_prefix(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let prefix: String = s.chars().take(480).collect();
    prefix.hash(&mut h);
    h.finish()
}

fn is_probe_call(tc: &ToolCall) -> bool {
    let blob = format!("{} {}", tc.name, tc.args).to_ascii_lowercase();
    blob.contains("xwininfo")
        || blob.contains("screenshot")
        || blob.contains("scrot")
        || blob.contains("import -window")
        || blob.contains("sleep ")
        || blob.contains("sleep\t")
        || (blob.contains("ps ") && (blob.contains("grep") || blob.contains("aux") || blob.contains("firefox")))
        || blob.contains("xdotool")
}

fn call_fingerprint(tc: &ToolCall) -> (String, bool, String) {
    let args = normalize_repeat_text(&tc.args.to_string());
    let probe = is_probe_call(tc);
    let label = if tc.name == "run_shell" {
        let cmd = tc.args.get("command").and_then(|v| v.as_str()).unwrap_or("");
        let short_cmd = short(cmd, 48);
        if short_cmd.to_ascii_lowercase().contains("xwininfo") {
            "xwininfo command".to_string()
        } else if probe {
            format!("probe {}", short(&short_cmd, 36))
        } else {
            format!("{} {}", tc.name, short(&short_cmd, 36))
        }
    } else {
        tc.name.clone()
    };
    (format!("{}|{}", tc.name, args), probe, label)
}

fn output_fingerprint(result: &Result<String, String>) -> u64 {
    let raw = match result {
        Ok(s) | Err(s) => s.as_str(),
    };
    hash_prefix(&normalize_repeat_text(raw))
}


pub const MAX_AUTO_CONTINUES: usize = 5;
pub const MAX_AUTO_CONTINUE_WALL_SECS: u64 = 2 * 60 * 60;
pub const AUTO_CONTINUE_PREF_KEY: &str = "auto_continue_long_tasks";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoContinueDecision {
    Continue,
    Pause(String),
}

/// Read the "Auto-continue long tasks" toggle from ui_prefs.json (default ON).
pub fn load_auto_continue_pref(data_dir: &std::path::Path) -> bool {
    std::fs::read(data_dir.join("ui_prefs.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get(AUTO_CONTINUE_PREF_KEY).and_then(|b| b.as_bool()))
        .unwrap_or(true)
}

/// Pure decision logic for auto-continuing when a tool-step block limit is reached.
pub fn decide_auto_continue(
    enabled: bool,
    auto_continues_used: usize,
    elapsed_secs: u64,
    loop_breaker_reason: Option<&str>,
    failure_streak: Option<(usize, &str)>,
) -> AutoContinueDecision {
    if let Some(reason) = loop_breaker_reason {
        let cleaned = reason.trim().trim_start_matches("Paused:").trim();
        return AutoContinueDecision::Pause(format!("Paused: {}", short(cleaned, 120)));
    }
    if let Some((count, label)) = failure_streak {
        if count >= 3 {
            return AutoContinueDecision::Pause(format!(
                "Paused: same {} error {} times",
                short(label, 80),
                count
            ));
        }
    }
    if !enabled {
        return AutoContinueDecision::Pause(
            "Paused: reached the tool-step limit (auto-continue is off).".to_string(),
        );
    }
    if auto_continues_used >= MAX_AUTO_CONTINUES {
        return AutoContinueDecision::Pause(format!(
            "Paused: reached hard cap of {} auto-continues.",
            MAX_AUTO_CONTINUES
        ));
    }
    if elapsed_secs >= MAX_AUTO_CONTINUE_WALL_SECS {
        return AutoContinueDecision::Pause(
            "Paused: reached the 2-hour wall-time limit.".to_string(),
        );
    }
    AutoContinueDecision::Continue
}

pub fn decide_auto_continue_with_repeat(
    enabled: bool,
    auto_continues_used: usize,
    elapsed_secs: u64,
    loop_breaker_reason: Option<&str>,
    failure_streak: Option<(usize, &str)>,
    repeat_fired_in_block: bool,
) -> AutoContinueDecision {
    let decision = decide_auto_continue(
        enabled,
        auto_continues_used,
        elapsed_secs,
        loop_breaker_reason,
        failure_streak,
    );
    if repeat_fired_in_block && decision == AutoContinueDecision::Continue {
        return AutoContinueDecision::Pause(
            "Paused: repeated the same action with no new result".to_string(),
        );
    }
    decision
}

/// Compact older intermediate messages from the current turn before starting an auto-continue block.
pub fn compact_for_auto_continue(
    messages: &mut Vec<serde_json::Value>,
    turn_messages_start: usize,
    progress: &Progress,
    block_num: usize,
) {
    let keep_recent = 4usize;
    if messages.len() <= turn_messages_start + keep_recent + 1 {
        return;
    }
    let cut_end = messages.len().saturating_sub(keep_recent);
    let checkpoint = serde_json::json!({
        "role": "user",
        "content": format!(
            "[Auto-continue checkpoint #{}]\n{}\n\nContinue from the next unfinished step without repeating already-completed actions.",
            block_num,
            progress.journal()
        )
    });
    messages.splice(turn_messages_start..cut_end, std::iter::once(checkpoint));
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedProgress {
    pub original_goal: String,
    pub journal: String,
}

pub const INVALID_TOOL_MESSAGE: &str =
    "I couldn't complete this request because the model produced an invalid tool call. That action was not run. Please try again.";

const CONTINUE_SUFFIX: &str = "Ask me to continue if you want me to keep going from here.";

pub fn strip_internal_progress(s: &str) -> String {
    match s.split_once(PROGRESS_MARKER) {
        Some((before, _)) => before.trim_end().to_string(),
        None => s.to_string(),
    }
}

pub fn copied_internal_failure(s: &str) -> bool {
    let t = s.trim_start();
    s.contains(PROGRESS_MARKER)
        || t.starts_with("I couldn't complete this request because the model produced an invalid tool call.")
        || t.starts_with("I couldn’t complete this request because the model produced an invalid tool call.")
}

pub fn migrate_legacy_reply(s: &str) -> (String, Option<SavedProgress>) {
    let saved = legacy_saved(s);
    let mut clean = strip_internal_progress(s);
    if clean.trim().is_empty() {
        clean = "The previous turn stopped before the task was finished.".to_string();
    }
    (clean, saved)
}

fn legacy_saved(s: &str) -> Option<SavedProgress> {
    let (_, rest) = s.split_once(PROGRESS_MARKER)?;
    let mut journal = rest.trim().to_string();
    while journal.ends_with(CONTINUE_SUFFIX) {
        journal.truncate(journal.len() - CONTINUE_SUFFIX.len());
        journal = journal.trim_end().to_string();
    }
    let goal = journal
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("Original request: "))
        .unwrap_or("")
        .trim()
        .to_string();
    Some(SavedProgress {
        original_goal: goal,
        journal,
    })
}

#[derive(Default, Debug)]
pub struct RecoveryState {
    consecutive: usize,
    total: usize,
    other_consecutive: usize,
}

pub const MAX_CONSECUTIVE_INVALID_RETRIES: usize = 4;
pub const MAX_TOTAL_RECOVERY_RETRIES: usize = 8;

impl RecoveryState {
    pub fn take(&mut self, invalid: bool) -> bool {
        if self.total >= MAX_TOTAL_RECOVERY_RETRIES {
            return false;
        }
        let allowed = if invalid {
            self.consecutive < MAX_CONSECUTIVE_INVALID_RETRIES
        } else {
            self.other_consecutive < 2
        };
        if !allowed {
            return false;
        }
        if invalid {
            self.consecutive += 1;
        } else {
            self.other_consecutive += 1;
        }
        self.total += 1;
        true
    }

    pub fn tool_executed(&mut self) {
        self.consecutive = 0;
        self.other_consecutive = 0;
    }

    pub fn consecutive(&self) -> usize {
        self.consecutive
    }

    pub fn total(&self) -> usize {
        self.total
    }
}

pub fn limit_reached_with(rounds: usize, calls: usize, max_tool_rounds: u32) -> bool {
    let Some(max_rounds) = crate::agent::effective_max_rounds(max_tool_rounds) else {
        return false;
    };
    let max_calls = crate::agent::effective_max_calls(max_tool_rounds).unwrap_or(usize::MAX);
    rounds >= max_rounds || calls >= max_calls
}

#[allow(dead_code)]
pub fn limit_reached(rounds: usize, calls: usize) -> bool {
    limit_reached_with(rounds, calls, MAX_AGENT_STEPS as u32)
}

#[derive(Default)]
pub struct Progress {
    pub original_goal: String,
    pub previous: Option<String>,
    entries: Vec<String>,
}

impl Progress {
    pub fn record(&mut self, tc: &ToolCall, status: &str, output: &str) {
        let action = match tc.name.as_str() {
            "run_shell" => format!(
                "run_shell: {}",
                tc.args.get("command").and_then(|v| v.as_str()).unwrap_or("")
            ),
            "write_file" => format!(
                "write_file: {}",
                tc.args.get("path").and_then(|v| v.as_str()).unwrap_or("")
            ),
            _ => format!("{}: {}", tc.name, tc.args),
        };
        self.entries.push(format!(
            "{}. [{}] {} => {}",
            self.entries.len() + 1,
            status,
            short(&redact(&action), 180),
            short(&redact(output), 260)
        ));
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.previous.is_none()
    }

    pub fn journal(&self) -> String {
        let mut out = format!("Original request: {}\n", short(&redact(&self.original_goal), 500));
        if let Some(prev) = &self.previous {
            out.push_str("Earlier progress:\n");
            out.push_str(&tail(prev, 1400));
            out.push('\n');
        }
        if !self.entries.is_empty() {
            // Distribute the available space across all recorded calls.
            let per_entry = (3400 / self.entries.len()).clamp(80, 460);
            for e in &self.entries {
                out.push_str("- ");
                out.push_str(&short(e, per_entry));
                out.push('\n');
            }
        }
        out.trim_end().to_string()
    }

    pub fn saved(&self) -> SavedProgress {
        SavedProgress {
            original_goal: short(&redact(&self.original_goal), 500),
            journal: self.journal(),
        }
    }

    pub fn finish(&self, reason: &str, summary: Option<&str>) -> String {
        let mut out = strip_internal_progress(reason);
        let summary = summary
            .map(strip_internal_progress)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !copied_internal_failure(s));
        if let Some(s) = summary {
            out.push_str("\n\n");
            out.push_str(&short_multiline(&redact(&s), 1600));
        } else if !self.entries.is_empty() {
            let done = self.entries.iter().filter(|e| {
                e.split_once(". ").is_some_and(|(_, rest)| rest.starts_with("[done]"))
            }).count();
            let failed = self.entries.len() - done;
            out.push_str(&format!(
                "\n\nIn this turn, {} tool action(s) completed and {} did not succeed.",
                done, failed
            ));
        }
        out.push_str("\n\nI've saved my progress. Ask me to continue when you want me to keep going.");
        out
    }
}

fn short_multiline(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn tail(s: &str, max: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(max)).collect()
}

pub fn is_continue(s: &str) -> bool {
    let n = s
        .trim()
        .trim_end_matches(['.', '!'])
        .trim()
        .to_lowercase();
    matches!(
        n.as_str(),
        "continue"
            | "please continue"
            | "continue please"
            | "keep going"
            | "go on"
            | "resume"
            | "carry on"
            | "continue from there"
            | "continue where you left off"
    )
}

pub fn is_interrupted_reply(s: &str) -> bool {
    s.contains(PROGRESS_MARKER) || s.trim() == LEGACY_LIMIT
}

pub fn is_continuation_request(s: &str) -> bool {
    if is_continue(s) {
        return true;
    }
    let n = s
        .trim()
        .trim_end_matches(['.', '!'])
        .trim()
        .to_lowercase();
    if matches!(
        n.as_str(),
        "try again"
            | "please try again"
            | "retry"
            | "continue working"
            | "continue the task"
            | "please keep going"
    ) {
        return true;
    }
    n.contains("invalid tool call")
        && n.contains("continue")
        && (n.contains("automatic") || n.contains("without me"))
}

fn msg_content(m: &serde_json::Value) -> String {
    m.get("content").and_then(|c| c.as_str()).unwrap_or("").to_string()
}

fn msg_role(m: &serde_json::Value) -> &str {
    m.get("role").and_then(|c| c.as_str()).unwrap_or("")
}

fn message_saved(m: &serde_json::Value) -> Option<SavedProgress> {
    if msg_role(m) != "assistant" {
        return None;
    }
    if let Some(v) = m.get("_saved_progress") {
        if let Ok(saved) = serde_json::from_value::<SavedProgress>(v.clone()) {
            return Some(saved);
        }
    }
    legacy_saved(&msg_content(m))
}

fn interrupted_message(m: &serde_json::Value) -> bool {
    if msg_role(m) != "assistant" {
        return false;
    }
    let c = msg_content(m);
    message_saved(m).is_some()
        || is_interrupted_reply(&c)
        || copied_internal_failure(&c)
        || c.trim() == "I couldn't get a usable reply from the model. Please try again."
        || c.trim() == "I couldn't complete this request because I didn't carry out the action I described. Please ask me to try again."
}

fn previous_turn_message(messages: &[serde_json::Value], idx: usize) -> Option<usize> {
    messages[..idx]
        .iter()
        .rposition(|m| matches!(msg_role(m), "user" | "assistant"))
}

fn diagnostic_question(s: &str) -> bool {
    let n = s.trim().to_lowercase();
    let question = n.ends_with('?') || n.starts_with("why") || n.starts_with("how do we");
    question
        && [
            "invalid",
            "tool call",
            "tool limit",
            "limited",
            "error",
            "stopped",
            "happening",
            "happened",
            "failed",
        ]
        .iter()
        .any(|w| n.contains(w))
}

/// Find the unfinished assistant turn preceding a continuation, allowing
/// short diagnostic questions about that failure in between.
fn unfinished_before(messages: &[serde_json::Value], mut idx: usize) -> Option<usize> {
    loop {
        let p = previous_turn_message(messages, idx)?;
        if msg_role(&messages[p]) != "assistant" {
            return None;
        }
        if interrupted_message(&messages[p]) {
            return Some(p);
        }
        let u = previous_turn_message(messages, p)?;
        if msg_role(&messages[u]) == "user" && diagnostic_question(&msg_content(&messages[u])) {
            idx = u;
            continue;
        }
        return None;
    }
}

fn valid_goal(goal: &str) -> bool {
    !goal.trim().is_empty() && !is_continuation_request(goal)
}

fn recover_goal(messages: &[serde_json::Value], prev: usize) -> (Option<String>, Option<SavedProgress>) {
    let mut goal = None;
    let mut saved = message_saved(&messages[prev]);
    if let Some(s) = &saved {
        if valid_goal(&s.original_goal) {
            return (Some(s.original_goal.clone()), saved);
        }
    }
    let mut idx = prev;
    while let Some(u) = messages[..idx]
        .iter()
        .rposition(|m| msg_role(m) == "user")
    {
        let user = msg_content(&messages[u]);
        if is_continuation_request(&user) {
            let Some(p) = unfinished_before(messages, u) else {
                break;
            };
            if let Some(s) = message_saved(&messages[p]) {
                if valid_goal(&s.original_goal) {
                    goal = Some(s.original_goal.clone());
                }
                if saved.is_none() {
                    saved = Some(s);
                }
            }
            if goal.is_some() {
                break;
            }
            idx = p;
            continue;
        }
        if diagnostic_question(&user) {
            if let Some(p) = previous_turn_message(messages, u) {
                if interrupted_message(&messages[p]) {
                    if let Some(s) = message_saved(&messages[p]) {
                        if valid_goal(&s.original_goal) {
                            goal = Some(s.original_goal.clone());
                        }
                        if saved.is_none() {
                            saved = Some(s);
                        }
                    }
                    if goal.is_some() {
                        break;
                    }
                    idx = p;
                    continue;
                }
            }
        }
        goal = Some(user);
        break;
    }
    (goal, saved)
}

/// Attach persisted progress to the model-bound history and remove legacy
/// internal dumps from assistant messages. Internal fields are consumed by
/// prepare_continuation before any request is sent to the model.
pub fn attach_session_progress(
    entries: &[crate::sessions::SessionEntry],
    messages: &mut [serde_json::Value],
) {
    let mut ei = entries.len();
    for mi in (0..messages.len()).rev() {
        let role = msg_role(&messages[mi]).to_string();
        if role != "user" && role != "assistant" {
            continue;
        }
        let content = msg_content(&messages[mi]);
        let found = entries[..ei].iter().rposition(|e| {
            e.role == role
                && (e.content == content
                    || (role == "assistant"
                        && e.content.contains(PROGRESS_MARKER)
                        && content.starts_with(&strip_internal_progress(&e.content))))
        });
        if let Some(i) = found {
            ei = i;
            if role == "assistant" {
                if let Some(saved) = &entries[i].saved_progress {
                    messages[mi]["_saved_progress"] =
                        serde_json::to_value(saved).unwrap_or(serde_json::Value::Null);
                }
            }
        }
    }

    // The in-memory conversation is shorter than the stored session.
    // Recover the original goal from the full active session when possible.
    let full: Vec<serde_json::Value> = entries
        .iter()
        .filter(|e| e.role == "user" || e.role == "assistant")
        .map(|e| {
            let mut m = serde_json::json!({"role": e.role, "content": e.content});
            if let Some(saved) = &e.saved_progress {
                m["_saved_progress"] =
                    serde_json::to_value(saved).unwrap_or(serde_json::Value::Null);
            }
            m
        })
        .collect();
    if let Some(last) = full.iter().rposition(|m| msg_role(m) == "user") {
        if is_continuation_request(&msg_content(&full[last])) {
            if let Some(prev) = unfinished_before(&full, last) {
                let (goal, saved) = recover_goal(&full, prev);
                if let Some(target) = messages.iter().rposition(|m| msg_role(m) == "user") {
                    if let Some(goal) = goal {
                        messages[target]["_recovered_goal"] = serde_json::Value::String(goal);
                    }
                    if let Some(saved) = saved {
                        messages[target]["_recovered_progress"] =
                            serde_json::to_value(saved).unwrap_or(serde_json::Value::Null);
                    }
                }
            }
        }
    }
}

/// Restore context when the user asks to continue an unfinished turn.
pub fn prepare_continuation(messages: &mut [serde_json::Value]) -> Progress {
    let mut progress = Progress::default();
    let last = messages.iter().rposition(|m| msg_role(m) == "user");
    let mut context: Option<SavedProgress> = None;

    if let Some(last) = last {
        progress.original_goal = msg_content(&messages[last]);
        if is_continuation_request(&progress.original_goal) {
            if let Some(prev) = unfinished_before(messages, last) {
                let (goal, saved) = recover_goal(messages, prev);
                let recovered_goal = messages[last]
                    .get("_recovered_goal")
                    .and_then(|v| v.as_str())
                    .filter(|g| valid_goal(g))
                    .map(str::to_string);
                let recovered_saved = messages[last]
                    .get("_recovered_progress")
                    .and_then(|v| serde_json::from_value::<SavedProgress>(v.clone()).ok());
                if let Some(g) = recovered_goal.or(goal) {
                    progress.original_goal = g;
                }
                let saved = saved.or(recovered_saved);
                let previous = saved
                    .as_ref()
                    .map(|s| s.journal.clone())
                    .unwrap_or_else(|| msg_content(&messages[prev]));
                let instruction = format!(
                    "{}\n\n[Internal continuation] Continue the original request: {}\nUse the saved progress from the previous turn. Do not repeat completed actions or reread information already obtained. Start with the next unfinished step.",
                    msg_content(&messages[last]),
                    progress.original_goal
                );
                messages[last]["content"] = serde_json::Value::String(instruction);
                progress.previous = Some(previous.clone());
                context = Some(SavedProgress {
                    original_goal: progress.original_goal.clone(),
                    journal: previous,
                });
            }
        }
        if context.is_none() {
            if let Some(prev) = previous_turn_message(messages, last) {
                context = message_saved(&messages[prev]);
            }
        }
    }

    for m in messages.iter_mut() {
        if msg_role(m) == "assistant" {
            let c = msg_content(m);
            if c.contains(PROGRESS_MARKER) || copied_internal_failure(&c) {
                let mut clean = strip_internal_progress(&c);
                if copied_internal_failure(&c) && clean.trim_start().starts_with("I couldn") {
                    clean = "The previous turn stopped before the task was finished.".to_string();
                }
                if clean.trim().is_empty() {
                    clean = "The previous turn stopped before the task was finished.".to_string();
                }
                m["content"] = serde_json::Value::String(clean);
            }
        }
        if let Some(obj) = m.as_object_mut() {
            obj.remove("_saved_progress");
            obj.remove("_recovered_goal");
            obj.remove("_recovered_progress");
        }
    }

    if let Some(saved) = context {
        let internal = format!(
            "[Internal continuation context. Never quote or reproduce this context in a reply.]\nOriginal request: {}\n{}\nIf the user wants to continue, perform the next unfinished step. The application automatically retries malformed tool calls.",
            redact(&saved.original_goal),
            redact(&saved.journal)
        );
        if let Some(system) = messages.first_mut().filter(|m| msg_role(m) == "system") {
            let base = msg_content(system);
            system["content"] = serde_json::Value::String(format!("{}\n\n{}", base, internal));
        } else if let Some(last) = last {
            let base = msg_content(&messages[last]);
            messages[last]["content"] =
                serde_json::Value::String(format!("{}\n\n{}", base, internal));
        }
    }
    progress
}

/// Keep long tool-using turns within a bounded context by shortening older results.
pub fn compact_old_results(messages: &mut [serde_json::Value], start: usize) {
    const BUDGET: usize = 48_000;
    let mut indices: Vec<usize> = (start..messages.len())
        .filter(|&i| {
            messages[i].get("role").and_then(|r| r.as_str()) == Some("user")
                && messages[i]
                    .get("content")
                    .and_then(|c| c.as_str())
                    .is_some_and(|c| c.starts_with("[Tool result:") || c.starts_with("[Tool error:"))
        })
        .collect();
    let mut total: usize = indices
        .iter()
        .map(|&i| messages[i]["content"].as_str().unwrap_or("").chars().count())
        .sum();
    let keep = indices.len().saturating_sub(4);
    indices.truncate(keep);
    for i in indices {
        if total <= BUDGET {
            break;
        }
        let old = messages[i]["content"].as_str().unwrap_or("").to_string();
        let len = old.chars().count();
        if len > 700 {
            let new = format!(
                "{}\n...[older tool result shortened]",
                old.chars().take(700).collect::<String>()
            );
            total = total.saturating_sub(len) + new.chars().count();
            messages[i]["content"] = serde_json::Value::String(new);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(cmd: &str) -> ToolCall {
        ToolCall {
            name: "run_shell".to_string(),
            args: serde_json::json!({"command":cmd}),
        }
    }

    #[test]
    fn step_limit_fits_durable_runs() {
        assert_eq!(MAX_AGENT_STEPS, 100);
        const { assert!(MAX_AGENT_STEPS < crate::durable_runs::MAX_STEPS_PER_RUN) };
        assert!(!limit_reached(6, 6));
        assert!(!limit_reached(99, 799));
        assert!(limit_reached(100, 100));
        assert!(limit_reached(3, 800));
    }

    #[test]
    fn configurable_tool_step_limits_and_unlimited_mode() {
        // Default 100 rounds / 800 calls (rounds * 8)
        assert!(!limit_reached_with(99, 799, 100));
        assert!(limit_reached_with(100, 50, 100));
        assert!(limit_reached_with(10, 800, 100));

        // Custom 50 rounds / 400 calls
        assert!(!limit_reached_with(49, 399, 50));
        assert!(limit_reached_with(50, 10, 50));
        assert!(limit_reached_with(10, 400, 50));

        // Unlimited (0) allows >100 rounds and >1000 calls, relying on LoopGuard
        assert!(!limit_reached_with(150, 300, 0));
        assert!(!limit_reached_with(500, 2000, 0));

        // LoopGuard still stops consecutive identical failures even in unlimited mode
        let mut guard = LoopGuard::default();
        let tc = ToolCall {
            name: "run_shell".to_string(),
            args: serde_json::json!({"command": "node validate.mjs"}),
        };
        let fail = Ok("exit_code=Some(1) timed_out=false\nstdout:\nmissing field\nstderr:".to_string());
        assert!(guard.record(&tc, &fail).is_none());
        assert!(guard.record(&tc, &fail).is_some());
    }

    #[test]
    fn repeated_failures_trip_breaker() {
        let mut g = LoopGuard::default();
        let a = call("ssh alex@services cat missing");
        let b = call("ssh alex@services ls");
        assert!(g.record(&a, &Err("failed".into())).is_none());
        assert!(g.record(&b, &Err("failed".into())).is_none());
        assert!(g.blocked(&a).is_none());
        let shell_error = Ok("exit_code=Some(1) timed_out=false\nstdout:\n\nstderr:\nmissing".to_string());
        assert!(g.record(&a, &shell_error).is_some());
        assert!(g.blocked(&call("ssh alex@services \"cat missing\"")).is_some());
    }

    fn validation_error(message: &str) -> Result<String, String> {
        Ok(format!(
            "exit_code=Some(1) timed_out=false\nstdout:\n\nstderr:\n{}",
            message
        ))
    }

    fn edit(i: usize) -> ToolCall {
        ToolCall {
            name: "ssh_write_file".to_string(),
            args: serde_json::json!({"path":"manifest.json","content":format!("revision {}", i)}),
        }
    }

    fn shell(cmd: &str) -> ToolCall {
        ToolCall {
            name: "run_shell".to_string(),
            args: serde_json::json!({"command": cmd}),
        }
    }

    #[test]
    fn success_loop_nudges_then_pauses() {
        let mut g = LoopGuard::default();
        let tc = shell("ssh services bash -c \"DISPLAY=:1 xwininfo -root -tree 2>&1 | grep Firefox\"");
        let ok = Ok("exit_code=Some(0) timed_out=false\nstdout:\n0x1200010 Firefox\nstderr:\n".to_string());
        // Probe threshold: nudge on the 2nd identical success.
        assert_eq!(g.observe_repeat(&tc, &ok), RepeatAction::None);
        match g.observe_repeat(&tc, &ok) {
            RepeatAction::Nudge(msg) => assert!(msg.contains("same result"), "{msg}"),
            other => panic!("expected nudge, got {:?}", other),
        }
        assert!(g.repeat_fired_in_block());
        assert_eq!(g.observe_repeat(&tc, &ok), RepeatAction::None);
        match g.observe_repeat(&tc, &ok) {
            RepeatAction::Pause(msg) => {
                assert!(msg.starts_with("Paused: repeated the same xwininfo command"), "{msg}");
                assert!(msg.contains("no new result"), "{msg}");
            }
            other => panic!("expected pause, got {:?}", other),
        }
    }

    #[test]
    fn non_probe_success_loop_nudges_at_three_then_pauses_after_two_more() {
        let mut g = LoopGuard::default();
        let tc = shell("cat /tmp/status.txt");
        let ok = Ok("exit_code=Some(0) timed_out=false\nstdout:\nready\nstderr:\n".to_string());
        assert_eq!(g.observe_repeat(&tc, &ok), RepeatAction::None);
        assert_eq!(g.observe_repeat(&tc, &ok), RepeatAction::None);
        match g.observe_repeat(&tc, &ok) {
            RepeatAction::Nudge(_) => {}
            other => panic!("expected nudge, got {:?}", other),
        }
        assert_eq!(g.observe_repeat(&tc, &ok), RepeatAction::None);
        match g.observe_repeat(&tc, &ok) {
            RepeatAction::Pause(msg) => assert!(msg.starts_with("Paused: repeated")),
            other => panic!("expected pause, got {:?}", other),
        }
    }

    #[test]
    fn auto_continue_blocked_after_repeat_detector_fires() {
        assert_eq!(
            decide_auto_continue_with_repeat(true, 0, 30, None, None, false),
            AutoContinueDecision::Continue
        );
        match decide_auto_continue_with_repeat(true, 0, 30, None, None, true) {
            AutoContinueDecision::Pause(msg) => assert!(msg.contains("no new result"), "{msg}"),
            other => panic!("expected pause, got {:?}", other),
        }
    }

    #[test]
    fn auto_continue_decision_logic_covers_continue_and_pause_cases() {
        assert_eq!(
            decide_auto_continue(true, 0, 120, None, None),
            AutoContinueDecision::Continue
        );
        assert_eq!(
            decide_auto_continue(true, MAX_AUTO_CONTINUES - 1, 3600, None, None),
            AutoContinueDecision::Continue
        );
        // Disabled in Settings
        match decide_auto_continue(false, 0, 60, None, None) {
            AutoContinueDecision::Pause(msg) => assert!(msg.contains("auto-continue is off")),
            other => panic!("expected Pause, got {:?}", other),
        }
        // Loop breaker tripped
        match decide_auto_continue(true, 0, 60, Some("same login error 4 times"), None) {
            AutoContinueDecision::Pause(msg) => assert!(msg.starts_with("Paused:")),
            other => panic!("expected Pause, got {:?}", other),
        }
        // Repeated identical failure streak
        match decide_auto_continue(true, 1, 120, None, Some((4, "login"))) {
            AutoContinueDecision::Pause(msg) => assert!(msg.contains("4 times")),
            other => panic!("expected Pause, got {:?}", other),
        }
        // Hard cap on auto-continues
        match decide_auto_continue(true, MAX_AUTO_CONTINUES, 300, None, None) {
            AutoContinueDecision::Pause(msg) => assert!(msg.contains("hard cap")),
            other => panic!("expected Pause, got {:?}", other),
        }
        // 2-hour wall-time cap
        match decide_auto_continue(true, 1, MAX_AUTO_CONTINUE_WALL_SECS, None, None) {
            AutoContinueDecision::Pause(msg) => assert!(msg.contains("2-hour")),
            other => panic!("expected Pause, got {:?}", other),
        }
    }

    #[test]
    fn compact_for_auto_continue_preserves_prefix_and_recent_messages() {
        let mut msgs = vec![
            serde_json::json!({"role":"system","content":"sys"}),
            serde_json::json!({"role":"user","content":"do long task"}),
        ];
        for i in 0..10 {
            msgs.push(serde_json::json!({"role":"assistant","content":format!("step {}", i)}));
            msgs.push(serde_json::json!({"role":"user","content":format!("[Tool result: read_file]\nchunk {}", i)}));
        }
        let mut prog = Progress { original_goal: "do long task".into(), ..Default::default() };
        prog.record(&call("echo hi"), "done", "ok");
        compact_for_auto_continue(&mut msgs, 2, &prog, 1);
        assert_eq!(msgs.len(), 2 + 1 + 4);
        assert!(msgs[2]["content"].as_str().unwrap().contains("[Auto-continue checkpoint #1]"));
    }

    #[test]
    fn edit_and_retest_with_changing_errors_does_not_trip_breaker() {
        let mut g = LoopGuard::default();
        let test = call("node validate.mjs test-packet-001");
        for (i, error) in [
            "file missing",
            "manifest missing packetId",
            "checksum mismatch",
        ]
        .iter()
        .enumerate()
        {
            assert!(g.record(&edit(i), &Ok("wrote manifest".into())).is_none());
            assert!(g.blocked(&test).is_none());
            assert!(g.record(&test, &validation_error(error)).is_none());
        }
        assert!(g.record(&edit(3), &Ok("wrote manifest".into())).is_none());
        assert!(g.blocked(&test).is_none());
        assert!(g
            .record(
                &test,
                &Ok("exit_code=Some(0) timed_out=false\nstdout:\nvalid\nstderr:\n".into())
            )
            .is_none());
        assert!(g.blocked(&test).is_none());
    }

    #[test]
    fn two_consecutive_identical_failures_trip_breaker() {
        let mut g = LoopGuard::default();
        let test = call("node validate.mjs test-packet-001");
        assert!(g.record(&edit(0), &Ok("wrote manifest".into())).is_none());
        assert!(g.record(&test, &validation_error("file missing")).is_none());
        assert!(g.blocked(&test).is_none());
        let stop = g.record(&test, &validation_error("file missing")).unwrap();
        assert!(stop.contains("file missing") && stop.contains("2 times"), "got: {}", stop);
        assert!(g.blocked(&test).is_some());
    }

    #[test]
    fn three_nonconsecutive_identical_errors_trip_breaker() {
        let mut g = LoopGuard::default();
        let test = call("node validate.mjs test-packet-001");
        for i in 0..2 {
            assert!(g.record(&test, &validation_error("file missing")).is_none());
            assert!(g.record(&edit(i), &Ok("wrote manifest".into())).is_none());
            assert!(g.blocked(&test).is_none());
        }
        let stop = g.record(&test, &validation_error("file missing")).unwrap();
        assert!(stop.contains("file missing") && stop.contains("3 times"), "got: {}", stop);
        assert!(g.blocked(&test).is_some());
        assert!(g.record(&edit(2), &Ok("wrote manifest".into())).is_none());
        assert!(g.blocked(&test).is_some());
    }

    #[test]
    fn successful_calls_do_not_clear_user_denials() {
        let mut g = LoopGuard::default();
        let a = edit(0);
        g.denied(&a);
        assert!(g.record(&edit(1), &Ok("wrote manifest".into())).is_none());
        assert_eq!(
            g.blocked(&a).as_deref(),
            Some("I stopped because the same tool action was requested again after you denied it.")
        );
    }

    #[test]
    fn repeated_identical_results_trip_breaker_but_changes_do_not() {
        let mut g = LoopGuard::default();
        let a = call("ssh alex@services whoami");
        let ok = Ok("exit_code=Some(0) timed_out=false\nstdout:\nalex\nstderr:\n".to_string());
        assert!(g.record(&a, &ok).is_none());
        assert!(g.record(&a, &ok).is_none());
        assert!(g.repeated(&a));
        // Identical successes are no longer an immediate stop; observe_repeat nudges, then pauses.
        assert!(g.record(&a, &ok).is_none());
        assert_eq!(g.observe_repeat(&a, &ok), RepeatAction::None);
        assert_eq!(g.observe_repeat(&a, &ok), RepeatAction::None);
        match g.observe_repeat(&a, &ok) {
            RepeatAction::Nudge(_) => {}
            other => panic!("expected nudge, got {:?}", other),
        }

        let mut g = LoopGuard::default();
        for i in 0..5 {
            assert!(g.record(&a, &Ok(format!("changed {}", i))).is_none());
        }
    }

    #[test]
    fn continuation_preserves_original_goal_and_progress() {
        let mut p = Progress {
            original_goal: "Go ahead on step 1".to_string(),
            ..Default::default()
        };
        p.record(&call("ssh alex@services whoami"), "done", "alex");
        let reply = p.finish("I reached the tool-step limit.", Some("Found the worker directory."));
        let mut messages = vec![
            serde_json::json!({"role":"system","content":"system"}),
            serde_json::json!({"role":"user","content":"Go ahead on step 1"}),
            serde_json::json!({"role":"assistant","content":reply,"_saved_progress":p.saved()}),
            serde_json::json!({"role":"user","content":"continue"}),
        ];
        let restored = prepare_continuation(&mut messages);
        assert_eq!(restored.original_goal, "Go ahead on step 1");
        assert!(restored.previous.as_ref().unwrap().contains("ssh alex@services whoami"));
        assert!(messages[3]["content"].as_str().unwrap().contains("Do not repeat completed actions"));

        let second = restored.finish("I reached the tool-step limit.", None);
        assert!(!second.contains("whoami"));
        assert!(!second.contains(PROGRESS_MARKER));
        assert!(restored.saved().journal.contains("whoami"));
        assert!(second.chars().count() < 8000);

        let mut unrelated = vec![
            serde_json::json!({"role":"assistant","content":reply,"_saved_progress":p.saved()}),
            serde_json::json!({"role":"user","content":"What time is it?"}),
        ];
        assert!(prepare_continuation(&mut unrelated).previous.is_none());
    }

    #[test]
    fn legacy_continuation_recovers_original_request() {
        let mut messages = vec![
            serde_json::json!({"role":"user","content":"Go ahead on step 1"}),
            serde_json::json!({"role":"assistant","content":LEGACY_LIMIT}),
            serde_json::json!({"role":"user","content":"continue"}),
            serde_json::json!({"role":"assistant","content":LEGACY_LIMIT}),
            serde_json::json!({"role":"user","content":"continue"}),
        ];
        let p = prepare_continuation(&mut messages);
        assert_eq!(p.original_goal, "Go ahead on step 1");
    }

    #[test]
    fn saved_progress_redacts_credentials() {
        let mut p = Progress::default();
        p.record(&call("check"), "done", "password=hunter2 token=abc123");
        let j = p.journal();
        assert!(!j.contains("hunter2"));
        assert!(!j.contains("abc123"));
    }

    #[test]
    fn hidden_progress_survives_session_reload_and_chained_continuations() {
        let dir = std::env::temp_dir().join(format!("barycenter-progress-{}", uuid::Uuid::new_v4()));
        let mut store = crate::sessions::SessionStore::load_or_init(dir.clone());
        store.append_message("user", "Go ahead on step 1").unwrap();

        let mut p = Progress {
            original_goal: "Go ahead on step 1".to_string(),
            ..Default::default()
        };
        p.record(&call("ssh alex@services whoami"), "done", "alex");
        let reply = p.finish("I reached the tool-step limit.", Some("Checked the remote user."));
        assert!(!reply.contains(PROGRESS_MARKER));
        assert!(!reply.contains("Original request:"));
        assert!(!reply.contains("ssh alex@services whoami"));
        assert!(reply.contains("Checked the remote user."));

        store
            .append_message_with_progress("assistant", &reply, Some(p.saved()))
            .unwrap();
        store.append_message("user", "continue").unwrap();
        drop(store);

        let mut store = crate::sessions::SessionStore::load_or_init(dir.clone());
        let entries = store.active_messages();
        let mut messages = vec![serde_json::json!({"role":"system","content":"system"})];
        for e in &entries {
            messages.push(serde_json::json!({"role":e.role,"content":e.content}));
        }
        attach_session_progress(&entries, &mut messages);
        let restored = prepare_continuation(&mut messages);
        assert_eq!(restored.original_goal, "Go ahead on step 1");
        assert!(restored.previous.as_ref().unwrap().contains("ssh alex@services whoami"));
        assert!(messages[0]["content"].as_str().unwrap().contains("ssh alex@services whoami"));
        assert!(messages.iter().all(|m| m.get("_saved_progress").is_none()
            && m.get("_recovered_goal").is_none()
            && m.get("_recovered_progress").is_none()));
        assert!(store.state_view().entries.iter().all(|e| e.saved_progress.is_none()));

        let second = restored.finish(INVALID_TOOL_MESSAGE, None);
        assert!(!second.contains(PROGRESS_MARKER));
        store
            .append_message_with_progress("assistant", &second, Some(restored.saved()))
            .unwrap();
        store
            .append_message(
                "user",
                "If you run into an invalid tool call please continue without me stepping in. This should be automatic for you. Only report to me once it is finished or you run into another issue",
            )
            .unwrap();
        let entries = store.active_messages();
        let mut messages = vec![serde_json::json!({"role":"system","content":"system"})];
        for e in &entries {
            messages.push(serde_json::json!({"role":e.role,"content":e.content}));
        }
        attach_session_progress(&entries, &mut messages);
        let third = prepare_continuation(&mut messages);
        assert_eq!(third.original_goal, "Go ahead on step 1");
        assert!(third.saved().journal.contains("ssh alex@services whoami"));
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_continue_goal_is_replaced_by_actual_original_task() {
        let mut messages = vec![
            serde_json::json!({"role":"system","content":"system"}),
            serde_json::json!({"role":"user","content":"Go ahead on step 1"}),
            serde_json::json!({"role":"assistant","content":INVALID_TOOL_MESSAGE}),
            serde_json::json!({"role":"user","content":"Is it because you are already limited on tool calls?"}),
            serde_json::json!({"role":"assistant","content":"No, the tool call was malformed."}),
            serde_json::json!({"role":"user","content":"continue"}),
            serde_json::json!({"role":"assistant","content":"Stopped.\n\n[Saved tool progress]\nOriginal request: continue\n- 1. [done] write_file: validate.mjs => Wrote 2011 bytes cleanly."}),
            serde_json::json!({"role":"user","content":"continue"}),
        ];
        let p = prepare_continuation(&mut messages);
        assert_eq!(p.original_goal, "Go ahead on step 1");
        assert!(p.previous.as_ref().unwrap().contains("validate.mjs"));
        for m in messages.iter().filter(|m| m["role"] == "assistant") {
            assert!(!m["content"].as_str().unwrap().contains(PROGRESS_MARKER));
        }
        let visible = p.finish(
            "I stopped before finishing.",
            Some("[Saved tool progress]\nOriginal request: continue"),
        );
        assert!(!visible.contains(PROGRESS_MARKER));
        assert!(!visible.contains("Original request:"));
    }

}
