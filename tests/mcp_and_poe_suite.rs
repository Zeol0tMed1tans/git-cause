//! Adversarial integration tests for proof-of-evidence note gates, the stdio MCP server,
//! and the idempotent MCP client configuration installer.

use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use git_cause::check::{CheckReport, RiskSignal};
use git_cause::error::{CauseError, Result};
use git_cause::mcp::install::{InstallStatus, McpInstallReport};
use git_cause::mcp::{McpServeOptions, run_stdio_server};
use git_cause::notes::{EvidenceTier, NOTE_SCHEMA_VERSION, NotesListReport, parse_causal_note};
use git_cause::query::FileHistoryReport;
use git_cause::ranking::CauseReport;
use git_cause::types::{CommitId, Confidence};
use serde_json::{Value, json};
use tempfile::TempDir;

struct TestRepo {
    dir: TempDir,
    next_timestamp: i64,
}

impl TestRepo {
    fn new() -> Result<Self> {
        let dir = TempDir::new()?;
        let repo = Self {
            dir,
            next_timestamp: 1_700_100_000,
        };
        repo.git(&["init", "-b", "main"])?;
        repo.git(&["config", "user.name", "Test Author"])?;
        repo.git(&["config", "user.email", "test@example.com"])?;
        repo.git(&["config", "commit.gpgsign", "false"])?;
        Ok(repo)
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.dir.path())
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(CauseError::GitCommandFailed {
                args: args.iter().map(|s| (*s).to_owned()).collect(),
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn write_file(&self, rel: &str, content: &str) -> Result<()> {
        let full = self.dir.path().join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(full, content)?;
        Ok(())
    }

    fn commit(&mut self, message: &str) -> Result<CommitId> {
        self.git(&["add", "-A"])?;
        let ts = format!("{} +0000", self.next_timestamp);
        self.next_timestamp += 60;
        let output = Command::new("git")
            .arg("-C")
            .arg(self.dir.path())
            .env("GIT_AUTHOR_DATE", &ts)
            .env("GIT_COMMITTER_DATE", &ts)
            .env("GIT_AUTHOR_NAME", "Test Author")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test Author")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(["commit", "-q", "-m", message])
            .output()?;
        if !output.status.success() {
            return Err(CauseError::GitCommandFailed {
                args: vec!["commit".to_owned(), message.to_owned()],
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        CommitId::parse(&self.git(&["rev-parse", "HEAD"])?)
    }
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_git-cause")
}

struct MultiCandidateRepo {
    repo: TestRepo,
    root: CommitId,
    bug: CommitId,
    fix: CommitId,
}

fn build_multi_candidate_repo() -> Result<MultiCandidateRepo> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/lib.rs",
        "pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n\npub fn gamma() -> i32 {\n    3\n}\n\npub fn delta() -> i32 {\n    4\n}\n",
    )?;
    let root = repo.commit("init")?;
    repo.write_file(
        "src/lib.rs",
        "pub fn alpha() -> i32 {\n    10\n}\n\npub fn beta() -> i32 {\n    2\n}\n\npub fn gamma() -> i32 {\n    3\n}\n\npub fn delta() -> i32 {\n    4\n}\n",
    )?;
    let _c1 = repo.commit("update alpha")?;
    repo.write_file(
        "src/lib.rs",
        "pub fn alpha() -> i32 {\n    10\n}\n\npub fn beta() -> i32 {\n    20\n}\n\npub fn gamma() -> i32 {\n    3\n}\n\npub fn delta() -> i32 {\n    4\n}\n",
    )?;
    let _c2 = repo.commit("update beta")?;
    repo.write_file(
        "src/lib.rs",
        "pub fn alpha() -> i32 {\n    10\n}\n\npub fn beta() -> i32 {\n    20\n}\n\npub fn gamma() -> i32 {\n    30\n}\n\npub fn delta() -> i32 {\n    4\n}\n",
    )?;
    let _c3 = repo.commit("update gamma")?;
    repo.write_file(
        "src/lib.rs",
        "pub fn alpha() -> i32 {\n    10\n}\n\npub fn beta() -> i32 {\n    20\n}\n\npub fn gamma() -> i32 {\n    30\n}\n\npub fn delta() -> i32 {\n    99\n}\n",
    )?;
    let bug = repo.commit("break delta")?;
    repo.write_file(
        "src/lib.rs",
        "pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n\npub fn gamma() -> i32 {\n    3\n}\n\npub fn delta() -> i32 {\n    4\n}\n",
    )?;
    let fix = repo.commit("restore all values")?;
    Ok(MultiCandidateRepo {
        repo,
        root,
        bug,
        fix,
    })
}

fn build_repro_repo() -> Result<(TestRepo, CommitId, CommitId)> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/a.rs", "pub fn a() -> i32 {\n    1\n}\n")?;
    let _init = repo.commit("init")?;
    repo.write_file("src/a.rs", "pub fn a() -> i32 {\n    9\n}\n")?;
    let bug = repo.commit("break a")?;
    repo.write_file("src/a.rs", "pub fn a() -> i32 {\n    1\n}\n")?;
    let fix = repo.commit("fix a")?;
    Ok((repo, bug, fix))
}

fn drive_rpc(lines: &[String], opts: &McpServeOptions) -> Result<Vec<Value>> {
    let payload = format!("{}\n", lines.join("\n"));
    let mut input = Cursor::new(payload.into_bytes());
    let mut output = Vec::new();
    run_stdio_server(&mut input, &mut output, opts)?;
    let text = String::from_utf8_lossy(&output);
    let mut parsed = Vec::new();
    for line in text.lines() {
        parsed.push(serde_json::from_str::<Value>(line)?);
    }
    Ok(parsed)
}

#[test]
fn evidence_tier_ordering_monotonicity_and_legacy_note_compat() -> Result<()> {
    let chain = [
        EvidenceTier::Abstain,
        EvidenceTier::HeuristicLow,
        EvidenceTier::HeuristicMedium,
        EvidenceTier::LlmAdjudicated,
        EvidenceTier::DeterministicHigh,
        EvidenceTier::VerifiedRevert,
        EvidenceTier::VerifiedBisect,
        EvidenceTier::VerifiedBisectRevert,
    ];
    for pair in chain.windows(2) {
        let (Some(lo), Some(hi)) = (pair.first(), pair.get(1)) else {
            return Err(CauseError::ParseError {
                context: "test",
                detail: "missing pair".to_owned(),
            });
        };
        assert!(lo < hi, "{lo:?} must be < {hi:?}");
    }
    // High confidence with LLM evidence stays DeterministicHigh (no downgrade).
    assert_eq!(
        EvidenceTier::derive(Confidence::High, true, Some("llm")),
        EvidenceTier::DeterministicHigh
    );
    assert_eq!(
        EvidenceTier::derive(Confidence::Medium, true, Some("llm")),
        EvidenceTier::LlmAdjudicated
    );
    assert_eq!(
        EvidenceTier::derive(Confidence::High, true, Some("bisect+revert")),
        EvidenceTier::VerifiedBisectRevert
    );
    assert!(!EvidenceTier::DeterministicHigh.is_repro_verified());
    assert!(EvidenceTier::VerifiedRevert.is_repro_verified());

    // Legacy v1 JSON lacking `evidence_tier` parses and infers the effective tier.
    let id1 = "1".repeat(40);
    let id2 = "2".repeat(40);
    let legacy = format!(
        "{{\"schema_version\":{NOTE_SCHEMA_VERSION},\"fix_commit\":\"{id2}\",\"fix_patch_id\":null,\"fix_subject\":\"fix\",\"fix_author\":\"A\",\"fix_timestamp\":1,\"cause_commit\":\"{id1}\",\"cause_patch_id\":null,\"cause_subject\":\"bug\",\"cause_author\":\"B\",\"cause_timestamp\":0,\"confidence\":\"high\",\"abstain_reason\":null,\"primary_symbol\":null,\"files\":[\"src/a.rs\"],\"is_coarse_squash\":false,\"verified_by\":\"bisect\",\"rationale\":null,\"evidence_summary\":[]}}"
    );
    let note = parse_causal_note(&legacy)?;
    assert_eq!(note.evidence_tier, None);
    assert_eq!(note.effective_evidence_tier(), EvidenceTier::VerifiedBisect);
    Ok(())
}

#[test]
fn save_note_gates_reject_abstain_and_unverified_then_persist_verified() -> Result<()> {
    let (mut repo, bug, fix) = build_repro_repo()?;
    let root = CommitId::parse(&repo.git(&["rev-list", "--max-parents=0", "HEAD"])?)?;

    // Gate flag without --save-note exits 2.
    let usage = Command::new(bin())
        .args(["analyze", fix.as_str(), "--repo"])
        .arg(repo.path())
        .arg("--require-verified")
        .output()?;
    assert_eq!(usage.status.code(), Some(2));

    // Abstain (root commit) + --save-note refuses persistence and exits 3.
    let abstain = Command::new(bin())
        .args(["analyze", root.as_str(), "--repo"])
        .arg(repo.path())
        .args(["--save-note", "--json"])
        .output()?;
    assert_eq!(abstain.status.code(), Some(3));
    let abstain_report: CauseReport = serde_json::from_slice(&abstain.stdout)?;
    assert!(
        abstain_report
            .warnings
            .iter()
            .any(|w| w.contains("note not saved: analysis abstained"))
    );
    assert_eq!(
        repo.git(&["notes", "--ref=cause", "list"])
            .unwrap_or_default(),
        ""
    );

    // Unverified fix + --require-verified refuses persistence without dropping report.
    let rejected = Command::new(bin())
        .args(["analyze", fix.as_str(), "--repo"])
        .arg(repo.path())
        .args(["--save-note", "--require-verified", "--text"])
        .output()?;
    assert_eq!(rejected.status.code(), Some(0));
    let rej_text = String::from_utf8_lossy(&rejected.stdout);
    assert!(rej_text.contains("note not saved: evidence tier"));
    assert!(!rej_text.contains("Saved note :"));
    assert_eq!(
        repo.git(&["notes", "--ref=cause", "list"])
            .unwrap_or_default(),
        ""
    );

    // Confirming with --repro passes --require-verified and persists Evidence-Tier trailer.
    let verified = Command::new(bin())
        .args(["analyze", fix.as_str(), "--repo"])
        .arg(repo.path())
        .args([
            "--repro",
            "grep -q '1' src/a.rs",
            "--save-note",
            "--require-verified",
            "--min-tier",
            "verified-revert",
            "--json",
        ])
        .output()?;
    assert_eq!(verified.status.code(), Some(0));
    let raw_note = repo.git(&["notes", "--ref=cause", "show", fix.as_str()])?;
    assert!(
        raw_note.contains("Evidence-Tier: verified_"),
        "note was: {raw_note}"
    );
    let parsed_note = parse_causal_note(&raw_note)?;
    assert!(parsed_note.effective_evidence_tier().is_repro_verified());

    // Surface tier across history, notes list, and check.
    let hist_out = Command::new(bin())
        .args(["history", "src/a.rs", "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    let hist: FileHistoryReport = serde_json::from_slice(&hist_out.stdout)?;
    assert!(
        hist.entries
            .first()
            .is_some_and(|e| e.evidence_tier.is_repro_verified())
    );

    let list_out = Command::new(bin())
        .args(["notes", "list", "--repo"])
        .arg(repo.path())
        .arg("--text")
        .output()?;
    assert!(String::from_utf8_lossy(&list_out.stdout).contains("[tier:verified_"));

    repo.write_file("src/a.rs", "pub fn a() -> i32 {\n    42\n}\n")?;
    let _follow = repo.commit("refactor: update a")?;
    let check_out = Command::new(bin())
        .args(["check", "HEAD~1..HEAD", "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    let check: CheckReport = serde_json::from_slice(&check_out.stdout)?;
    assert!(check.findings.iter().any(|f| {
        f.signals.iter().any(|s| {
            matches!(s, RiskSignal::PriorFixLine { original_cause, evidence_tier: Some(t), .. }
                if original_cause.as_ref() == Some(&bug) && t.is_repro_verified())
        })
    }));
    Ok(())
}

fn assert_summary_and_errors(resps: &[Value]) {
    let a_sc = resps
        .get(4)
        .and_then(|v| v.pointer("/result/structuredContent"));
    assert_eq!(
        a_sc.and_then(|v| v.get("candidates"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(3)
    );
    assert!(
        a_sc.and_then(|v| v.get("total_candidates"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
            >= 4
    );
    assert!(
        a_sc.and_then(|v| v.pointer("/candidates/0/breakdown"))
            .is_none()
    );
    assert!(
        resps
            .get(5)
            .and_then(|v| v.pointer("/result/structuredContent/candidates/0/breakdown"))
            .is_some()
    );
    assert_eq!(
        resps
            .get(6)
            .and_then(|v| v.pointer("/result/isError"))
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        resps
            .get(7)
            .and_then(|v| v.pointer("/error/code"))
            .and_then(Value::as_i64),
        Some(-32602)
    );
    assert_eq!(
        resps
            .get(8)
            .and_then(|v| v.pointer("/error/code"))
            .and_then(Value::as_i64),
        Some(-32700)
    );
    assert_eq!(
        resps
            .get(9)
            .and_then(|v| v.pointer("/error/code"))
            .and_then(Value::as_i64),
        Some(-32601)
    );
}

#[test]
fn mcp_stdio_protocol_notifications_summary_and_errors() -> Result<()> {
    let multi = build_multi_candidate_repo()?;
    let opts = McpServeOptions {
        default_repo: multi.repo.path().to_path_buf(),
        allow_exec: false,
    };
    let reqs = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"ping"}).to_string(),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/list"}).to_string(),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"git_cause_analyze","arguments":{"rev":multi.fix.as_str()}}}).to_string(),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"git_cause_analyze","arguments":{"rev":multi.fix.as_str(),"explain":true,"top":5}}}).to_string(),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"git_cause_analyze","arguments":{"rev":"nonexistent-rev"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"git_cause_verify","arguments":{"repro":"true"}}}).to_string(),
        "{not-json".to_owned(),
        json!({"jsonrpc":"2.0","id":9,"method":"bogus/method"}).to_string(),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"git_cause_notes","arguments":{"action":"show","rev":"HEAD"}}}).to_string(),
    ];
    let resps = drive_rpc(&reqs, &opts)?;
    assert_eq!(resps.len(), 11);
    assert_eq!(
        resps
            .first()
            .and_then(|v| v.pointer("/result/protocolVersion"))
            .and_then(Value::as_str),
        Some("2025-06-18")
    );
    assert_eq!(
        resps
            .get(1)
            .and_then(|v| v.pointer("/result/protocolVersion"))
            .and_then(Value::as_str),
        Some("2025-03-26")
    );
    assert_eq!(resps.get(2).and_then(|v| v.get("id")), Some(&json!(3)));
    let tool_names: Vec<&str> = resps
        .get(3)
        .and_then(|v| v.pointer("/result/tools"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(tool_names.len(), 6);
    assert!(!tool_names.contains(&"git_cause_verify"));
    assert_summary_and_errors(&resps);
    let show_sc = resps
        .get(10)
        .and_then(|v| v.pointer("/result/structuredContent"));
    assert!(show_sc.is_some_and(Value::is_object));
    assert_eq!(
        show_sc
            .and_then(|v| v.get("found"))
            .and_then(Value::as_bool),
        Some(false)
    );
    let _ = (multi.root, multi.bug);
    Ok(())
}

fn assert_exec_tool_responses(resps: &[Value], bug: &CommitId) {
    assert_eq!(resps.len(), 10);
    assert_eq!(
        resps
            .first()
            .and_then(|v| v.pointer("/result/tools"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(7)
    );
    assert_eq!(
        resps
            .get(1)
            .and_then(|v| v.pointer("/result/structuredContent/defect_commit"))
            .and_then(Value::as_str),
        Some(bug.as_str())
    );
    assert_eq!(
        resps
            .get(2)
            .and_then(|v| v.pointer("/result/structuredContent/note_saved"))
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        resps
            .get(3)
            .and_then(|v| v.pointer("/result/structuredContent/entries"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        resps
            .get(4)
            .and_then(|v| v.pointer("/result/structuredContent/notes"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    assert!(
        resps
            .get(5)
            .and_then(|v| v.pointer("/result/structuredContent/overall_risk"))
            .is_some()
    );
    assert_eq!(
        resps
            .get(6)
            .and_then(|v| v.pointer("/result/structuredContent/mcp_allow_exec"))
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        resps
            .get(6)
            .and_then(|v| v.pointer("/result/structuredContent/notes_count"))
            .and_then(Value::as_u64),
        Some(1)
    );
    assert_eq!(
        resps
            .get(7)
            .and_then(|v| v.pointer("/result/structuredContent/bisect/commit"))
            .and_then(Value::as_str),
        Some(bug.as_str())
    );
    assert_eq!(
        resps
            .get(8)
            .and_then(|v| v.pointer("/error/code"))
            .and_then(Value::as_i64),
        Some(-32600)
    );
    assert_eq!(resps.get(9).and_then(|v| v.get("id")), Some(&json!(9)));
}

#[test]
fn mcp_tools_end_to_end_oversize_guard_and_allow_exec() -> Result<()> {
    let (repo, bug, fix) = build_repro_repo()?;
    let opts = McpServeOptions {
        default_repo: repo.path().to_path_buf(),
        allow_exec: true,
    };
    let oversize = "x".repeat(4 * 1024 * 1024 + 16);
    let reqs = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"git_cause_blame","arguments":{"target":"src/a.rs:2"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"git_cause_analyze","arguments":{"rev":fix.as_str(),"save_note":true}}}).to_string(),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"git_cause_history","arguments":{"file":"src/a.rs"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"git_cause_notes","arguments":{"action":"list"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"git_cause_check","arguments":{"range":"HEAD~1..HEAD"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"git_cause_capabilities","arguments":{}}}).to_string(),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"git_cause_verify","arguments":{"repro":"grep -q '1' src/a.rs","bad":bug.as_str()}}}).to_string(),
        oversize,
        json!({"jsonrpc":"2.0","id":9,"method":"ping"}).to_string(),
    ];
    let resps = drive_rpc(&reqs, &opts)?;
    assert_exec_tool_responses(&resps, &bug);

    // Smoke-test the actual binary `git-cause mcp` over piped stdin/stdout.
    let mut child = Command::new(bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"ping"}))?;
    }
    let out = child.wait_with_output()?;
    assert!(out.status.success());
    let ping_resp: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(ping_resp.get("id"), Some(&json!(1)));
    let _ = NotesListReport {
        schema_version: 1,
        notes: Vec::new(),
    };
    Ok(())
}

#[test]
fn installer_handles_empty_file_sibling_keys_idempotency_and_corrupt_json() -> Result<()> {
    let home = TempDir::new()?;
    let ag_cfg = home.path().join(".gemini/config/mcp_config.json");
    if let Some(parent) = ag_cfg.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&ag_cfg, "")?; // 0-byte file

    let claude_cfg = home.path().join(".claude.json");
    fs::write(
        &claude_cfg,
        "{\n  \"theme\": \"dark\",\n  \"mcpServers\": {\n    \"other\": {\"command\": \"echo\"}\n  }\n}\n",
    )?;

    // Dry-run does not modify either file.
    let dry = Command::new(bin())
        .args([
            "mcp",
            "install",
            "--antigravity",
            "--claude-code",
            "--dry-run",
            "--json",
        ])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    assert!(dry.status.success());
    let dry_rep: McpInstallReport = serde_json::from_slice(&dry.stdout)?;
    assert!(
        dry_rep
            .results
            .iter()
            .all(|r| r.status == InstallStatus::WouldInstall)
    );
    assert_eq!(fs::read_to_string(&ag_cfg)?, "");

    // Real install merges cleanly into both files.
    let first = Command::new(bin())
        .args([
            "mcp",
            "install",
            "--antigravity",
            "--claude-code",
            "--bin",
            "/opt/bin/git-cause",
            "--json",
        ])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    assert!(first.status.success());
    let ag_val: Value = serde_json::from_str(&fs::read_to_string(&ag_cfg)?)?;
    assert_eq!(
        ag_val
            .pointer("/mcpServers/git-cause/command")
            .and_then(Value::as_str),
        Some("/opt/bin/git-cause")
    );
    let cl_val: Value = serde_json::from_str(&fs::read_to_string(&claude_cfg)?)?;
    assert_eq!(cl_val.get("theme").and_then(Value::as_str), Some("dark"));
    assert_eq!(
        cl_val
            .pointer("/mcpServers/other/command")
            .and_then(Value::as_str),
        Some("echo")
    );
    assert!(cl_val.pointer("/mcpServers/git-cause").is_some());

    // Second run is strictly idempotent.
    let second = Command::new(bin())
        .args([
            "mcp",
            "install",
            "--antigravity",
            "--claude-code",
            "--bin",
            "/opt/bin/git-cause",
            "--json",
        ])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    assert!(second.status.success());
    let sec_rep: McpInstallReport = serde_json::from_slice(&second.stdout)?;
    assert!(
        sec_rep
            .results
            .iter()
            .all(|r| r.status == InstallStatus::AlreadyUpToDate)
    );

    // Malformed JSON refuses modification and preserves original bytes.
    let cursor_cfg = home.path().join(".cursor/mcp.json");
    if let Some(parent) = cursor_cfg.parent() {
        fs::create_dir_all(parent)?;
    }
    let broken = "{not valid json";
    fs::write(&cursor_cfg, broken)?;
    let bad = Command::new(bin())
        .args(["mcp", "install", "--cursor", "--json"])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    assert!(!bad.status.success());
    assert_eq!(fs::read_to_string(&cursor_cfg)?, broken);
    Ok(())
}

#[test]
fn installer_handles_vscode_servers_codex_toml_comments_and_status() -> Result<()> {
    let home = TempDir::new()?;
    let proj = TempDir::new()?;

    // VS Code project config uses "servers" and "type": "stdio".
    let vs = Command::new(bin())
        .args(["mcp", "install", "--project"])
        .arg(proj.path())
        .args(["--vscode", "--bin", "/usr/local/bin/git-cause", "--json"])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    assert!(vs.status.success());
    let vs_json: Value =
        serde_json::from_str(&fs::read_to_string(proj.path().join(".vscode/mcp.json"))?)?;
    assert_eq!(
        vs_json
            .pointer("/servers/git-cause/type")
            .and_then(Value::as_str),
        Some("stdio")
    );
    assert_eq!(
        vs_json
            .pointer("/servers/git-cause/command")
            .and_then(Value::as_str),
        Some("/usr/local/bin/git-cause")
    );

    // Codex TOML preserves top comments, following-table comments, and unrelated tables.
    let codex_cfg = home.path().join(".codex/config.toml");
    if let Some(parent) = codex_cfg.parent() {
        fs::create_dir_all(parent)?;
    }
    let initial = "# Global Codex config\n\n[mcp_servers.git-cause]\ncommand = \"/old\"\nargs = [\"mcp\",\"serve\"]\n\n# Keep this model comment\n[model]\ntemperature = 0.2\n";
    fs::write(&codex_cfg, initial)?;

    let upd = Command::new(bin())
        .args([
            "mcp",
            "install",
            "--codex",
            "--bin",
            "/new/git-cause",
            "--json",
        ])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    assert!(upd.status.success());
    let after_upd = fs::read_to_string(&codex_cfg)?;
    assert!(after_upd.contains("# Global Codex config"));
    assert!(after_upd.contains("# Keep this model comment\n[model]\ntemperature = 0.2\n"));
    assert!(after_upd.contains("command = \"/new/git-cause\""));

    let idem = Command::new(bin())
        .args([
            "mcp",
            "install",
            "--codex",
            "--bin",
            "/new/git-cause",
            "--json",
        ])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    let idem_rep: McpInstallReport = serde_json::from_slice(&idem.stdout)?;
    assert_eq!(
        idem_rep.results.first().map(|r| r.status),
        Some(InstallStatus::AlreadyUpToDate)
    );

    let status_on = Command::new(bin())
        .args(["mcp", "status", "--codex", "--json"])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    let on_rep: McpInstallReport = serde_json::from_slice(&status_on.stdout)?;
    assert_eq!(
        on_rep.results.first().map(|r| r.status),
        Some(InstallStatus::Configured)
    );

    let un = Command::new(bin())
        .args(["mcp", "uninstall", "--codex", "--json"])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    assert!(un.status.success());
    let after_un = fs::read_to_string(&codex_cfg)?;
    assert!(!after_un.contains("[mcp_servers.git-cause]"));
    assert!(after_un.contains("# Global Codex config"));
    assert!(after_un.contains("# Keep this model comment\n[model]\ntemperature = 0.2\n"));

    let status_off = Command::new(bin())
        .args(["mcp", "status", "--codex", "--json"])
        .env("GIT_CAUSE_HOME_DIR", home.path())
        .output()?;
    let off_rep: McpInstallReport = serde_json::from_slice(&status_off.stdout)?;
    assert_eq!(
        off_rep.results.first().map(|r| r.status),
        Some(InstallStatus::NotConfigured)
    );
    Ok(())
}
