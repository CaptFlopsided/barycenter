use crate::agent::{is_mutating_tool, ToolCall};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MAX_APPROVAL_RULES: usize = 64;
const MAX_STORE_BYTES: u64 = 128 * 1024;
static STORE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalRule {
    pub tool: String,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolApprovals {
    #[serde(default)]
    pub auto_approve_all: bool,
    #[serde(default)]
    pub rules: Vec<ApprovalRule>,
}

fn store_path(dir: &Path) -> PathBuf {
    dir.join("tool_approvals.json")
}

fn read_store(dir: &Path) -> Result<ToolApprovals, String> {
    let path = store_path(dir);
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ToolApprovals::default()),
        Err(e) => return Err(format!("Could not read tool approvals: {}", e)),
    };
    if meta.len() > MAX_STORE_BYTES {
        return Err("Tool approvals file is too large.".to_string());
    }
    let raw = std::fs::read(&path).map_err(|e| format!("Could not read tool approvals: {}", e))?;
    let store: ToolApprovals =
        serde_json::from_slice(&raw).map_err(|e| format!("Could not parse tool approvals: {}", e))?;
    if store.rules.len() > MAX_APPROVAL_RULES {
        return Err("Tool approvals file contains too many rules.".to_string());
    }
    Ok(store)
}

pub fn load(dir: &Path) -> Result<ToolApprovals, String> {
    let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    read_store(dir)
}

fn update<F>(dir: &Path, f: F) -> Result<ToolApprovals, String>
where
    F: FnOnce(&mut ToolApprovals) -> Result<(), String>,
{
    let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = read_store(dir)?;
    f(&mut store)?;
    let json = serde_json::to_vec(&store).map_err(|e| e.to_string())?;
    if json.len() as u64 > MAX_STORE_BYTES {
        return Err("Tool approvals storage limit reached.".to_string());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("tool_approvals.{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = std::fs::write(&tmp, &json).and_then(|_| std::fs::rename(&tmp, store_path(dir)));
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not save tool approvals: {}", e));
    }
    Ok(store)
}

pub fn add(dir: &Path, rule: ApprovalRule) -> Result<ToolApprovals, String> {
    if !is_mutating_tool(&rule.tool) {
        return Err("This tool does not use approval rules.".to_string());
    }
    if let Some(scope) = &rule.scope {
        if scope.trim().is_empty() || scope.chars().count() > 600 {
            return Err("Invalid approval scope.".to_string());
        }
    }
    update(dir, |s| {
        if s.rules.contains(&rule) {
            return Ok(());
        }
        if s.rules.len() >= MAX_APPROVAL_RULES {
            return Err(format!(
                "At most {} auto-approval rules can be saved. Remove one in Settings first.",
                MAX_APPROVAL_RULES
            ));
        }
        s.rules.push(rule);
        Ok(())
    })
}

pub fn remove(dir: &Path, rule: &ApprovalRule) -> Result<ToolApprovals, String> {
    update(dir, |s| {
        s.rules.retain(|r| r != rule);
        Ok(())
    })
}

pub fn clear(dir: &Path) -> Result<ToolApprovals, String> {
    update(dir, |s| {
        s.rules.clear();
        Ok(())
    })
}

pub fn set_all(dir: &Path, enabled: bool) -> Result<ToolApprovals, String> {
    update(dir, |s| {
        s.auto_approve_all = enabled;
        Ok(())
    })
}

/// Tokenize a single SSH invocation. Only double quotes protect local shell
/// operators in Windows cmd.exe, so single quotes are treated conservatively.
fn ssh_tokens(command: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quoted = false;
    let chars: Vec<char> = command.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_control() && c != '\t' {
            return None;
        }
        if matches!(c, '%' | '!' | '^' | '\u{60}') {
            return None;
        }
        if c == '"' {
            if i > 0 && chars[i - 1] == '\\' {
                return None;
            }
            quoted = !quoted;
            started = true;
            continue;
        }
        if !quoted {
            if matches!(c, '&' | '|' | '<' | '>' | ';' | '(' | ')') {
                return None;
            }
            if c == ' ' || c == '\t' {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
                continue;
            }
        }
        current.push(c);
        started = true;
    }
    if quoted {
        return None;
    }
    if started {
        tokens.push(current);
    }
    Some(tokens)
}

fn valid_user(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '\\'))
}

fn valid_host(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '[' | ']'))
}

fn parse_port(s: &str) -> Option<u16> {
    s.parse::<u16>().ok().filter(|p| *p > 0)
}

/// Extract a normalized SSH destination. Commands that chain local operations,
/// redirect the connection, or use unsupported SSH options are not host-scoped.
pub fn extract_ssh_target(command: &str) -> Option<String> {
    let tokens = ssh_tokens(command.trim())?;
    let first = tokens.first()?.to_ascii_lowercase();
    if first != "ssh" && first != "ssh.exe" {
        return None;
    }
    let mut i = 1usize;
    let mut login: Option<String> = None;
    let mut port: Option<u16> = None;

    while i < tokens.len() {
        let t = &tokens[i];
        if t == "--" {
            i += 1;
            break;
        }
        if !t.starts_with('-') || t == "-" {
            break;
        }
        let opts: Vec<char> = t[1..].chars().collect();
        for (j, &o) in opts.iter().enumerate() {
            if "46aACCfGgKkMNnqsTtVvXxYy".contains(o) {
                continue;
            }
            if !"BbcDeiLlmopRSWw".contains(o) {
                return None;
            }
            let value = if j + 1 < opts.len() {
                opts[j + 1..].iter().collect::<String>()
            } else {
                i += 1;
                tokens.get(i)?.clone()
            };
            match o {
                'l' => {
                    if !valid_user(&value) {
                        return None;
                    }
                    login = Some(value);
                }
                'p' => port = Some(parse_port(&value)?),
                'o' => {
                    let split = value.find(|c: char| c == '=' || c.is_whitespace())?;
                    let key = value[..split].to_ascii_lowercase();
                    let val = value[split + 1..].trim().trim_start_matches('=').trim();
                    if val.is_empty() {
                        return None;
                    }
                    match key.as_str() {
                        "batchmode"
                        | "connecttimeout"
                        | "serveraliveinterval"
                        | "serveralivecountmax"
                        | "stricthostkeychecking"
                        | "identitiesonly"
                        | "loglevel"
                        | "requesttty"
                        | "compression"
                        | "tcpkeepalive"
                        | "connectionattempts"
                        | "passwordauthentication"
                        | "pubkeyauthentication"
                        | "preferredauthentications"
                        | "numberofpasswordprompts"
                        | "addressfamily" => {}
                        "user" => {
                            if !valid_user(val) {
                                return None;
                            }
                            login = Some(val.to_string());
                        }
                        "port" => port = Some(parse_port(val)?),
                        _ => return None,
                    }
                }
                _ => {}
            }
            break;
        }
        i += 1;
    }

    let dest = tokens.get(i)?;
    let (dest, uri) = match dest.strip_prefix("ssh://") {
        Some(d) => (d.trim_end_matches('/'), true),
        None => (dest.as_str(), false),
    };
    let (user, host_part) = match dest.rsplit_once('@') {
        Some((u, h)) => {
            if !valid_user(u) {
                return None;
            }
            (Some(u.to_string()), h)
        }
        None => (None, dest),
    };
    let mut host = host_part;
    if uri {
        if let Some(rest) = host_part.strip_prefix('[') {
            let end = rest.find(']')?;
            host = &rest[..end];
            let suffix = &rest[end + 1..];
            if !suffix.is_empty() {
                port = Some(parse_port(suffix.strip_prefix(':')?)?);
            }
        } else if let Some((h, p)) = host_part.rsplit_once(':') {
            host = h;
            port = Some(parse_port(p)?);
        }
    }
    if !valid_host(host) {
        return None;
    }
    if user.is_some() && login.is_some() && user != login {
        return None;
    }
    let mut target = String::new();
    if let Some(u) = user.or(login) {
        target.push_str(&u);
        target.push('@');
    }
    let host = host.to_ascii_lowercase();
    match port {
        Some(p) if p != 22 => {
            if host.contains(':') && !host.starts_with('[') {
                target.push_str(&format!("[{}]:{}", host, p));
            } else {
                target.push_str(&format!("{}:{}", host, p));
            }
        }
        _ => target.push_str(&host),
    }
    if target.chars().count() > 300 {
        return None;
    }
    Some(target)
}

fn exact_shell_scope(tc: &ToolCall) -> String {
    let command = tc.args.get("command").and_then(|v| v.as_str()).unwrap_or("");
    let cwd = tc.args.get("cwd").and_then(|v| v.as_str()).unwrap_or("");
    let readable = if cwd.is_empty() {
        format!("command:{}", command)
    } else {
        format!("command:{} [cwd: {}]", command, cwd)
    };
    let canonical = serde_json::json!([command, cwd]).to_string();
    let digest = Sha256::digest(canonical.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{:02x}", b)).collect();
    let label: String = readable.chars().take(160).collect();
    format!("{} #{}", label, hex)
}

pub fn rule_for_call(tc: &ToolCall) -> Option<ApprovalRule> {
    if !is_mutating_tool(&tc.name) {
        return None;
    }
    if tc.name == "ssh_write_file" {
        let host = tc.args.get("host").and_then(|v| v.as_str())?;
        let target = crate::coding_tools::ssh_write::normalized_host(host).ok()?;
        // Store the canonical SSH rule so either SSH tool shares the same host approval.
        return Some(ApprovalRule {
            tool: "run_shell".to_string(),
            scope: Some(format!("ssh:{}", target)),
        });
    }
    let scope = if tc.name == "run_shell" {
        let command = tc.args.get("command").and_then(|v| v.as_str())?;
        match extract_ssh_target(command) {
            Some(target) => Some(format!("ssh:{}", target)),
            None => Some(exact_shell_scope(tc)),
        }
    } else {
        None
    };
    Some(ApprovalRule {
        tool: tc.name.clone(),
        scope,
    })
}

impl ApprovalRule {
    pub fn label(&self) -> String {
        match self.scope.as_deref() {
            Some(s) if s.starts_with("ssh:") => format!("Always Approve SSH ({})", &s[4..]),
            Some(s) if s.starts_with("command:") => "Always Approve this command".to_string(),
            Some(s) => format!("Always Approve {} ({})", self.tool, s),
            None if self.tool == "run_shell" => "Always Approve all shell commands".to_string(),
            None => format!("Always Approve {}", self.tool),
        }
    }

    pub fn description(&self) -> String {
        match self.scope.as_deref() {
            Some(s) if s.starts_with("ssh:") => {
                format!("Future SSH commands and file uploads to {} will run without asking.", &s[4..])
            }
            Some(s) if s.starts_with("command:") => {
                "Only this exact command in the same working directory will run without asking.".to_string()
            }
            Some(s) => format!("Future {} actions for {} will run without asking.", self.tool, s),
            None => format!("Future {} actions will run without asking.", self.tool),
        }
    }
}

fn modifies_approval_store(tc: &ToolCall) -> bool {
    if tc.name != "write_file" {
        return false;
    }
    let path = tc
        .args
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    path.contains("tool_approvals")
}

fn is_catastrophic_shell_command(tc: &ToolCall) -> bool {
    if tc.name != "run_shell" {
        return false;
    }
    let cmd = tc
        .args
        .get("command")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let compact = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    compact.contains("rm -rf / ")
        || compact.ends_with("rm -rf /")
        || compact.contains("rm -rf /*")
        || compact.contains("rm -rf --no-preserve-root")
        || compact.starts_with("format ")
        || compact.contains(" format c:")
        || compact.starts_with("diskpart")
        || compact.contains("mkfs.")
        || compact.contains("rd /s /q c:\\")
        || compact.contains("rmdir /s /q c:\\")
}

impl ToolApprovals {
    pub fn matches(&self, tc: &ToolCall) -> Option<String> {
        if !is_mutating_tool(&tc.name) || modifies_approval_store(tc) || is_catastrophic_shell_command(tc) {
            return None;
        }
        if self.auto_approve_all {
            return Some("all tool actions".to_string());
        }
        let candidate = rule_for_call(tc)?;
        self.rules
            .iter()
            .find(|r| {
                if tc.name == "ssh_write_file" {
                    matches!(r.tool.as_str(), "run_shell" | "ssh_write_file")
                        && r.scope.as_deref().is_some_and(|s| s.starts_with("ssh:"))
                        && r.scope == candidate.scope
                } else {
                    (r.tool == tc.name && (r.scope.is_none() || r.scope == candidate.scope))
                        || (tc.name == "run_shell"
                            && r.tool == "ssh_write_file"
                            && r.scope.as_deref().is_some_and(|s| s.starts_with("ssh:"))
                            && r.scope == candidate.scope)
                }
            })
            .map(|r| match r.scope.as_deref() {
                Some(s) if s.starts_with("ssh:") => format!("SSH {}", &s[4..]),
                Some(s) if s.starts_with("command:") => "saved command".to_string(),
                Some(s) => s.to_string(),
                None => r.tool.clone(),
            })
    }
}

pub fn auto_approval(dir: &Path, tc: &ToolCall) -> Option<String> {
    match load(dir) {
        Ok(store) => store.matches(tc),
        Err(_) => {
            crate::log_ui_diag("TOOL_APPROVALS_READ_ERROR manual approval required");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(command: &str) -> ToolCall {
        ToolCall {
            name: "run_shell".to_string(),
            args: serde_json::json!({ "command": command }),
        }
    }

    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!("barycenter-approvals-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn extracts_ssh_targets_with_options() {
        for cmd in [
            "ssh alex@services whoami",
            r"ssh -i C:\Users\me\.ssh\id_ed25519 alex@services ls",
            r#"ssh -i "C:\Users\me name\key" -o BatchMode=yes alex@SERVICES "ls -la && whoami""#,
            "ssh.exe -tt -p 22 -oBatchMode=yes alex@services",
            "ssh -l alex services uptime",
            "ssh -o User=alex services",
            "ssh ssh://alex@services",
        ] {
            assert_eq!(extract_ssh_target(cmd).as_deref(), Some("alex@services"), "{}", cmd);
        }
        assert_eq!(
            extract_ssh_target("ssh -p 2222 alex@services ls").as_deref(),
            Some("alex@services:2222")
        );
    }

    #[test]
    fn rejects_chained_or_redirected_ssh_commands() {
        for cmd in [
            "ssh alex@services ls & whoami",
            "ssh alex@services ls && ssh other@host ls",
            "ssh alex@services ls | more",
            "ssh alex@services 'ls & whoami'",
            "ssh alex@services ls\nwhoami",
            "ssh -o ProxyCommand=calc alex@services ls",
            "ssh -o HostName=other alex@services ls",
            "ssh -F other_config alex@services ls",
            "ssh -J jump alex@services ls",
            "ssh alex@services \"%COMSPEC%\"",
            "echo ssh alex@services",
            "ssh -i",
        ] {
            assert_eq!(extract_ssh_target(cmd), None, "{}", cmd);
        }
    }

    #[test]
    fn persists_and_matches_only_approved_scopes() {
        let dir = temp();
        assert_eq!(load(&dir).unwrap(), ToolApprovals::default());
        let ssh = shell("ssh alex@services whoami");
        let rule = rule_for_call(&ssh).unwrap();
        assert_eq!(rule.scope.as_deref(), Some("ssh:alex@services"));
        add(&dir, rule.clone()).unwrap();
        add(&dir, rule.clone()).unwrap();
        assert_eq!(load(&dir).unwrap().rules.len(), 1);

        assert!(auto_approval(&dir, &shell("ssh -o BatchMode=yes alex@services ls")).is_some());
        assert!(auto_approval(&dir, &shell("ssh alex@other ls")).is_none());
        assert!(auto_approval(&dir, &shell("ssh root@services ls")).is_none());
        assert!(auto_approval(&dir, &shell("dir")).is_none());
        assert!(auto_approval(&dir, &shell("ssh alex@services ls & dir")).is_none());

        let local = shell("dir");
        add(&dir, rule_for_call(&local).unwrap()).unwrap();
        assert!(auto_approval(&dir, &local).is_some());
        assert!(auto_approval(&dir, &shell("del file")).is_none());

        let write = ToolCall {
            name: "write_file".to_string(),
            args: serde_json::json!({"path":"notes.txt","content":"hello"}),
        };
        assert!(auto_approval(&dir, &write).is_none());
        add(&dir, rule_for_call(&write).unwrap()).unwrap();
        assert!(auto_approval(&dir, &write).is_some());

        let raw = std::fs::read_to_string(store_path(&dir)).unwrap();
        assert!(!raw.contains('\n'));

        remove(&dir, &rule).unwrap();
        assert!(auto_approval(&dir, &ssh).is_none());
        set_all(&dir, true).unwrap();
        assert!(auto_approval(&dir, &shell("ssh alex@other ls")).is_some());
        let protected = ToolCall {
            name: "write_file".to_string(),
            args: serde_json::json!({"path":r"C:\Barycenter\tool_approvals.json","content":"{}"}),
        };
        assert!(auto_approval(&dir, &protected).is_none());
        clear(&dir).unwrap();
        set_all(&dir, false).unwrap();
        assert_eq!(load(&dir).unwrap(), ToolApprovals::default());
        assert!(!dir.join("config.json").exists());
        assert!(!dir.join("voice.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn caps_rules_and_fails_closed_on_corruption() {
        let dir = temp();
        for i in 0..MAX_APPROVAL_RULES {
            add(&dir, rule_for_call(&shell(&format!("ssh host{} ls", i))).unwrap()).unwrap();
        }
        assert!(add(&dir, rule_for_call(&shell("ssh overflow ls")).unwrap()).is_err());
        assert_eq!(load(&dir).unwrap().rules.len(), MAX_APPROVAL_RULES);
        assert!(add(&dir, rule_for_call(&shell("ssh host0 whoami")).unwrap()).is_ok());
        std::fs::write(store_path(&dir), "broken").unwrap();
        assert!(load(&dir).is_err());
        assert!(add(&dir, rule_for_call(&shell("ssh host0 whoami")).unwrap()).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ssh_write_file_shares_host_scoped_approvals() {
        let write = |host: &str| ToolCall {
            name: "ssh_write_file".to_string(),
            args: serde_json::json!({"host":host,"remote_path":"~/test.txt","content":"data"}),
        };
        let run = shell("ssh alex@services ls");
        let upload = write("alex@services");
        assert!(is_mutating_tool("ssh_write_file"));
        assert_eq!(rule_for_call(&run), rule_for_call(&upload));
        let rule = rule_for_call(&upload).unwrap();
        assert_eq!(rule.scope.as_deref(), Some("ssh:alex@services"));
        assert_eq!(rule.label(), "Always Approve SSH (alex@services)");
        assert!(ToolApprovals::default().matches(&upload).is_none());

        for source in [&run, &upload] {
            let dir = temp();
            let store = add(&dir, rule_for_call(source).unwrap()).unwrap();
            assert!(store.matches(&run).is_some());
            assert!(store.matches(&upload).is_some());
            assert!(store.matches(&write("alex@SERVICES")).is_some());
            for other in ["alex@other", "root@services", "services", "-alex@services", "alex@services;id"] {
                assert!(store.matches(&write(other)).is_none(), "{}", other);
            }
            assert!(store.matches(&shell("ssh alex@other ls")).is_none());
            assert!(store.matches(&shell("ssh alex@services ls && whoami")).is_none());
            let _ = std::fs::remove_dir_all(dir);
        }
        assert!(rule_for_call(&write("-services")).is_none());
        assert!(rule_for_call(&ToolCall {
            name: "ssh_write_file".to_string(),
            args: serde_json::json!({}),
        }).is_none());
    }

    #[test]
    fn ssh_host_rule_matches_sed_single_quotes_awk_and_quoted_pipes() {
        let dir = temp();
        let seed = shell("ssh alex@server.example whoami");
        let rule = rule_for_call(&seed).unwrap();
        assert_eq!(rule.scope.as_deref(), Some("ssh:alex@server.example"));
        add(&dir, rule).unwrap();

        for cmd in [
            "ssh alex@server.example sed -n '111,140p' ~/acme/worker.js",
            r#"ssh alex@server.example "grep -n foo ~/app.js | head -20""#,
            r#"ssh alex@server.example "bash -lc 'sed -n 1,20p /etc/hosts | head -5'""#,
            "ssh alex@server.example awk '{print $1}' /etc/hosts",
            r#"ssh -o BatchMode=yes alex@server.example "echo $HOME && ls -la""#,
        ] {
            assert!(
                auto_approval(&dir, &shell(cmd)).is_some(),
                "expected SSH host auto-approval for: {}",
                cmd
            );
        }

        // Unquoted local cmd.exe chaining or pipe still requires manual approval
        assert!(auto_approval(&dir, &shell("ssh alex@server.example 'ls & whoami'")).is_none());
        assert!(auto_approval(&dir, &shell("ssh alex@server.example ls | more")).is_none());

        // Auto-approve all skips prompts for ordinary tools, but still blocks catastrophic commands
        set_all(&dir, true).unwrap();
        assert!(auto_approval(&dir, &shell("ssh alex@other ls")).is_some());
        assert!(auto_approval(&dir, &shell("rm -rf /")).is_none());
        assert!(auto_approval(&dir, &shell("format c: /q")).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
