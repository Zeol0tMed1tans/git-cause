//! Idempotent MCP client configuration installer (`mcp install` / `uninstall` / `status`).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::{CauseError, Result};
use crate::types::REPORT_SCHEMA_VERSION;

/// Supported AI IDE and coding-agent MCP clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpClient {
    /// Antigravity (`~/.gemini/config/mcp_config.json` / `.agents/mcp_config.json`).
    Antigravity,
    /// Claude Code (`~/.claude.json` / `.mcp.json`).
    ClaudeCode,
    /// Claude Desktop (global OS application config only).
    ClaudeDesktop,
    /// Cursor (`~/.cursor/mcp.json` / `.cursor/mcp.json`).
    Cursor,
    /// Windsurf (`~/.codeium/windsurf/mcp_config.json`, global only).
    Windsurf,
    /// Gemini CLI (`~/.gemini/settings.json` / `.gemini/settings.json`).
    Gemini,
    /// VS Code / GitHub Copilot (`mcp.json` with `"servers"` + `"type": "stdio"`).
    VsCode,
    /// `OpenAI` Codex (`~/.codex/config.toml` / `.codex/config.toml`).
    Codex,
}

const ALL_CLIENTS: [McpClient; 8] = [
    McpClient::Antigravity,
    McpClient::ClaudeCode,
    McpClient::ClaudeDesktop,
    McpClient::Cursor,
    McpClient::Windsurf,
    McpClient::Gemini,
    McpClient::VsCode,
    McpClient::Codex,
];

impl McpClient {
    /// Stable lowercase identifier for JSON reports and CLI diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::ClaudeCode => "claude-code",
            Self::ClaudeDesktop => "claude-desktop",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::Gemini => "gemini",
            Self::VsCode => "vscode",
            Self::Codex => "codex",
        }
    }

    const fn json_root_key(self) -> Option<&'static str> {
        match self {
            Self::VsCode => Some("servers"),
            Self::Codex => None,
            _ => Some("mcpServers"),
        }
    }

    const fn include_stdio_type(self) -> bool {
        matches!(self, Self::VsCode)
    }

    fn target_path(
        self,
        scope: &InstallScope,
        home: &Path,
        is_home_override: bool,
    ) -> Option<PathBuf> {
        match scope {
            InstallScope::Project(dir) => match self {
                Self::Antigravity => Some(dir.join(".agents").join("mcp_config.json")),
                Self::ClaudeCode => Some(dir.join(".mcp.json")),
                Self::Cursor => Some(dir.join(".cursor").join("mcp.json")),
                Self::Gemini => Some(dir.join(".gemini").join("settings.json")),
                Self::VsCode => Some(dir.join(".vscode").join("mcp.json")),
                Self::Codex => Some(dir.join(".codex").join("config.toml")),
                Self::ClaudeDesktop | Self::Windsurf => None,
            },
            InstallScope::Global => Some(global_client_path(self, home, is_home_override)),
        }
    }

    fn is_detected(self, path: &Path, home: &Path) -> bool {
        match self {
            Self::ClaudeCode => path.exists() || home.join(".claude").is_dir(),
            Self::Gemini => path.exists(),
            _ => path.exists() || path.parent().is_some_and(Path::is_dir),
        }
    }
}

/// Scope for MCP client configuration changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallScope {
    /// User-global configuration files under the home directory.
    Global,
    /// Project-local configuration files under the given directory.
    Project(PathBuf),
}

/// Operation executed by [`run_install_action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallAction {
    /// Register or update the MCP server entry.
    Install,
    /// Remove the MCP server entry.
    Uninstall,
    /// Inspect current registration status without modifying files.
    Status,
}

impl InstallAction {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Uninstall => "uninstall",
            Self::Status => "status",
        }
    }
}

/// Per-client outcome reported by [`run_install_action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStatus {
    /// Added the server entry to the client config file.
    Installed,
    /// Updated an existing server entry to match current options.
    Updated,
    /// Entry was already present with identical settings.
    AlreadyUpToDate,
    /// Dry-run: entry would be added.
    WouldInstall,
    /// Dry-run: existing entry would be updated.
    WouldUpdate,
    /// Removed the server entry.
    Removed,
    /// Dry-run: entry would be removed.
    WouldRemove,
    /// Server entry is present (for `status`).
    Configured,
    /// Server entry is absent.
    NotConfigured,
    /// Client does not support the requested scope.
    Skipped,
}

impl InstallStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Updated => "updated",
            Self::AlreadyUpToDate => "already_up_to_date",
            Self::WouldInstall => "would_install",
            Self::WouldUpdate => "would_update",
            Self::Removed => "removed",
            Self::WouldRemove => "would_remove",
            Self::Configured => "configured",
            Self::NotConfigured => "not_configured",
            Self::Skipped => "skipped",
        }
    }
}

/// Client target selection flags shared across `install`, `uninstall`, and `status`.
#[derive(Clone, Copy, Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct ClientSelection {
    /// Target all supported clients.
    pub all: bool,
    /// Target Antigravity.
    pub antigravity: bool,
    /// Target Claude Code.
    pub claude_code: bool,
    /// Target Claude Desktop.
    pub claude_desktop: bool,
    /// Target Cursor.
    pub cursor: bool,
    /// Target Windsurf.
    pub windsurf: bool,
    /// Target Gemini CLI.
    pub gemini: bool,
    /// Target VS Code / Copilot.
    pub vscode: bool,
    /// Target `OpenAI` Codex.
    pub codex: bool,
}

impl ClientSelection {
    const fn any_explicit(self) -> bool {
        self.all
            || self.antigravity
            || self.claude_code
            || self.claude_desktop
            || self.cursor
            || self.windsurf
            || self.gemini
            || self.vscode
            || self.codex
    }

    fn explicit_clients(self) -> Vec<McpClient> {
        if self.all {
            return ALL_CLIENTS.to_vec();
        }
        let mut out = Vec::new();
        for (flag, client) in [
            (self.antigravity, McpClient::Antigravity),
            (self.claude_code, McpClient::ClaudeCode),
            (self.claude_desktop, McpClient::ClaudeDesktop),
            (self.cursor, McpClient::Cursor),
            (self.windsurf, McpClient::Windsurf),
            (self.gemini, McpClient::Gemini),
            (self.vscode, McpClient::VsCode),
            (self.codex, McpClient::Codex),
        ] {
            if flag {
                out.push(client);
            }
        }
        out
    }
}

/// Options controlling `git-cause mcp install`, `uninstall`, and `status`.
#[derive(Clone, Debug)]
pub struct McpInstallOptions {
    /// Global or project-local scope.
    pub scope: InstallScope,
    /// Explicitly chosen clients (auto-detected when empty).
    pub clients: ClientSelection,
    /// Optional binary path override written into client configs.
    pub bin: Option<PathBuf>,
    /// Server key name in client configs (default `"git-cause"`).
    pub server_name: String,
    /// Appends `"--allow-exec"` to server args when installing.
    pub allow_exec: bool,
    /// Validates and previews actions without creating or modifying files.
    pub dry_run: bool,
}

/// Per-client result record included in [`McpInstallReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientResult {
    /// Client identifier.
    pub client: String,
    /// Config file path inspected or modified (`None` when skipped for project scope).
    pub path: Option<PathBuf>,
    /// Resulting status.
    pub status: InstallStatus,
    /// Optional note explaining skip or state.
    pub detail: Option<String>,
}

/// Structured output report for `git-cause mcp install`, `uninstall`, and `status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpInstallReport {
    /// JSON report schema version.
    #[serde(default = "crate::types::report_schema_version")]
    pub schema_version: u32,
    /// Action performed (`"install"`, `"uninstall"`, or `"status"`).
    pub action: String,
    /// MCP server name key.
    pub server_name: String,
    /// Executable path configured for the stdio server.
    pub command: String,
    /// Arguments configured after `command`.
    pub args: Vec<String>,
    /// Whether `--dry-run` prevented filesystem writes.
    pub dry_run: bool,
    /// Per-client outcomes.
    pub results: Vec<ClientResult>,
    /// Optional actionable hint (e.g. when no client was auto-detected).
    pub hint: Option<String>,
}

/// Executes `install`, `uninstall`, or `status` across the resolved client config files.
///
/// # Errors
///
/// Returns [`CauseError`] on invalid server names, missing home directory, malformed
/// existing config files, or I/O persistence failures.
pub fn run_install_action(
    action: InstallAction,
    opts: &McpInstallOptions,
) -> Result<McpInstallReport> {
    if opts.server_name.trim().is_empty()
        || opts.server_name.contains('\n')
        || opts.server_name.contains('\r')
    {
        return Err(CauseError::ParseError {
            context: "mcp install",
            detail: format!("invalid server name '{}'", opts.server_name),
        });
    }
    let (home, is_home_override) = resolve_home_dir()?;
    let command = resolve_binary_command(opts.bin.as_deref());
    let mut args = vec!["mcp".to_owned(), "serve".to_owned()];
    if opts.allow_exec {
        args.push("--allow-exec".to_owned());
    }
    let targets = select_targets(action, opts, &home, is_home_override);
    let mut results = Vec::new();
    for client in targets {
        let Some(path) = client.target_path(&opts.scope, &home, is_home_override) else {
            results.push(ClientResult {
                client: client.as_str().to_owned(),
                path: None,
                status: InstallStatus::Skipped,
                detail: Some("client has no project-local config".to_owned()),
            });
            continue;
        };
        let status = match action {
            InstallAction::Install => apply_install(
                client,
                &path,
                &opts.server_name,
                &command,
                &args,
                opts.dry_run,
            )?,
            InstallAction::Uninstall => {
                apply_uninstall(client, &path, &opts.server_name, opts.dry_run)?
            }
            InstallAction::Status => inspect_status(client, &path, &opts.server_name)?,
        };
        results.push(ClientResult {
            client: client.as_str().to_owned(),
            path: Some(path),
            status,
            detail: None,
        });
    }
    let hint = (results.is_empty() && !opts.clients.any_explicit()).then(|| {
        "no supported MCP client configs detected; pass --antigravity, --claude-code, --cursor, --vscode, --codex, or --all"
            .to_owned()
    });
    Ok(McpInstallReport {
        schema_version: REPORT_SCHEMA_VERSION,
        action: action.as_str().to_owned(),
        server_name: opts.server_name.clone(),
        command,
        args,
        dry_run: opts.dry_run,
        results,
        hint,
    })
}

/// Writes an [`McpInstallReport`] in compact single-line JSON or human-readable text.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_install_report(
    out: &mut impl Write,
    report: &McpInstallReport,
    json: bool,
) -> Result<()> {
    if json {
        serde_json::to_writer(&mut *out, report)?;
        writeln!(out)?;
        return Ok(());
    }
    if report.results.is_empty() {
        writeln!(out, "No MCP client targets selected.")?;
    } else {
        for item in &report.results {
            let path_text = item
                .path
                .as_ref()
                .map_or_else(|| "-".to_owned(), |p| p.display().to_string());
            let detail = item
                .detail
                .as_deref()
                .map_or_else(String::new, |d| format!(" — {d}"));
            writeln!(
                out,
                "{:<15} {:<18} {path_text}{detail}",
                item.client,
                item.status.as_str()
            )?;
        }
    }
    if let Some(ref hint) = report.hint {
        writeln!(out, "hint: {hint}")?;
    }
    Ok(())
}

fn select_targets(
    action: InstallAction,
    opts: &McpInstallOptions,
    home: &Path,
    is_home_override: bool,
) -> Vec<McpClient> {
    if opts.clients.any_explicit() {
        return opts.clients.explicit_clients();
    }
    match (&opts.scope, action) {
        (InstallScope::Global, InstallAction::Status) => ALL_CLIENTS.to_vec(),
        (InstallScope::Project(_), InstallAction::Status) => ALL_CLIENTS
            .into_iter()
            .filter(|c| c.target_path(&opts.scope, home, is_home_override).is_some())
            .collect(),
        (InstallScope::Project(_), InstallAction::Install | InstallAction::Uninstall) => {
            vec![McpClient::ClaudeCode]
        }
        (InstallScope::Global, InstallAction::Install | InstallAction::Uninstall) => ALL_CLIENTS
            .into_iter()
            .filter(|c| {
                c.target_path(&opts.scope, home, is_home_override)
                    .is_some_and(|p| c.is_detected(&p, home))
            })
            .collect(),
    }
}

fn resolve_home_dir() -> Result<(PathBuf, bool)> {
    if let Some(override_dir) = std::env::var_os("GIT_CAUSE_HOME_DIR").filter(|v| !v.is_empty()) {
        return Ok((PathBuf::from(override_dir), true));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Ok((PathBuf::from(home), false));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Ok((PathBuf::from(profile), false));
    }
    Err(CauseError::ParseError {
        context: "mcp install",
        detail: "could not determine home directory (set HOME, USERPROFILE, or GIT_CAUSE_HOME_DIR)"
            .to_owned(),
    })
}

fn global_client_path(client: McpClient, home: &Path, is_home_override: bool) -> PathBuf {
    let appdata = resolve_config_root(home, is_home_override);
    match client {
        McpClient::Antigravity => home.join(".gemini").join("config").join("mcp_config.json"),
        McpClient::ClaudeCode => home.join(".claude.json"),
        McpClient::ClaudeDesktop => appdata.join("Claude").join("claude_desktop_config.json"),
        McpClient::Cursor => home.join(".cursor").join("mcp.json"),
        McpClient::Windsurf => home
            .join(".codeium")
            .join("windsurf")
            .join("mcp_config.json"),
        McpClient::Gemini => home.join(".gemini").join("settings.json"),
        McpClient::VsCode => appdata.join("Code").join("User").join("mcp.json"),
        McpClient::Codex => home.join(".codex").join("config.toml"),
    }
}

fn resolve_config_root(home: &Path, is_home_override: bool) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else if cfg!(target_os = "windows") {
        if !is_home_override
            && let Some(dir) = std::env::var_os("APPDATA").filter(|v| !v.is_empty())
        {
            return PathBuf::from(dir);
        }
        home.join("AppData").join("Roaming")
    } else {
        home.join(".config")
    }
}

fn resolve_binary_command(explicit: Option<&Path>) -> String {
    if let Some(bin) = explicit {
        return bin.display().to_string();
    }
    std::env::current_exe()
        .ok()
        .map(|path| fs::canonicalize(&path).unwrap_or(path))
        .map_or_else(|| "git-cause".to_owned(), |path| path.display().to_string())
}

fn read_optional_file(path: &Path) -> Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(fs::read_to_string(path)?))
}

fn parse_json_object(path: &Path, raw: Option<&str>) -> Result<Map<String, Value>> {
    let Some(text) = raw else {
        return Ok(Map::new());
    };
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let parsed: Value = serde_json::from_str(text).map_err(|err| CauseError::ParseError {
        context: "mcp config",
        detail: format!("malformed JSON in {}: {err}", path.display()),
    })?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(CauseError::ParseError {
            context: "mcp config",
            detail: format!("expected top-level JSON object in {}", path.display()),
        }),
    }
}

fn apply_install(
    client: McpClient,
    path: &Path,
    server_name: &str,
    command: &str,
    args: &[String],
    dry_run: bool,
) -> Result<InstallStatus> {
    let raw = read_optional_file(path)?;
    if let Some(root_key) = client.json_root_key() {
        let mut root = parse_json_object(path, raw.as_deref())?;
        let desired = desired_json_entry(client, command, args);
        let existed_entry = match root.get_mut(root_key) {
            None => {
                let mut servers = Map::new();
                servers.insert(server_name.to_owned(), desired);
                root.insert(root_key.to_owned(), Value::Object(servers));
                false
            }
            Some(Value::Object(servers)) => {
                if servers.get(server_name) == Some(&desired) {
                    return Ok(InstallStatus::AlreadyUpToDate);
                }
                servers.insert(server_name.to_owned(), desired).is_some()
            }
            Some(_) => {
                return Err(CauseError::ParseError {
                    context: "mcp config",
                    detail: format!(
                        "expected '{root_key}' to be a JSON object in {}",
                        path.display()
                    ),
                });
            }
        };
        if dry_run {
            return Ok(if existed_entry {
                InstallStatus::WouldUpdate
            } else {
                InstallStatus::WouldInstall
            });
        }
        let mut serialized = serde_json::to_string_pretty(&Value::Object(root))?;
        serialized.push('\n');
        write_file_atomic(path, &serialized)?;
        return Ok(if existed_entry {
            InstallStatus::Updated
        } else {
            InstallStatus::Installed
        });
    }
    let existing = raw.unwrap_or_default();
    let (updated, status) = merge_codex_toml(&existing, server_name, command, args, dry_run);
    if !dry_run && let Some(content) = updated {
        write_file_atomic(path, &content)?;
    }
    Ok(status)
}

fn desired_json_entry(client: McpClient, command: &str, args: &[String]) -> Value {
    let mut entry = Map::new();
    if client.include_stdio_type() {
        entry.insert("type".to_owned(), json!("stdio"));
    }
    entry.insert("command".to_owned(), json!(command));
    entry.insert("args".to_owned(), json!(args));
    Value::Object(entry)
}

fn apply_uninstall(
    client: McpClient,
    path: &Path,
    server_name: &str,
    dry_run: bool,
) -> Result<InstallStatus> {
    let Some(raw) = read_optional_file(path)? else {
        return Ok(InstallStatus::NotConfigured);
    };
    if let Some(root_key) = client.json_root_key() {
        let mut root = parse_json_object(path, Some(&raw))?;
        let removed = match root.get_mut(root_key) {
            None => false,
            Some(Value::Object(servers)) => servers.remove(server_name).is_some(),
            Some(_) => {
                return Err(CauseError::ParseError {
                    context: "mcp config",
                    detail: format!(
                        "expected '{root_key}' to be a JSON object in {}",
                        path.display()
                    ),
                });
            }
        };
        if !removed {
            return Ok(InstallStatus::NotConfigured);
        }
        if dry_run {
            return Ok(InstallStatus::WouldRemove);
        }
        let mut serialized = serde_json::to_string_pretty(&Value::Object(root))?;
        serialized.push('\n');
        write_file_atomic(path, &serialized)?;
        return Ok(InstallStatus::Removed);
    }
    let (updated, status) = remove_codex_toml(&raw, server_name, dry_run);
    if !dry_run && let Some(content) = updated {
        write_file_atomic(path, &content)?;
    }
    Ok(status)
}

fn inspect_status(client: McpClient, path: &Path, server_name: &str) -> Result<InstallStatus> {
    let Some(raw) = read_optional_file(path)? else {
        return Ok(InstallStatus::NotConfigured);
    };
    if let Some(root_key) = client.json_root_key() {
        let root = parse_json_object(path, Some(&raw))?;
        let present = root
            .get(root_key)
            .and_then(Value::as_object)
            .is_some_and(|servers| servers.contains_key(server_name));
        return Ok(if present {
            InstallStatus::Configured
        } else {
            InstallStatus::NotConfigured
        });
    }
    let present = find_codex_section(&split_lines_eol(&raw), server_name).is_some();
    Ok(if present {
        InstallStatus::Configured
    } else {
        InstallStatus::NotConfigured
    })
}

fn split_lines_eol(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

fn is_toml_table_header(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('[') && !trimmed.starts_with("[[") && trimmed.ends_with(']')
}

fn matches_codex_header(line: &str, server_name: &str) -> bool {
    let trimmed = line.trim();
    let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim)
    else {
        return false;
    };
    let Some(rest) = inner.strip_prefix("mcp_servers.") else {
        return false;
    };
    let bare = rest == server_name;
    let quoted = serde_json::to_string(server_name).is_ok_and(|q| rest == q);
    bare || quoted
}

/// Returns `(start_idx, body_end_idx)` where `body_end_idx` stops before any blank/comment
/// lines immediately preceding the next TOML table header so comments stay intact.
fn find_codex_section(lines: &[&str], server_name: &str) -> Option<(usize, usize)> {
    let start = lines
        .iter()
        .position(|line| matches_codex_header(line, server_name))?;
    let mut next_header = lines.len();
    for (idx, line) in lines.iter().enumerate().skip(start + 1) {
        if is_toml_table_header(line) {
            next_header = idx;
            break;
        }
    }
    let mut end = next_header;
    if next_header < lines.len() {
        while end > start + 1 {
            let Some(prev) = lines.get(end - 1) else {
                break;
            };
            let trimmed = prev.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                end -= 1;
            } else {
                break;
            }
        }
    } else {
        while end > start + 1 && lines.get(end - 1).is_some_and(|l| l.trim().is_empty()) {
            end -= 1;
        }
    }
    Some((start, end))
}

fn render_codex_block(server_name: &str, command: &str, args: &[String]) -> String {
    let header_key = if server_name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        server_name.to_owned()
    } else {
        serde_json::to_string(server_name).unwrap_or_else(|_| format!("\"{server_name}\""))
    };
    let cmd_q = serde_json::to_string(command).unwrap_or_else(|_| format!("\"{command}\""));
    let args_q = serde_json::to_string(args).unwrap_or_else(|_| "[\"mcp\",\"serve\"]".to_owned());
    format!("[mcp_servers.{header_key}]\ncommand = {cmd_q}\nargs = {args_q}\n")
}

fn merge_codex_toml(
    existing: &str,
    server_name: &str,
    command: &str,
    args: &[String],
    dry_run: bool,
) -> (Option<String>, InstallStatus) {
    let block = render_codex_block(server_name, command, args);
    let lines = split_lines_eol(existing);
    if let Some((start, end)) = find_codex_section(&lines, server_name) {
        let current_block: String = lines.get(start..end).unwrap_or(&[]).concat();
        if current_block == block || current_block.trim_end() == block.trim_end() {
            return (None, InstallStatus::AlreadyUpToDate);
        }
        if dry_run {
            return (None, InstallStatus::WouldUpdate);
        }
        let mut out = String::new();
        out.push_str(&lines.get(..start).unwrap_or(&[]).concat());
        out.push_str(&block);
        out.push_str(&lines.get(end..).unwrap_or(&[]).concat());
        return (Some(out), InstallStatus::Updated);
    }
    if dry_run {
        return (None, InstallStatus::WouldInstall);
    }
    let mut out = existing.to_owned();
    if !out.trim().is_empty() {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.ends_with("\n\n") {
            out.push('\n');
        }
    } else if !out.is_empty() {
        out.clear();
    }
    out.push_str(&block);
    (Some(out), InstallStatus::Installed)
}

fn remove_codex_toml(
    existing: &str,
    server_name: &str,
    dry_run: bool,
) -> (Option<String>, InstallStatus) {
    let lines = split_lines_eol(existing);
    let Some((start, end)) = find_codex_section(&lines, server_name) else {
        return (None, InstallStatus::NotConfigured);
    };
    if dry_run {
        return (None, InstallStatus::WouldRemove);
    }
    let trim_start = if start > 0
        && lines.get(start - 1).is_some_and(|l| l.trim().is_empty())
        && lines.get(end).is_some_and(|l| l.trim().is_empty())
    {
        start - 1
    } else {
        start
    };
    let mut out = String::new();
    out.push_str(&lines.get(..trim_start).unwrap_or(&[]).concat());
    out.push_str(&lines.get(end..).unwrap_or(&[]).concat());
    (Some(out), InstallStatus::Removed)
}

fn write_file_atomic(path: &Path, content: &str) -> Result<()> {
    let parent = path.parent().ok_or_else(|| CauseError::ParseError {
        context: "mcp config",
        detail: format!("target path '{}' has no parent directory", path.display()),
    })?;
    fs::create_dir_all(parent)?;
    let existing_perms = fs::metadata(path).ok().map(|meta| meta.permissions());
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(content.as_bytes())?;
    tmp.as_file().sync_all()?;
    if let Some(perms) = existing_perms {
        let _ = tmp.as_file().set_permissions(perms);
    }
    tmp.persist(path).map_err(|err| CauseError::Io(err.error))?;
    Ok(())
}
