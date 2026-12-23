use regex::RegexBuilder;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn {}: {}", program, e))?;

    fn spawn_pipe_drain<R: std::io::Read + Send + 'static>(pipe: Option<R>, cap: usize) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = pipe {
                let mut tmp = [0u8; 4096];
                while let Ok(n) = r.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    if buf.len() < cap {
                        let take = (cap - buf.len()).min(n);
                        buf.extend_from_slice(&tmp[..take]);
                    }
                }
            }
            buf
        })
    }

    let out_reader = spawn_pipe_drain(child.stdout.take(), 128 * 1024);
    let err_reader = spawn_pipe_drain(child.stderr.take(), 128 * 1024);

    let limit = Duration::from_secs(timeout_secs.clamp(1, 300));
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("wait error: {}", e)),
        }
    };

    let raw_out = out_reader.join().unwrap_or_default();
    let raw_err = err_reader.join().unwrap_or_default();
    let timed_out = status.is_none();
    let max_chars = if timed_out { 16000 } else { 24000 };
    let stdout: String = String::from_utf8_lossy(&raw_out).chars().take(max_chars).collect();
    let stderr: String = String::from_utf8_lossy(&raw_err).chars().take(max_chars).collect();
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

pub fn code_run_command(command: &str, cwd: Option<&str>, timeout_secs: Option<u64>) -> Result<CommandOutput, String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("Command cannot be empty".to_string());
    }
    let timeout = timeout_secs.unwrap_or(60);
    #[cfg(windows)]
    {
        run_headless("cmd.exe", &["/C", trimmed], cwd, timeout)
    }
    #[cfg(not(windows))]
    {
        run_headless("sh", &["-c", trimmed], cwd, timeout)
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