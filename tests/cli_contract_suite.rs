//! CLI contract tests for agents: `schema_version` envelopes, compact auto-JSON on non-TTY,
//! `--text` override, exit-code taxonomy (0/1/3), and structured JSON error envelopes.

use std::fs;
use std::path::Path;
use std::process::Command;

use git_cause::check::{CheckReport, RiskFinding, RiskLevel, RiskSignal};
use git_cause::error::{CauseError, Result};
use git_cause::notes::NotesListReport;
use git_cause::query::{BlameCauseReport, FileHistoryReport};
use git_cause::ranking::CauseReport;
use git_cause::types::{CommitId, Confidence, REPORT_SCHEMA_VERSION};
use serde_json::Value;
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
            next_timestamp: 1_700_000_000,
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

struct Built {
    repo: TestRepo,
    bug: CommitId,
    fix: CommitId,
}

fn build_bug_fix_repo() -> Result<Built> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/a.rs", "pub fn a() -> i32 {\n    1\n}\n")?;
    let _init = repo.commit("init")?;
    repo.write_file("src/a.rs", "pub fn a() -> i32 {\n    9\n}\n")?;
    let bug = repo.commit("change a to 9")?;
    repo.write_file("src/a.rs", "pub fn a() -> i32 {\n    1\n}\n")?;
    let fix = repo.commit("restore a to 1")?;
    Ok(Built { repo, bug, fix })
}

#[test]
fn schema_and_capabilities_documents_are_machine_readable() -> Result<()> {
    let schema_out = Command::new(bin()).args(["schema", "--json"]).output()?;
    assert!(schema_out.status.success());
    let schema: Value = serde_json::from_slice(&schema_out.stdout)?;
    assert_eq!(
        schema.get("schema_version"),
        Some(&Value::from(REPORT_SCHEMA_VERSION))
    );
    assert_eq!(
        schema
            .get("exit_codes")
            .and_then(|v| v.get("3"))
            .and_then(Value::as_str),
        Some("abstain_or_no_result")
    );
    assert!(
        schema
            .get("commands")
            .and_then(|v| v.get("blame"))
            .and_then(|v| v.get("aliases"))
            .is_some()
    );
    // --json emits compact single-line JSON even when captured (non-TTY).
    let text = String::from_utf8_lossy(&schema_out.stdout);
    assert_eq!(text.trim().lines().count(), 1);

    // Default (no flags, even when piped) stays human-readable: pretty multi-line text.
    let schema_default = Command::new(bin()).arg("schema").output()?;
    assert!(schema_default.status.success());
    let pretty = String::from_utf8_lossy(&schema_default.stdout);
    assert!(pretty.trim().lines().count() > 1);
    let _: Value = serde_json::from_str(&pretty)?;

    // --agent opts into compact single-line JSON.
    let schema_agent = Command::new(bin()).args(["schema", "--agent"]).output()?;
    assert!(schema_agent.status.success());
    assert_eq!(
        String::from_utf8_lossy(&schema_agent.stdout)
            .trim()
            .lines()
            .count(),
        1
    );
    let agent_val: Value = serde_json::from_slice(&schema_agent.stdout)?;
    assert_eq!(
        agent_val.get("schema_version"),
        Some(&Value::from(REPORT_SCHEMA_VERSION))
    );

    // GIT_CAUSE_FORMAT=auto opts into compact JSON only when stdout is not a TTY.
    let schema_env = Command::new(bin())
        .arg("schema")
        .env("GIT_CAUSE_FORMAT", "auto")
        .output()?;
    assert!(schema_env.status.success());
    assert_eq!(
        String::from_utf8_lossy(&schema_env.stdout)
            .trim()
            .lines()
            .count(),
        1
    );
    let _: Value = serde_json::from_slice(&schema_env.stdout)?;

    // --text wins over --agent.
    let schema_text = Command::new(bin())
        .args(["schema", "--agent", "--text"])
        .output()?;
    assert!(schema_text.status.success());
    assert!(
        String::from_utf8_lossy(&schema_text.stdout)
            .trim()
            .lines()
            .count()
            > 1
    );

    let caps_out = Command::new(bin())
        .args(["capabilities", "--json"])
        .output()?;
    assert!(caps_out.status.success());
    let caps: Value = serde_json::from_slice(&caps_out.stdout)?;
    assert_eq!(
        caps.get("schema_version"),
        Some(&Value::from(REPORT_SCHEMA_VERSION))
    );
    assert!(
        caps.get("git_version")
            .and_then(Value::as_str)
            .is_some_and(|v| v.starts_with("git version"))
    );
    assert!(
        caps.get("llm_keys_set")
            .and_then(|v| v.get("ANTHROPIC_API_KEY"))
            .is_some_and(Value::is_boolean)
    );
    assert!(caps.get("languages").and_then(Value::as_array).is_some());
    Ok(())
}

#[test]
fn json_reports_carry_schema_version_and_are_compact() -> Result<()> {
    let built = build_bug_fix_repo()?;
    let repo = built.repo.path();

    let analyze = Command::new(bin())
        .args(["analyze", built.fix.as_str(), "--repo"])
        .arg(repo)
        .args(["--save-note", "--json"])
        .output()?;
    assert!(analyze.status.success());
    assert_eq!(
        String::from_utf8_lossy(&analyze.stdout)
            .trim()
            .lines()
            .count(),
        1
    );
    let report: CauseReport = serde_json::from_slice(&analyze.stdout)?;
    assert_eq!(report.schema_version, REPORT_SCHEMA_VERSION);
    assert_eq!(
        report.candidates.first().map(|c| &c.commit),
        Some(&built.bug)
    );

    let blame = Command::new(bin())
        .args(["blame", "src/a.rs:2", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()?;
    assert!(blame.status.success());
    let blame_report: BlameCauseReport = serde_json::from_slice(&blame.stdout)?;
    assert_eq!(blame_report.schema_version, REPORT_SCHEMA_VERSION);
    assert_eq!(blame_report.defect_commit, Some(built.bug.clone()));

    let history = Command::new(bin())
        .args(["history", "src/a.rs", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()?;
    assert!(history.status.success());
    let history_report: FileHistoryReport = serde_json::from_slice(&history.stdout)?;
    assert_eq!(history_report.schema_version, REPORT_SCHEMA_VERSION);
    assert_eq!(history_report.entries.len(), 1);

    let notes = Command::new(bin())
        .args(["notes", "list", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()?;
    assert!(notes.status.success());
    let notes_report: NotesListReport = serde_json::from_slice(&notes.stdout)?;
    assert_eq!(notes_report.schema_version, REPORT_SCHEMA_VERSION);
    assert_eq!(notes_report.notes.len(), 1);
    Ok(())
}

fn save_note(built: &Built) -> Result<()> {
    let out = Command::new(bin())
        .args(["analyze", built.fix.as_str(), "--repo"])
        .arg(built.repo.path())
        .args(["--save-note", "--json"])
        .output()?;
    assert!(out.status.success());
    Ok(())
}

#[test]
fn piped_default_stays_text_and_agent_flag_selects_json() -> Result<()> {
    let built = build_bug_fix_repo()?;
    save_note(&built)?;
    let repo = built.repo.path();

    // Default when piped (no flags): unchanged human-readable text.
    let default_blame = Command::new(bin())
        .args(["blame", "src/a.rs:2", "--repo"])
        .arg(repo)
        .output()?;
    assert!(default_blame.status.success());
    let text = String::from_utf8_lossy(&default_blame.stdout);
    assert!(text.contains("Location   : src/a.rs:2"), "got: {text}");

    // --agent opts into compact JSON without --json.
    let agent_blame = Command::new(bin())
        .args(["blame", "src/a.rs:2", "--repo"])
        .arg(repo)
        .arg("--agent")
        .output()?;
    assert!(agent_blame.status.success());
    assert_eq!(
        String::from_utf8_lossy(&agent_blame.stdout)
            .trim()
            .lines()
            .count(),
        1
    );
    let report: BlameCauseReport = serde_json::from_slice(&agent_blame.stdout)?;
    assert_eq!(report.line_commit, built.fix);

    // GIT_CAUSE_FORMAT=auto + non-TTY likewise yields JSON.
    let env_blame = Command::new(bin())
        .args(["blame", "src/a.rs:2", "--repo"])
        .arg(repo)
        .env("GIT_CAUSE_FORMAT", "auto")
        .output()?;
    assert!(env_blame.status.success());
    let report: BlameCauseReport = serde_json::from_slice(&env_blame.stdout)?;
    assert_eq!(report.defect_commit, Some(built.bug.clone()));

    // --text overrides --agent.
    let text_blame = Command::new(bin())
        .args(["blame", "src/a.rs:2", "--repo"])
        .arg(repo)
        .args(["--agent", "--text"])
        .output()?;
    assert!(text_blame.status.success());
    assert!(String::from_utf8_lossy(&text_blame.stdout).contains("Location   : src/a.rs:2"));
    Ok(())
}

#[test]
fn exit_code_3_marks_abstain_and_missing_results() -> Result<()> {
    // Root commit has no parent diff -> RootCommit abstain -> exit 3 with valid JSON.
    let mut repo = TestRepo::new()?;
    repo.write_file("src/c.rs", "pub fn c() -> i32 {\n    1\n}\n")?;
    let root = repo.commit("init")?;
    repo.write_file(
        "src/c.rs",
        "// only a comment\npub fn c() -> i32 {\n    1\n}\n",
    )?;
    let _comment_fix = repo.commit("add comment")?;

    let abstain = Command::new(bin())
        .args(["analyze", root.as_str(), "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    assert_eq!(abstain.status.code(), Some(3));
    let report: CauseReport = serde_json::from_slice(&abstain.stdout)?;
    assert_eq!(report.confidence, Confidence::Abstain);

    let no_note = Command::new(bin())
        .args(["notes", "show", "HEAD", "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    assert_eq!(no_note.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&no_note.stdout).trim(), "null");

    let empty_list = Command::new(bin())
        .args(["notes", "list", "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    assert_eq!(empty_list.status.code(), Some(3));
    let list: NotesListReport = serde_json::from_slice(&empty_list.stdout)?;
    assert_eq!(list.notes.len(), 0);

    let empty_history = Command::new(bin())
        .args(["history", "src/c.rs", "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    assert_eq!(empty_history.status.code(), Some(3));

    let unattributed_blame = Command::new(bin())
        .args(["blame", "src/c.rs:2", "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    assert_eq!(unattributed_blame.status.code(), Some(3));
    Ok(())
}

#[test]
fn errors_use_structured_json_envelope_in_json_mode() -> Result<()> {
    let built = build_bug_fix_repo()?;
    let repo = built.repo.path();

    let bad_rev = Command::new(bin())
        .args(["analyze", "definitely-not-a-rev", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()?;
    assert_eq!(bad_rev.status.code(), Some(1));
    let envelope: Value = serde_json::from_slice(&bad_rev.stderr)?;
    let err = envelope
        .get("error")
        .ok_or_else(|| CauseError::ParseError {
            context: "error envelope",
            detail: "missing 'error' object".to_owned(),
        })?;
    assert_eq!(
        err.get("code").and_then(Value::as_str),
        Some("git_command_failed")
    );
    assert!(err.get("message").and_then(Value::as_str).is_some());
    assert!(err.get("hint").is_some());

    let bad_spec = Command::new(bin())
        .args(["blame", "src/a.rs:notanumber", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()?;
    assert_eq!(bad_spec.status.code(), Some(1));
    let envelope: Value = serde_json::from_slice(&bad_spec.stderr)?;
    assert_eq!(
        envelope
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str),
        Some("parse_error")
    );
    Ok(())
}

#[test]
fn why_alias_quiet_flag_and_saved_note_confirmation() -> Result<()> {
    let built = build_bug_fix_repo()?;
    save_note(&built)?;
    let repo = built.repo.path();

    let why = Command::new(bin())
        .args(["why", "src/a.rs:2", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()?;
    assert!(why.status.success());
    let report: BlameCauseReport = serde_json::from_slice(&why.stdout)?;
    assert_eq!(report.line_commit, built.fix);

    let loud = Command::new(bin())
        .args(["analyze", built.fix.as_str(), "--repo"])
        .arg(repo)
        .args(["--save-note", "--text"])
        .output()?;
    assert!(loud.status.success());
    assert!(String::from_utf8_lossy(&loud.stdout).contains("Saved note : refs/notes/cause"));

    let quiet = Command::new(bin())
        .args(["analyze", built.fix.as_str(), "--repo"])
        .arg(repo)
        .args(["--save-note", "--text", "--quiet"])
        .output()?;
    assert!(quiet.status.success());
    assert!(!String::from_utf8_lossy(&quiet.stdout).contains("Saved note :"));
    Ok(())
}

#[test]
fn usage_errors_emit_exit_2_and_json_envelope_when_requested() -> Result<()> {
    let help = Command::new(bin()).arg("--help").output()?;
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("git-cause"));

    let bad_agent = Command::new(bin())
        .args(["analyze", "--not-a-flag", "--agent"])
        .output()?;
    assert_eq!(bad_agent.status.code(), Some(2));
    let envelope: Value = serde_json::from_slice(&bad_agent.stderr)?;
    assert_eq!(
        envelope
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str),
        Some("usage_error")
    );
    assert!(
        envelope
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty())
    );
    assert!(
        envelope
            .get("error")
            .and_then(|e| e.get("hint"))
            .and_then(Value::as_str)
            .is_some()
    );

    let bad_json = Command::new(bin())
        .args(["bogus-subcommand", "--json"])
        .output()?;
    assert_eq!(bad_json.status.code(), Some(2));
    let env_json: Value = serde_json::from_slice(&bad_json.stderr)?;
    assert_eq!(
        env_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str),
        Some("usage_error")
    );

    // --text overrides --agent even on clap usage errors.
    let bad_text = Command::new(bin())
        .args(["analyze", "--not-a-flag", "--agent", "--text"])
        .output()?;
    assert_eq!(bad_text.status.code(), Some(2));
    assert!(serde_json::from_slice::<Value>(&bad_text.stderr).is_err());

    // Flags after `--` are positional values, not format switches.
    let after_double_dash = Command::new(bin())
        .args(["analyze", "--not-a-flag", "--agent", "--", "--text"])
        .output()?;
    assert_eq!(after_double_dash.status.code(), Some(2));
    let dd_envelope: Value = serde_json::from_slice(&after_double_dash.stderr)?;
    assert_eq!(
        dd_envelope
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str),
        Some("usage_error")
    );
    Ok(())
}

#[test]
fn check_and_risk_flag_notes_unrecorded_fixes_and_exit_4() -> Result<()> {
    // 1. Clean diff with no notes and no fix commits exits 0 even with --fail-on low.
    let mut clean_repo = TestRepo::new()?;
    clean_repo.write_file("src/clean.rs", "pub fn ok() -> i32 {\n    1\n}\n")?;
    let _c1 = clean_repo.commit("init clean module")?;
    clean_repo.write_file("src/clean.rs", "pub fn ok() -> i32 {\n    2\n}\n")?;
    let _c2 = clean_repo.commit("feat: update constant")?;

    let clean = Command::new(bin())
        .args(["check", "HEAD~1..HEAD", "--repo"])
        .arg(clean_repo.path())
        .args(["--fail-on", "low", "--agent"])
        .output()?;
    assert_eq!(clean.status.code(), Some(0));
    let clean_report: CheckReport = serde_json::from_slice(&clean.stdout)?;
    assert_eq!(clean_report.overall_risk, RiskLevel::None);
    assert_eq!(clean_report.findings, vec![]);

    // 2. Recorded note on prior fix commit flags PriorFixLine and triggers exit 4.
    let mut built = build_bug_fix_repo()?;
    save_note(&built)?;
    built
        .repo
        .write_file("src/a.rs", "pub fn a() -> i32 {\n    42\n}\n")?;
    let _followup = built.repo.commit("refactor: adjust return value")?;

    let noted_ok = Command::new(bin())
        .args(["check", "HEAD~1..HEAD", "--repo"])
        .arg(built.repo.path())
        .arg("--agent")
        .output()?;
    assert_eq!(noted_ok.status.code(), Some(0));
    let noted_report: CheckReport = serde_json::from_slice(&noted_ok.stdout)?;
    assert!(noted_report.overall_risk >= RiskLevel::Medium);
    assert!(noted_report.findings.iter().any(|f| {
        f.signals.iter().any(|s| {
            matches!(s, RiskSignal::PriorFixLine { fix_commit, original_cause, .. }
                if fix_commit == &built.fix && original_cause.as_ref() == Some(&built.bug))
        })
    }));

    let noted_fail = Command::new(bin())
        .args(["check", "HEAD~1..HEAD", "--repo"])
        .arg(built.repo.path())
        .args(["--fail-on", "medium", "--agent"])
        .output()?;
    assert_eq!(noted_fail.status.code(), Some(4));

    // 3. Zero-notes repo touching an unrecorded `fix:` commit flags it and --trace fills cause.
    let mut unnoted = TestRepo::new()?;
    unnoted.write_file("src/calc.rs", "pub fn calc() -> i32 {\n    10\n}\n")?;
    let _u_init = unnoted.commit("init calc")?;
    unnoted.write_file("src/calc.rs", "pub fn calc() -> i32 {\n    0\n}\n")?;
    let u_bug = unnoted.commit("change calc default")?;
    unnoted.write_file("src/calc.rs", "pub fn calc() -> i32 {\n    10\n}\n")?;
    let u_fix = unnoted.commit("fix: restore calc default")?;
    unnoted.write_file("src/calc.rs", "pub fn calc() -> i32 {\n    20\n}\n")?;
    let _u_pr = unnoted.commit("refactor: tune calc")?;

    let unnoted_out = Command::new(bin())
        .args(["risk", "HEAD~1..HEAD", "--repo"])
        .arg(unnoted.path())
        .args(["--trace", "--fail-on", "low", "--agent"])
        .output()?;
    assert_eq!(unnoted_out.status.code(), Some(4));
    let unnoted_report: CheckReport = serde_json::from_slice(&unnoted_out.stdout)?;
    assert!(unnoted_report.findings.iter().any(|f| {
        f.signals.iter().any(|s| {
            matches!(s, RiskSignal::UnrecordedFixCommitTouch { fix_commit, traced_cause, .. }
                if fix_commit == &u_fix && traced_cause.as_ref() == Some(&u_bug))
        })
    }));
    Ok(())
}

fn build_hotspot_note_repo() -> Result<Built> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/a.rs",
        "pub fn a() -> i32 {\n    1\n}\n\npub fn b() -> i32 {\n    2\n}\n",
    )?;
    let _init = repo.commit("init")?;
    repo.write_file(
        "src/a.rs",
        "pub fn a() -> i32 {\n    9\n}\n\npub fn b() -> i32 {\n    2\n}\n\npub fn c() -> i32 {\n    0\n}\n",
    )?;
    let bug = repo.commit("change a and add c")?;
    repo.write_file(
        "src/a.rs",
        "pub fn a() -> i32 {\n    1\n}\n\npub fn b() -> i32 {\n    2\n}\n\npub fn c() -> i32 {\n    0\n}\n",
    )?;
    let fix = repo.commit("restore a to 1")?;
    let built = Built { repo, bug, fix };
    save_note(&built)?;
    Ok(built)
}

fn only_finding(report: &CheckReport) -> Result<&RiskFinding> {
    assert_eq!(report.findings.len(), 1, "expected exactly one finding");
    report
        .findings
        .first()
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing finding".to_owned(),
        })
}

fn only_signal(finding: &RiskFinding) -> Result<&RiskSignal> {
    assert_eq!(finding.signals.len(), 1, "expected exactly one signal");
    finding
        .signals
        .first()
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing signal".to_owned(),
        })
}

fn run_check_agent(repo: &TestRepo, extra: &[&str]) -> Result<std::process::Output> {
    Command::new(bin())
        .args(["check", "HEAD~1..HEAD", "--repo"])
        .arg(repo.path())
        .args(extra)
        .output()
        .map_err(CauseError::from)
}

#[test]
fn check_signals_cover_hotspot_defect_origin_and_thresholds() -> Result<()> {
    let mut built = build_hotspot_note_repo()?;

    // 1. Editing the signature line (from `init`) inside hotspot symbol `a` flags only the hotspot.
    built.repo.write_file(
        "src/a.rs",
        "pub fn a() -> i64 {\n    1\n}\n\npub fn b() -> i32 {\n    2\n}\n\npub fn c() -> i32 {\n    0\n}\n",
    )?;
    let _sig = built.repo.commit("refactor: widen a return type")?;
    let hotspot = run_check_agent(&built.repo, &["--agent"])?;
    assert_eq!(hotspot.status.code(), Some(0));
    let hotspot_report: CheckReport = serde_json::from_slice(&hotspot.stdout)?;
    assert_eq!(hotspot_report.overall_risk, RiskLevel::Medium);
    assert_eq!(hotspot_report.files_checked, 1);
    assert_eq!(hotspot_report.hunks_checked, 1);
    let hotspot_finding = only_finding(&hotspot_report)?;
    assert_eq!(hotspot_finding.symbol.as_deref(), Some("a"));
    assert!(matches!(
        only_signal(hotspot_finding)?,
        RiskSignal::HotspotSymbol { symbol, defect_count: 1, recent_fixes }
            if symbol == "a" && recent_fixes.contains(&built.fix)
    ));
    // A lone hotspot (0.35) fails `--fail-on medium` but not `--fail-on high`.
    for (threshold, expected) in [("medium", 4), ("high", 0)] {
        let out = run_check_agent(&built.repo, &["--fail-on", threshold, "--agent"])?;
        assert_eq!(out.status.code(), Some(expected), "threshold {threshold}");
    }

    // 2. Editing a line introduced by the recorded defect origin flags KnownDefectOrigin only.
    built.repo.write_file(
        "src/a.rs",
        "pub fn a() -> i64 {\n    1\n}\n\npub fn b() -> i32 {\n    2\n}\n\npub fn c() -> i32 {\n    5\n}\n",
    )?;
    let _tune_c = built.repo.commit("feat: tune c body")?;
    let origin = run_check_agent(&built.repo, &["--fail-on", "high", "--agent"])?;
    assert_eq!(origin.status.code(), Some(0));
    let origin_report: CheckReport = serde_json::from_slice(&origin.stdout)?;
    assert_eq!(origin_report.overall_risk, RiskLevel::Medium);
    let origin_finding = only_finding(&origin_report)?;
    assert_eq!(origin_finding.symbol.as_deref(), Some("c"));
    assert_eq!(origin_finding.lines.start().get(), 10);
    assert_eq!(origin_finding.lines.end().get(), 10);
    assert!(matches!(
        only_signal(origin_finding)?,
        RiskSignal::KnownDefectOrigin { cause_commit, recorded_fixes, .. }
            if cause_commit == &built.bug && recorded_fixes.contains(&built.fix)
    ));
    let origin_medium = run_check_agent(&built.repo, &["--fail-on", "medium", "--agent"])?;
    assert_eq!(origin_medium.status.code(), Some(4));
    Ok(())
}

#[test]
fn check_flags_stacked_pure_addition_and_file_deletion() -> Result<()> {
    let mut built = build_hotspot_note_repo()?;

    // 3. A pure addition adjacent to a prior fix line stacks hotspot + prior-fix signals to High.
    built.repo.write_file(
        "src/a.rs",
        "pub fn a() -> i32 {\n    1\n    // note\n}\n\npub fn b() -> i32 {\n    2\n}\n\npub fn c() -> i32 {\n    0\n}\n",
    )?;
    let _note = built.repo.commit("docs: annotate a")?;
    let stacked = run_check_agent(&built.repo, &["--fail-on", "high", "--agent"])?;
    assert_eq!(stacked.status.code(), Some(4));
    let stacked_report: CheckReport = serde_json::from_slice(&stacked.stdout)?;
    assert_eq!(stacked_report.overall_risk, RiskLevel::High);
    assert!(stacked_report.risk_score.get() > 0.6);
    let stacked_finding = only_finding(&stacked_report)?;
    assert_eq!(stacked_finding.lines.start().get(), 1);
    assert_eq!(stacked_finding.lines.end().get(), 3);
    assert!(stacked_finding.signals.iter().any(
        |s| matches!(s, RiskSignal::PriorFixLine { fix_commit, .. } if fix_commit == &built.fix)
    ));
    assert!(
        stacked_finding
            .signals
            .iter()
            .any(|s| matches!(s, RiskSignal::HotspotSymbol { .. }))
    );

    // 4. Deleting the file flags every prior signal on the deleted hunk without erroring.
    built.repo.git(&["rm", "-q", "src/a.rs"])?;
    let _rm = built.repo.commit("refactor: remove a")?;
    let deleted = run_check_agent(&built.repo, &["--agent"])?;
    assert_eq!(deleted.status.code(), Some(0));
    let deleted_report: CheckReport = serde_json::from_slice(&deleted.stdout)?;
    assert_eq!(deleted_report.overall_risk, RiskLevel::High);
    let deleted_finding = only_finding(&deleted_report)?;
    assert!(
        deleted_finding
            .signals
            .iter()
            .any(|s| matches!(s, RiskSignal::PriorFixLine { .. }))
    );
    assert!(
        deleted_finding
            .signals
            .iter()
            .any(|s| matches!(s, RiskSignal::KnownDefectOrigin { .. }))
    );
    assert!(
        deleted_finding
            .signals
            .iter()
            .any(|s| matches!(s, RiskSignal::HotspotSymbol { .. }))
    );
    Ok(())
}

#[test]
fn check_range_syntax_root_commit_and_renamed_files() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/f.rs", "pub fn f() -> i32 {\n    1\n}\n")?;
    let init = repo.commit("init")?;
    repo.git(&["switch", "-c", "side"])?;
    repo.write_file("src/f.rs", "pub fn f() -> i32 {\n    2\n}\n")?;
    let side = repo.commit("feat: side change")?;
    repo.git(&["switch", "main"])?;
    repo.write_file("src/f.rs", "pub fn f() -> i32 {\n    3\n}\n")?;
    let main_tip = repo.commit("feat: main tweak")?;

    // `A...B` resolves the merge base (init) and checks the side branch diff against it.
    let three_dot = Command::new(bin())
        .args(["check", "main...side", "--repo"])
        .arg(repo.path())
        .arg("--agent")
        .output()?;
    assert_eq!(three_dot.status.code(), Some(0));
    let three_report: CheckReport = serde_json::from_slice(&three_dot.stdout)?;
    assert_eq!(three_report.base_commit, init);
    assert_eq!(three_report.head_commit, side);
    assert_eq!(three_report.files_checked, 1);
    assert_eq!(three_report.hunks_checked, 1);

    // `HEAD~1..` (omitted right side) defaults to `HEAD`.
    let open_right = Command::new(bin())
        .args(["check", "HEAD~1..", "--repo"])
        .arg(repo.path())
        .arg("--agent")
        .output()?;
    assert_eq!(open_right.status.code(), Some(0));
    let open_report: CheckReport = serde_json::from_slice(&open_right.stdout)?;
    assert_eq!(open_report.base_commit, init);
    assert_eq!(open_report.head_commit, main_tip);
    assert_eq!(open_report.hunks_checked, 1);

    // A single root commit has nothing to diff; warn and exit 0 even with --fail-on low.
    let root = Command::new(bin())
        .args(["check", init.as_str(), "--repo"])
        .arg(repo.path())
        .args(["--fail-on", "low", "--agent"])
        .output()?;
    assert_eq!(root.status.code(), Some(0));
    let root_report: CheckReport = serde_json::from_slice(&root.stdout)?;
    assert_eq!(root_report.overall_risk, RiskLevel::None);
    assert_eq!(root_report.files_checked, 0);
    assert_eq!(root_report.warnings.len(), 1);
    assert!(
        root_report
            .warnings
            .first()
            .is_some_and(|w| w.contains("root commit"))
    );

    // Rename + edit is checked against the pre-image path without error.
    repo.git(&["mv", "src/f.rs", "src/f2.rs"])?;
    repo.write_file("src/f2.rs", "pub fn f() -> i32 {\n    4\n}\n")?;
    let _moved = repo.commit("refactor: rename f")?;
    let renamed = Command::new(bin())
        .args(["check", "HEAD~1..HEAD", "--repo"])
        .arg(repo.path())
        .arg("--agent")
        .output()?;
    assert_eq!(renamed.status.code(), Some(0));
    let renamed_report: CheckReport = serde_json::from_slice(&renamed.stdout)?;
    assert_eq!(renamed_report.files_checked, 1);
    assert_eq!(renamed_report.hunks_checked, 1);
    assert_eq!(renamed_report.findings, vec![]);

    // Invalid `--fail-on` value is a usage error (exit 2) with a JSON envelope.
    let bad = Command::new(bin())
        .args(["check", "HEAD~1..HEAD", "--repo"])
        .arg(repo.path())
        .args(["--fail-on", "extreme", "--agent"])
        .output()?;
    assert_eq!(bad.status.code(), Some(2));
    Ok(())
}

#[test]
fn bench_diagnose_emits_diagnostics_opt_in() -> Result<()> {
    let built = build_bug_fix_repo()?;
    let manifest_dir = tempfile::TempDir::new()?;
    let manifest_path = manifest_dir.path().join("m.json");
    let manifest = serde_json::json!([{
        "id": "diag-1",
        "fix_commit": built.fix.as_str(),
        "expected_causes": [built.bug.as_str()]
    }]);
    fs::write(&manifest_path, serde_json::to_string(&manifest)?)?;

    let default_out = Command::new(bin())
        .args(["bench", "--repo"])
        .arg(built.repo.path())
        .arg("--manifest")
        .arg(&manifest_path)
        .arg("--json")
        .output()?;
    assert!(default_out.status.success());
    let default_val: Value = serde_json::from_slice(&default_out.stdout)?;
    assert!(
        default_val
            .get("cases")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("diagnostics"))
            .is_none()
    );

    let diag_out = Command::new(bin())
        .args(["bench", "--repo"])
        .arg(built.repo.path())
        .arg("--manifest")
        .arg(&manifest_path)
        .args(["--diagnose", "--json"])
        .output()?;
    assert!(diag_out.status.success());
    let diag_val: Value = serde_json::from_slice(&diag_out.stdout)?;
    assert!(
        diag_val
            .get("cases")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("diagnostics"))
            .and_then(|d| d.get("candidate_count"))
            .and_then(Value::as_u64)
            .is_some_and(|n| n >= 1)
    );
    Ok(())
}
