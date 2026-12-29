use regex::RegexBuilder;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    "__pycache__",
    "dist",
    "build",
    ".next",
    ".venv",
    "venv",
    ".cache",
];

#[derive(Debug, Clone, Serialize)]
pub struct DirEntryItem {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileReadResult {
    pub path: String,
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub content: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PatchResult {
    pub path: String,
    pub replaced_count: usize,
    pub diff_summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub file: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommandOutput {
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u128,
    pub stdout: String,
    pub stderr: String,
}

fn should_skip_dir(name: &str) -> bool {
    SKIP_DIRS.iter().any(|s| s.eq_ignore_ascii_case(name))
}

pub fn code_list_dir(path: &str, max_depth: Option<usize>) -> Result<Vec<DirEntryItem>, String> {
    let root = PathBuf::from(path);
    if !root.exists() {
        return Err(format!("Directory does not exist: {}", path));
    }
    let depth_limit = max_depth.unwrap_or(2).min(6);
    let mut items = Vec::new();
    walk_dir(&root, &root, 0, depth_limit, &mut items, 400)?;
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(items)
}

fn walk_dir(
    root: &Path,
    cur: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<DirEntryItem>,
    cap: usize,
) -> Result<(), String> {
    if out.len() >= cap || depth > max_depth {
        return Ok(());
    }
    let rd = std::fs::read_dir(cur).map_err(|e| format!("read_dir failed: {}", e))?;
    for entry in rd.flatten() {
        if out.len() >= cap {
            break;
        }
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        if is_dir && should_skip_dir(&name) {
            continue;
        }
        let rel = p
            .strip_prefix(root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        out.push(DirEntryItem {
            path: rel,
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
        });
        if is_dir && depth < max_depth {
            let _ = walk_dir(root, &p, depth + 1, max_depth, out, cap);
        }
    }
    Ok(())
}

pub fn code_read_file(path: &str, offset: Option<usize>, limit: Option<usize>) -> Result<FileReadResult, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("Failed reading {}: {}", path, e))?;
    let lines: Vec<&str> = raw.lines().collect();
    let total_lines = lines.len();
    let start_idx = offset.unwrap_or(1).saturating_sub(1).min(total_lines);
    let max_lines = limit.unwrap_or(200).clamp(1, 2000);
    let end_idx = (start_idx + max_lines).min(total_lines);
    let numbered = lines[start_idx..end_idx]
        .iter()
        .enumerate()
        .map(|(i, l)| format!("{:>5} | {}", start_idx + i + 1, l))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(FileReadResult {
        path: path.to_string(),
        total_lines,
        start_line: if total_lines == 0 { 0 } else { start_idx + 1 },
        end_line: end_idx,
        content: numbered,
    })
}

pub fn code_write_file(path: &str, content: &str) -> Result<usize, String> {
    let p = Path::new(path);
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {}", e))?;
        }
    }
    std::fs::write(p, content).map_err(|e| format!("write failed: {}", e))?;
    Ok(content.len())
}

pub fn code_patch_file(path: &str, old_str: &str, new_str: &str) -> Result<PatchResult, String> {
    if old_str.is_empty() {
        return Err("old_str cannot be empty".to_string());
    }
    let raw = std::fs::read_to_string(path).map_err(|e| format!("read failed: {}", e))?;
    let count = raw.matches(old_str).count();
    if count == 0 {
        return Err("Target text not found in file".to_string());
    }
    let updated = raw.replacen(old_str, new_str, 1);
    std::fs::write(path, &updated).map_err(|e| format!("write failed: {}", e))?;
    let old_lines = old_str.lines().count();
    let new_lines = new_str.lines().count();
    let diff_summary = format!(
        "Patched {} (-{} lines, +{} lines; {} match(es) found, replaced first)",
        path, old_lines, new_lines, count
    );
    Ok(PatchResult {
        path: path.to_string(),
        replaced_count: 1,
        diff_summary,
    })
}

pub fn code_search(dir: &str, pattern: &str, max_results: Option<usize>) -> Result<Vec<SearchHit>, String> {
    let root = PathBuf::from(dir);
    if !root.exists() {
        return Err(format!("Search directory does not exist: {}", dir));
    }
    let re = RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .map_err(|e| format!("Invalid regex pattern: {}", e))?;
    let cap = max_results.unwrap_or(100).clamp(1, 500);
    let mut hits = Vec::new();
    search_walk(&root, &root, &re, &mut hits, cap);
    Ok(hits)
}

fn search_walk(root: &Path, cur: &Path, re: &regex::Regex, hits: &mut Vec<SearchHit>, cap: usize) {
    if hits.len() >= cap {
        return;
    }
    let Ok(rd) = std::fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        if hits.len() >= cap {
            break;
        }
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if !should_skip_dir(&name) {
                search_walk(root, &p, re, hits, cap);
            }
            continue;
        }
        if meta.len() > 2 * 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = std::fs::read(&p) else { continue };
        if bytes.iter().take(512).any(|&b| b == 0) {
            continue; // skip binary files
        }
        let Ok(text) = String::from_utf8(bytes) else { continue };
        let rel = p
            .strip_prefix(root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        for (idx, line) in text.lines().enumerate() {
            if re.is_match(line) {
                hits.push(SearchHit {
                    file: rel.clone(),
                    line: idx + 1,
                    text: line.chars().take(240).collect(),
                });
                if hits.len() >= cap {
                    break;
                }
            }
        }
    }
}

fn scrub_env(cmd: &mut Command) {
    for (k, _) in std::env::vars() {
        let ku = k.to_ascii_uppercase();
        if ku.contains("TOKEN")
            || ku.contains("SECRET")
            || ku.contains("PASSWORD")
            || ku.contains("API_KEY")
            || ku.contains("PRIVATE_KEY")
        {
            cmd.env_remove(&k);
        }
    }
}

/// Default hard timeout for run_shell and other process-spawning tools.
pub const SHELL_DEFAULT_TIMEOUT_SECS: u64 = 120;
/// Upper bound for a per-call timeout_sec.
pub const SHELL_MAX_TIMEOUT_SECS: u64 = 900;
/// How long to wait for pipe readers after the process exits before giving up on
/// EOF (a background grandchild may still hold the pipe open).
const PIPE_GRACE: Duration = Duration::from_millis(1500);

/// Reads an optional per-call timeout ("timeout_sec" or "timeout_secs").
pub fn shell_timeout_from_args(args: &serde_json::Value) -> u64 {
    let raw = args
        .get("timeout_sec")
        .or_else(|| args.get("timeout_secs"))
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())));
    raw.unwrap_or(SHELL_DEFAULT_TIMEOUT_SECS).clamp(1, SHELL_MAX_TIMEOUT_SECS)
}

pub const TIMEOUT_HINT: &str = "if you meant to start a background/long-running program, launch it detached: nohup <cmd> >/tmp/x.log 2>&1 & (over ssh also use ssh -f / -n, or ssh host 'nohup <cmd> >/dev/null 2>&1 &' so the remote process does not keep the connection open)";

/// Windows Job Object that owns the whole process tree so a timeout can kill
/// grandchildren (e.g. ssh.exe started by cmd.exe) as well as the direct child.
#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    type Handle = *mut c_void;

    
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> Handle;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn CloseHandle(h: Handle) -> i32;
    }

    pub struct Job(Handle);

    // The handle is only used from the thread that owns the child.
    unsafe impl Send for Job {}

    impl Job {
        /// Creates a job and assigns the child. Returns None if jobs are unavailable.
        pub fn attach(child: &Child) -> Option<Job> {
            unsafe {
                let h = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
                if h.is_null() {
                    return None;
                }
                let job = Job(h);
                if AssignProcessToJobObject(job.0, child.as_raw_handle() as Handle) == 0 {
                    return None;
                }
                Some(job)
            }
        }

        pub fn terminate(&self) {
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                // No KILL_ON_JOB_CLOSE: closing the handle leaves surviving processes alone.
                CloseHandle(self.0);
            }
        }
    }
}

/// Kills the child and every descendant it started.
fn kill_process_tree(child: &mut std::process::Child, #[cfg(windows)] job: Option<&job::Job>) {
    #[cfg(windows)]
    {
        if let Some(j) = job {
            j.terminate();
        }
        // Fallback / belt-and-braces: taskkill walks the tree by parent PID.
        let mut tk = Command::new("taskkill");
        tk.args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = tk.status();
    }
    #[cfg(unix)]
    {
        // The child is its own process group leader (see run_headless).
        unsafe {
            libc_kill_group(child.id() as i32);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
unsafe fn libc_kill_group(pid: i32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // Negative pid targets the process group. SIGKILL = 9.
    kill(-pid, 9);
    kill(pid, 9);
}

struct PipeCapture {
    buf: Arc<Mutex<Vec<u8>>>,
    done: Arc<AtomicBool>,
}

fn spawn_pipe_drain<R: std::io::Read + Send + 'static>(pipe: Option<R>, cap: usize) -> PipeCapture {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new(AtomicBool::new(false));
    let b = buf.clone();
    let d = done.clone();
    std::thread::spawn(move || {
        if let Some(mut r) = pipe {
            let mut tmp = [0u8; 4096];
            loop {
                match r.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut g = b.lock().unwrap_or_else(|e| e.into_inner());
                        if g.len() < cap {
                            let take = (cap - g.len()).min(n);
                            g.extend_from_slice(&tmp[..take]);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        d.store(true, Ordering::SeqCst);
    });
    PipeCapture { buf, done }
}

impl PipeCapture {
    fn snapshot(&self) -> Vec<u8> {
        self.buf.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Waits (bounded) for both readers to reach EOF.
fn wait_for_readers(a: &PipeCapture, b: &PipeCapture, grace: Duration) {
    let start = Instant::now();
    while !(a.done.load(Ordering::SeqCst) && b.done.load(Ordering::SeqCst)) {
        if start.elapsed() >= grace {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run_headless(program: &str, args: &[&str], cwd: Option<&str>, timeout_secs: u64) -> Result<CommandOutput, String> {
    let start = Instant::now();
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        if !dir.trim().is_empty() {
            cmd.current_dir(dir);
        }
    }
    scrub_env(&mut cmd);

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn {}: {}", program, e))?;

    #[cfg(windows)]
    let job = job::Job::attach(&child);

    let out_reader = spawn_pipe_drain(child.stdout.take(), 128 * 1024);
    let err_reader = spawn_pipe_drain(child.stderr.take(), 128 * 1024);

    let limit = Duration::from_secs(timeout_secs.clamp(1, SHELL_MAX_TIMEOUT_SECS));
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= limit {
                    kill_process_tree(&mut child, #[cfg(windows)] job.as_ref());
                    break None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("wait error: {}", e)),
        }
    };

    let timed_out = status.is_none();
    // Never block forever on the readers: a background grandchild can inherit the
    // pipe and keep it open after the direct child exits.
    wait_for_readers(&out_reader, &err_reader, if timed_out { Duration::from_millis(3000) } else { PIPE_GRACE });
    let raw_out = out_reader.snapshot();
    let raw_err = err_reader.snapshot();
    let max_chars = if timed_out { 16000 } else { 24000 };
    let stdout: String = String::from_utf8_lossy(&raw_out).chars().take(max_chars).collect();
    let mut stderr: String = String::from_utf8_lossy(&raw_err).chars().take(max_chars).collect();
    if timed_out {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str(&format!(
            "[timed out after {}s — the process tree was killed; {}]",
            limit.as_secs(),
            TIMEOUT_HINT
        ));
    }
    Ok(CommandOutput {
        ok: status.map(|s| s.success()).unwrap_or(false),
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        duration_ms: start.elapsed().as_millis(),
        stdout,
        stderr,
    })
}

pub fn code_git_status(repo_dir: &str) -> Result<CommandOutput, String> {
    run_headless("git", &["status", "--short", "--branch"], Some(repo_dir), 15)
}

pub fn code_git_diff(repo_dir: &str, staged: bool) -> Result<CommandOutput, String> {
    let args: &[&str] = if staged { &["diff", "--staged"] } else { &["diff"] };
    run_headless("git", args, Some(repo_dir), 20)
}

pub fn code_git_log(repo_dir: &str, limit: Option<usize>) -> Result<CommandOutput, String> {
    let n = format!("-{}", limit.unwrap_or(15).clamp(1, 50));
    run_headless("git", &["log", &n, "--oneline", "--decorate"], Some(repo_dir), 15)
}


/// Byte index just after the `ssh` program token, if the command invokes ssh
/// as the program (optionally after a separator), not as an argument.
fn ssh_token_end(cmd: &str) -> Option<usize> {
    let lower = cmd.to_ascii_lowercase();
    let mut i = 0;
    while let Some(pos) = lower[i..].find("ssh") {
        let start = i + pos;
        let end = start + 3;
        i = end;
        let before_ok = start == 0 || {
            let c = cmd[..start].chars().last().unwrap();
            !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        };
        if !before_ok {
            continue;
        }
        let exe_end = if lower[end..].starts_with(".exe") { end + 4 } else { end };
        let after_ok = exe_end >= lower.len()
            || {
                let c = lower[exe_end..].chars().next().unwrap();
                !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            };
        if !after_ok {
            continue;
        }
        let prefix = lower[..start].trim_end();
        let prefix_ok = prefix.is_empty()
            || prefix.ends_with('&')
            || prefix.ends_with('|')
            || prefix.ends_with('(')
            || prefix.ends_with(';')
            || prefix.ends_with("then")
            || prefix.ends_with("/c")
            || prefix.ends_with('\\')
            || prefix.ends_with('/');
        if prefix_ok {
            return Some(exe_end);
        }
    }
    None
}

const SSH_OPTS_WITH_ARG: &[char] = &[
    'b', 'B', 'c', 'D', 'E', 'e', 'F', 'I', 'i', 'J', 'L', 'l', 'm', 'O', 'o', 'p', 'P', 'Q', 'R',
    'S', 'W', 'w',
];

/// Adds `-n` to an ssh invocation (stdin from /dev/null) unless already present.
fn add_ssh_dash_n(cmd: &str) -> String {
    let Some(end) = ssh_token_end(cmd) else {
        return cmd.to_string();
    };
    let rest = &cmd[end..];
    let mut has_n = false;
    for t in rest.split_whitespace() {
        if t == "--" || !t.starts_with('-') {
            break;
        }
        if t.starts_with("--") {
            continue;
        }
        let flags: Vec<char> = t[1..].chars().collect();
        // Stop scanning flags once an option that takes an argument appears with its value attached.
        if flags.contains(&'n') {
            has_n = true;
        }
        if let Some(first) = flags.first() {
            if SSH_OPTS_WITH_ARG.contains(first) {
                break;
            }
        }
    }
    if has_n {
        return cmd.to_string();
    }
    format!("{} -n{}", &cmd[..end], rest)
}

/// Byte index just after the ssh destination (host) token.
fn ssh_host_end(cmd: &str) -> Option<usize> {
    let end = ssh_token_end(cmd)?;
    let rest = &cmd[end..];
    let mut idx = end;
    let mut expect_arg = false;
    for tok in rest.split_whitespace() {
        let pos = cmd[idx..].find(tok)? + idx;
        let tok_end = pos + tok.len();
        idx = tok_end;
        if expect_arg {
            expect_arg = false;
            continue;
        }
        if tok == "--" {
            continue;
        }
        if tok.starts_with('-') && tok.len() > 1 {
            let flag = tok.chars().nth(1).unwrap();
            if SSH_OPTS_WITH_ARG.contains(&flag) && tok.len() == 2 {
                expect_arg = true;
            }
            continue;
        }
        return Some(tok_end);
    }
    None
}

/// If an ssh command runs a remote program in the background (`... &`) without
/// redirecting its output, the remote process inherits ssh's stdout/stderr and
/// keeps the SSH session (and our pipe) open after the remote shell exits.
/// Rewrite it to `nohup ... >/dev/null 2>&1 &` and add `ssh -n` so the call
/// returns promptly.
pub fn detach_background_ssh(command: &str) -> String {
    let trimmed = command.trim_end();
    if ssh_token_end(trimmed).is_none() {
        return command.to_string();
    }
    let mut body = trimmed;
    let mut closing = "";
    if let Some(q) = body.chars().last() {
        if q == '"' || q == '\'' {
            closing = &body[body.len() - 1..];
            body = body[..body.len() - 1].trim_end();
        }
    }
    if !body.ends_with('&') || body.ends_with("&&") || body.ends_with(">&") {
        return command.to_string();
    }
    let before_amp = body[..body.len() - 1].trim_end();
    if before_amp.contains('>') || before_amp.contains("nohup ") {
        return add_ssh_dash_n(trimmed);
    }
    let remote_start = ["bash -c", "sh -c", "bash -lc", "zsh -c"]
        .iter()
        .filter_map(|m| before_amp.rfind(m).map(|p| p + m.len()))
        .max()
        .or_else(|| ssh_host_end(before_amp));
    let Some(start) = remote_start else {
        return command.to_string();
    };
    let prefix = &before_amp[..start];
    let remote = before_amp[start..].trim_start();
    let (open_q, remote_cmd) = if remote.starts_with('"') || remote.starts_with('\'') {
        (&remote[..1], remote[1..].trim_start())
    } else {
        ("", remote)
    };
    if remote_cmd.is_empty() {
        return command.to_string();
    }
    let rebuilt = format!(
        "{} {}nohup {} >/dev/null 2>&1 &{}",
        prefix, open_q, remote_cmd, closing
    );
    // Keep one separating space between `-c` and the quote/command.
    let rebuilt = if prefix.ends_with(|c: char| !c.is_whitespace()) && open_q.is_empty() {
        rebuilt.replacen(&format!("{}nohup", prefix), &format!("{} nohup", prefix), 1)
    } else {
        rebuilt
    };
    add_ssh_dash_n(&rebuilt)
}

pub fn code_run_command(command: &str, cwd: Option<&str>, timeout_secs: Option<u64>) -> Result<CommandOutput, String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("Command cannot be empty".to_string());
    }
    let detached = detach_background_ssh(trimmed);
    let trimmed = detached.as_str();
    let timeout = timeout_secs.unwrap_or(SHELL_DEFAULT_TIMEOUT_SECS);
    #[cfg(windows)]
    {
        run_headless("cmd.exe", &["/C", trimmed], cwd, timeout)
    }
    #[cfg(not(windows))]
    {
        run_headless("sh", &["-c", trimmed], cwd, timeout)
    }
}

pub mod ssh_write {
    use super::*;
    use serde_json::Value;
    use std::io::Write;

    pub const MAX_BYTES: usize = 2 * 1024 * 1024;
    const TIMEOUT_SECS: u64 = 60;

    #[derive(Debug)]
    pub struct SshWriteRequest {
        pub host: String,
        pub remote_path: String,
        pub remote_cmd: String,
        pub bytes: Vec<u8>,
    }

    fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
        args.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("Missing or invalid '{}': expected a string", key))
    }

    pub fn normalized_host(host: &str) -> Result<String, String> {
        let invalid = || {
            "Invalid 'host': expected a host or user@host without whitespace, options, or shell metacharacters".to_string()
        };
        if host.is_empty()
            || host.len() > 300
            || host.starts_with('-')
            || host.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(invalid());
        }
        let hostname = match host.split_once('@') {
            Some((user, h)) => {
                if user.is_empty()
                    || user.starts_with('-')
                    || !user
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                {
                    return Err(invalid());
                }
                h
            }
            None => host,
        };
        if hostname.is_empty()
            || hostname.starts_with('-')
            || !hostname.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '[' | ']')
            })
        {
            return Err(invalid());
        }
        crate::tool_approvals::extract_ssh_target(&format!("ssh -- {}", host)).ok_or_else(invalid)
    }

    fn posix_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }

    pub fn remote_command(remote_path: &str) -> Result<String, String> {
        if remote_path.is_empty() {
            return Err("'remote_path' must not be empty".to_string());
        }
        if remote_path.contains(['\0', '\n', '\r']) {
            return Err("'remote_path' must not contain NUL or newline characters".to_string());
        }
        if remote_path.len() > 4096 {
            return Err("'remote_path' is too long".to_string());
        }
        let path = match remote_path.strip_prefix("~/") {
            Some(rest) => {
                if rest.is_empty() {
                    return Err("'remote_path' must name a file".to_string());
                }
                format!("\"$HOME/\"{}", posix_quote(rest))
            }
            None => posix_quote(remote_path),
        };
        Ok(format!(
            "mkdir -p \"$(dirname -- {})\" && cat > {}",
            path, path
        ))
    }

    fn check_size(len: usize) -> Result<(), String> {
        if len > MAX_BYTES {
            return Err(format!(
                "File is too large ({} bytes); ssh_write_file limit is {} bytes",
                len, MAX_BYTES
            ));
        }
        Ok(())
    }

    pub fn prepare(args: &Value) -> Result<SshWriteRequest, String> {
        let host = required(args, "host")?;
        normalized_host(host)?;
        let remote_path = required(args, "remote_path")?;
        let remote_cmd = remote_command(remote_path)?;
        let bytes = match (args.get("local_path"), args.get("content")) {
            (Some(local), None) => {
                let local = local
                    .as_str()
                    .filter(|p| !p.is_empty() && !p.contains('\0'))
                    .ok_or_else(|| "Invalid 'local_path': expected a non-empty path".to_string())?;
                let meta = std::fs::metadata(local)
                    .map_err(|e| format!("Failed reading local file {}: {}", local, e))?;
                if !meta.is_file() {
                    return Err(format!("Local path is not a file: {}", local));
                }
                if meta.len() > MAX_BYTES as u64 {
                    return Err(format!(
                        "File is too large ({} bytes); ssh_write_file limit is {} bytes",
                        meta.len(),
                        MAX_BYTES
                    ));
                }
                std::fs::read(local)
                    .map_err(|e| format!("Failed reading local file {}: {}", local, e))?
            }
            (None, Some(content)) => content
                .as_str()
                .ok_or_else(|| "Invalid 'content': expected a string".to_string())?
                .as_bytes()
                .to_vec(),
            (Some(_), Some(_)) => {
                return Err("Provide either 'local_path' or 'content', not both".to_string())
            }
            (None, None) => {
                return Err("Provide either 'local_path' or 'content'".to_string())
            }
        };
        check_size(bytes.len())?;
        Ok(SshWriteRequest {
            host: host.to_string(),
            remote_path: remote_path.to_string(),
            remote_cmd,
            bytes,
        })
    }

    fn ssh_command(req: &SshWriteRequest) -> Command {
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-o",
            "BatchMode=yes",
            "--",
            req.host.as_str(),
            req.remote_cmd.as_str(),
        ]);
        cmd
    }

    fn drain<R: std::io::Read + Send + 'static>(
        pipe: Option<R>,
    ) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = pipe {
                let mut tmp = [0u8; 4096];
                loop {
                    match r.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            let take = n.min((16 * 1024usize).saturating_sub(buf.len()));
                            buf.extend_from_slice(&tmp[..take]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }
            let _ = tx.send(buf);
        });
        rx
    }

    fn transfer(req: SshWriteRequest, mut cmd: Command, timeout: Duration) -> Result<String, String> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scrub_env(&mut cmd);
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let start = Instant::now();
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start ssh: {}", e))?;
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let count = req.bytes.len();
        let (write_tx, write_rx) = std::sync::mpsc::channel();
        if let Some(mut stdin) = child.stdin.take() {
            let bytes = req.bytes;
            std::thread::spawn(move || {
                let result = stdin.write_all(&bytes).map_err(|e| e.to_string());
                drop(stdin);
                let _ = write_tx.send(result);
            });
        }

        let mut status = None;
        let mut write_result = None;
        let mut out = None;
        let mut err = None;
        loop {
            if status.is_none() {
                match child.try_wait() {
                    Ok(s) => status = s,
                    Err(e) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(format!("Failed waiting for ssh: {}", e));
                    }
                }
            }
            if write_result.is_none() {
                write_result = write_rx.try_recv().ok();
            }
            if out.is_none() {
                out = stdout.try_recv().ok();
            }
            if err.is_none() {
                err = stderr.try_recv().ok();
            }
            if status.is_some() && write_result.is_some() && out.is_some() && err.is_some() {
                break;
            }
            if start.elapsed() >= timeout {
                kill_process_tree(&mut child, #[cfg(windows)] None);
                return Err(format!(
                    "SSH write to {}:{} timed out after {} seconds; the remote file may be incomplete",
                    req.host,
                    req.remote_path,
                    timeout.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let status = status.ok_or_else(|| "SSH exited without a status".to_string())?;
        let stderr = String::from_utf8_lossy(&err.unwrap_or_default())
            .trim()
            .to_string();
        let exit = status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        if !status.success() {
            let stdout = String::from_utf8_lossy(&out.unwrap_or_default())
                .trim()
                .to_string();
            let detail = if stderr.is_empty() { stdout } else { stderr };
            return Err(format!(
                "SSH write to {}:{} failed (exit code {}): {}",
                req.host, req.remote_path, exit, detail
            ));
        }
        if let Some(Err(e)) = write_result {
            return Err(format!(
                "SSH write to {}:{} failed while sending data (exit code {}): {} {}",
                req.host, req.remote_path, exit, e, stderr
            )
            .trim_end()
            .to_string());
        }
        Ok(format!(
            "Uploaded {} bytes to {}:{}",
            count, req.host, req.remote_path
        ))
    }

    pub async fn run(args: Value) -> Result<String, String> {
        tokio::task::spawn_blocking(move || {
            let req = prepare(&args)?;
            let cmd = ssh_command(&req);
            transfer(req, cmd, Duration::from_secs(TIMEOUT_SECS))
        })
        .await
        .map_err(|e| format!("SSH write task failed: {}", e))?
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;

        fn args() -> Value {
            json!({"host": "alex@server", "remote_path": "~/test.txt", "content": "hello"})
        }

        #[test]
        fn ssh_write_validates_arguments() {
            assert!(prepare(&args()).is_ok());
            for host in [
                "", "-oProxyCommand=bad", "-services", "services host", " services",
                "services\n", "services;whoami", "services&&id", "$(id)", "user@-host",
                "a@b@c", "@services", "services|id",
            ] {
                let mut a = args();
                a["host"] = json!(host);
                assert!(prepare(&a).is_err(), "accepted host {:?}", host);
            }
            for path in ["", "/tmp/a\0b", "/tmp/a\nb", "/tmp/a\r\nb", "~/"] {
                let mut a = args();
                a["remote_path"] = json!(path);
                assert!(prepare(&a).is_err(), "accepted path {:?}", path);
            }
            assert!(prepare(&json!({"host":"services","remote_path":"/tmp/a"})).is_err());
            assert!(prepare(&json!({"host":"services","remote_path":"/tmp/a","local_path":"a","content":"b"})).is_err());
            assert!(prepare(&json!({"remote_path":"/tmp/a","content":"b"})).is_err());
            assert!(prepare(&json!({"host":"services","content":"b"})).is_err());
            assert!(prepare(&json!({"host":"services","remote_path":"/tmp/a","content":3})).is_err());
            assert!(prepare(&json!({"host":"services","remote_path":"/tmp/a","content":"x".repeat(MAX_BYTES + 1)})).is_err());
            let empty = prepare(&json!({"host":"services","remote_path":"/tmp/a","content":""})).unwrap();
            assert!(empty.bytes.is_empty());
            let utf8 = prepare(&json!({"host":"services","remote_path":"/tmp/a","content":"é\r\n"})).unwrap();
            assert_eq!(utf8.bytes, "é\r\n".as_bytes());
        }

        #[test]
        fn ssh_write_reads_local_bytes_and_enforces_limits() {
            let dir = std::env::temp_dir().join(format!("bary ssh write {}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("binary file.bin");
            let upload = |p: &Path| {
                prepare(&json!({"host":"services","remote_path":"/tmp/a","local_path":p.to_str().unwrap()}))
            };
            assert!(upload(&file).is_err());
            assert!(upload(&dir).is_err());
            let data = [0u8, 255, 13, 10, 26, 128];
            std::fs::write(&file, data).unwrap();
            assert_eq!(upload(&file).unwrap().bytes, data);
            std::fs::write(&file, vec![0u8; MAX_BYTES + 1]).unwrap();
            assert!(upload(&file).is_err());
            let _ = std::fs::remove_dir_all(dir);
        }

        #[test]
        fn ssh_write_builds_quoted_posix_commands() {
            assert_eq!(
                remote_command("/abs/path").unwrap(),
                r#"mkdir -p "$(dirname -- '/abs/path')" && cat > '/abs/path'"#
            );
            assert_eq!(
                remote_command("~/rel/path").unwrap(),
                r#"mkdir -p "$(dirname -- "$HOME/"'rel/path')" && cat > "$HOME/"'rel/path'"#
            );
            assert_eq!(
                remote_command("/tmp/my file's $(id).txt").unwrap(),
                r#"mkdir -p "$(dirname -- '/tmp/my file'\''s $(id).txt')" && cat > '/tmp/my file'\''s $(id).txt'"#
            );
            assert_eq!(
                remote_command("~/it's a file").unwrap(),
                r#"mkdir -p "$(dirname -- "$HOME/"'it'\''s a file')" && cat > "$HOME/"'it'\''s a file'"#
            );
            let req = prepare(&args()).unwrap();
            let cmd = ssh_command(&req);
            assert_eq!(cmd.get_program(), "ssh");
            let actual: Vec<_> = cmd.get_args().map(|a| a.to_str().unwrap()).collect();
            assert_eq!(
                actual,
                vec!["-o", "BatchMode=yes", "--", "alex@server", req.remote_cmd.as_str()]
            );
        }

        #[cfg(unix)]
        #[test]
        fn ssh_write_transfers_exact_bytes_through_posix_shell() {
            let dir = std::env::temp_dir().join(format!("bary-ssh-posix-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            for (path, expected) in [
                (dir.join("abs dir/it's $(id).bin").to_str().unwrap().to_string(), dir.join("abs dir/it's $(id).bin")),
                ("~/home dir/it's.bin".to_string(), dir.join("home dir/it's.bin")),
            ] {
                let data: Vec<u8> = (0..200_000).map(|i| (i % 256) as u8).collect();
                let mut req = prepare(&json!({"host":"services","remote_path":path,"content":""})).unwrap();
                req.bytes = data.clone();
                let mut cmd = Command::new("sh");
                cmd.args(["-c", &req.remote_cmd]).env("HOME", &dir);
                let result = transfer(req, cmd, Duration::from_secs(10)).unwrap();
                assert_eq!(result, format!("Uploaded {} bytes to services:{}", data.len(), path));
                assert_eq!(std::fs::read(expected).unwrap(), data);
            }
            let req = prepare(&args()).unwrap();
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "echo denied >&2; exit 7"]);
            let err = transfer(req, cmd, Duration::from_secs(10)).unwrap_err();
            assert!(err.contains("exit code 7") && err.contains("denied"), "{}", err);
            let req = prepare(&args()).unwrap();
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "exec sleep 5"]);
            assert!(transfer(req, cmd, Duration::from_millis(100)).unwrap_err().contains("timed out"));
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_write_patch_and_search_skip_build_dirs() {
        let dir = std::env::temp_dir().join(format!("barycenter_code_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();

        let main_file = dir.join("src/lib.rs");
        let main_str = main_file.to_string_lossy().to_string();
        code_write_file(&main_str, "pub fn greet() -> &'static str {\n    \"hello barycenter\"\n}\n").unwrap();
        code_write_file(
            &dir.join("target/ignored.rs").to_string_lossy(),
            "hello barycenter in target",
        )
        .unwrap();
        code_write_file(
            &dir.join("node_modules/ignored.js").to_string_lossy(),
            "hello barycenter in node_modules",
        )
        .unwrap();

        let read_res = code_read_file(&main_str, Some(1), Some(10)).unwrap();
        assert_eq!(read_res.total_lines, 3);
        assert!(read_res.content.contains("hello barycenter"));

        let hits = code_search(&dir.to_string_lossy(), "hello barycenter", Some(20)).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].file, "src/lib.rs");

        let patch = code_patch_file(&main_str, "hello barycenter", "hello rust").unwrap();
        assert_eq!(patch.replaced_count, 1);
        let after = code_read_file(&main_str, Some(1), Some(10)).unwrap();
        assert!(after.content.contains("hello rust"));

        let listed = code_list_dir(&dir.to_string_lossy(), Some(3)).unwrap();
        assert!(listed.iter().any(|e| e.path == "src/lib.rs"));
        assert!(!listed.iter().any(|e| e.path.contains("target")));
        assert!(!listed.iter().any(|e| e.path.contains("node_modules")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headless_command_runs_cleanly() {
        let out = code_run_command("echo barycenter_ok", None, Some(10)).unwrap();
        assert!(out.ok);
        assert!(out.stdout.contains("barycenter_ok"));
    }

    #[test]
    fn headless_command_large_output_does_not_deadlock() {
        #[cfg(windows)]
        let cmd = "for /L %i in (1,1,500) do @echo AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        #[cfg(not(windows))]
        let cmd = "python3 -c \"print('A'*40000)\"";
        let out = code_run_command(cmd, None, Some(10)).unwrap();
        assert!(out.ok && !out.timed_out);
        assert!(out.stdout.len() >= 20_000);
    }
}
#[cfg(test)]
mod tar61_tests {
    use super::*;

    #[test]
    fn background_child_holding_stdout_returns_after_shell_exits() {
        // The shell exits immediately but leaves a background child that inherited stdout.
        #[cfg(windows)]
        let cmd = "start /b ping -n 25 127.0.0.1";
        #[cfg(not(windows))]
        let cmd = "sleep 25 &";
        let start = Instant::now();
        let out = code_run_command(cmd, None, Some(20)).unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "background child held the pipe for {:?}",
            elapsed
        );
        assert!(!out.timed_out, "shell itself exited, so this is not a timeout");
    }

    #[test]
    fn timeout_kills_whole_process_tree() {
        let marker = std::env::temp_dir().join(format!("tar61-tree-{}.txt", uuid::Uuid::new_v4().simple()));
        let marker_s = marker.to_string_lossy().to_string();
        // Parent shell stays alive while a grandchild would write the marker after ~6s.
        #[cfg(windows)]
        let cmd = format!(
            "start /b cmd /C \"ping -n 7 127.0.0.1 >nul & echo survived> \\\"{}\\\"\" & ping -n 30 127.0.0.1 >nul",
            marker_s
        );
        #[cfg(not(windows))]
        let cmd = format!("(sleep 6; echo survived > '{}') & sleep 30", marker_s);
        let start = Instant::now();
        let out = code_run_command(&cmd, None, Some(2)).unwrap();
        assert!(out.timed_out);
        assert!(start.elapsed() < Duration::from_secs(12), "timeout took {:?}", start.elapsed());
        assert!(out.stderr.contains("timed out after 2s"), "stderr: {}", out.stderr);
        assert!(out.stderr.contains("nohup"), "timeout message should explain detached launch");
        std::thread::sleep(Duration::from_secs(7));
        let survived = marker.exists();
        let _ = std::fs::remove_file(&marker);
        assert!(!survived, "grandchild kept running after the timeout killed the tree");
    }

    #[test]
    fn timeout_argument_defaults_and_caps() {
        use serde_json::json;
        assert_eq!(shell_timeout_from_args(&json!({})), 120);
        assert_eq!(shell_timeout_from_args(&json!({"timeout_sec": 5})), 5);
        assert_eq!(shell_timeout_from_args(&json!({"timeout_secs": 30})), 30);
        assert_eq!(shell_timeout_from_args(&json!({"timeout_sec": 5000})), 900);
        assert_eq!(shell_timeout_from_args(&json!({"timeout_sec": "45"})), 45);
    }

    #[test]
    fn background_ssh_commands_are_detached() {
        let input = r#"ssh example-host bash -c "DISPLAY=:1 firefox-esr --no-remote --start-debugger-server 9222 &""#;
        let out = detach_background_ssh(input);
        assert_eq!(
            out,
            r#"ssh -n example-host bash -c "nohup DISPLAY=:1 firefox-esr --no-remote --start-debugger-server 9222 >/dev/null 2>&1 &""#
        );

        let out = detach_background_ssh("ssh user@example-host 'sleep 100 &'");
        assert_eq!(out, "ssh -n user@example-host 'nohup sleep 100 >/dev/null 2>&1 &'");

        let out = detach_background_ssh("ssh -p 2222 services firefox &");
        assert_eq!(out, "ssh -n -p 2222 services nohup firefox >/dev/null 2>&1 &");

        // Already redirected: only add -n.
        let out = detach_background_ssh("ssh example-host 'nohup firefox >/tmp/ff.log 2>&1 &'");
        assert_eq!(out, "ssh -n example-host 'nohup firefox >/tmp/ff.log 2>&1 &'");

        // Not background, not ssh, or local &: unchanged.
        assert_eq!(detach_background_ssh("ssh example-host ls -la"), "ssh example-host ls -la");
        assert_eq!(detach_background_ssh("ssh example-host a && b"), "ssh example-host a && b");
        assert_eq!(detach_background_ssh("ping -n 3 localhost &"), "ping -n 3 localhost &");
        assert_eq!(detach_background_ssh("ssh -n example-host 'x &'") , "ssh -n example-host 'nohup x >/dev/null 2>&1 &'");
    }
}
