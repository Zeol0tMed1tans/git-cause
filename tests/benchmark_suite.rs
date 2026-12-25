//! Adversarial integration tests and head-to-head benchmark against plain `git blame`.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use git_cause::baseline::baseline_blame;
use git_cause::candidates::{CandidateConfig, EvidenceKind};
use git_cause::error::{CauseError, Result};
use git_cause::eval::{
    BenchmarkCase, CaseOutcome, evaluate_benchmark, mine_benchmark_cases,
    mine_benchmark_cases_filtered,
};
use git_cause::git::{CachingGit, CliGit, GitRepo};
use git_cause::ranking::analyze_commit;
use git_cause::types::{AbstainReason, CommitId, Confidence};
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

    fn rename_file(&self, from: &str, to: &str) -> Result<()> {
        let dest = self.dir.path().join(to);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        self.git(&["mv", from, to])?;
        Ok(())
    }

    fn commit(&mut self, message: &str) -> Result<CommitId> {
        self.git(&["add", "-A"])?;
        self.commit_raw(message, false)
    }

    fn commit_empty(&mut self, message: &str) -> Result<CommitId> {
        self.commit_raw(message, true)
    }

    fn commit_raw(&mut self, message: &str, allow_empty: bool) -> Result<CommitId> {
        let ts = format!("{} +0000", self.next_timestamp);
        self.next_timestamp += 60;
        let mut args = vec!["commit", "-q", "-m", message];
        if allow_empty {
            args.push("--allow-empty");
        }
        let output = Command::new("git")
            .arg("-C")
            .arg(self.dir.path())
            .env("GIT_AUTHOR_DATE", &ts)
            .env("GIT_COMMITTER_DATE", &ts)
            .env("GIT_AUTHOR_NAME", "Test Author")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test Author")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(CauseError::GitCommandFailed {
                args: vec!["commit".to_owned(), message.to_owned()],
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        let sha = self.git(&["rev-parse", "HEAD"])?;
        CommitId::parse(&sha)
    }

    fn client(&self) -> CachingGit<CliGit> {
        CachingGit::new(CliGit::new(self.dir.path()))
    }
}

fn top1_id(report: &git_cause::ranking::CauseReport) -> Option<&CommitId> {
    report.candidates.first().map(|c| &c.commit)
}

#[test]
fn scenario_01_classic_rust_single_line_fix() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/math.rs",
        "pub fn clamp_max(val: i32, max: i32) -> i32 {\n    if val > max {\n        max\n    } else {\n        val\n    }\n}\n",
    )?;
    let _init = repo.commit("init math")?;

    repo.write_file(
        "src/math.rs",
        "pub fn clamp_max(val: i32, max: i32) -> i32 {\n    if val >= max {\n        max + 1\n    } else {\n        val\n    }\n}\n",
    )?;
    let bug = repo.commit("tweak clamp boundary")?;

    repo.write_file(
        "src/math.rs",
        "pub fn clamp_max(val: i32, max: i32) -> i32 {\n    if val >= max {\n        max\n    } else {\n        val\n    }\n}\n",
    )?;
    let fix = repo.commit("fix off-by-one in clamp")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    let blame = baseline_blame(&git, fix.as_str())?;

    assert_eq!(top1_id(&report), Some(&bug));
    assert_eq!(blame.candidates.first(), Some(&bug));
    assert_eq!(report.confidence, Confidence::High);
    Ok(())
}

#[test]
fn scenario_02_pure_addition_rust_guard_fix() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/lib.rs",
        "pub fn greet(name: &str) -> String {\n    format!(\"hi {name}\")\n}\n",
    )?;
    let _init = repo.commit("init lib")?;

    repo.write_file(
        "src/lib.rs",
        "pub fn greet(name: &str) -> String {\n    format!(\"hi {name}\")\n}\n\npub fn divide(a: i32, b: i32) -> Option<i32> {\n    Some(a / b)\n}\n",
    )?;
    let bug = repo.commit("add divide helper")?;

    repo.write_file(
        "src/lib.rs",
        "pub fn greet(name: &str) -> String {\n    format!(\"hi {name}\")\n}\n\npub fn divide(a: i32, b: i32) -> Option<i32> {\n    if b == 0 {\n        return None;\n    }\n    Some(a / b)\n}\n",
    )?;
    let fix = repo.commit("guard division by zero")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    let blame = baseline_blame(&git, fix.as_str())?;

    assert!(blame.had_no_deleted_lines);
    assert_eq!(blame.candidates, [] as [CommitId; 0]);
    assert!(report.fix_profile.pure_addition_only);
    assert_eq!(top1_id(&report), Some(&bug));
    assert_ne!(report.confidence, Confidence::Abstain);
    Ok(())
}

#[test]
fn scenario_03_rustfmt_sweep_peel_through() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/calc.rs",
        "pub fn discount(price: i32, pct: i32) -> i32 {\n    price - (price * pct / 100)\n}\n",
    )?;
    let _init = repo.commit("init calc")?;

    repo.write_file(
        "src/calc.rs",
        "pub fn discount(price: i32, pct: i32) -> i32 {\n    price + (price * pct / 100)\n}\n",
    )?;
    let bug = repo.commit("adjust discount formula")?;

    repo.write_file(
        "src/calc.rs",
        "pub fn discount(\n    price: i32,\n    pct: i32,\n) -> i32 {\n    price\n        + (price * pct / 100)\n}\n",
    )?;
    let reformat = repo.commit("style: run rustfmt")?;

    repo.write_file(
        "src/calc.rs",
        "pub fn discount(\n    price: i32,\n    pct: i32,\n) -> i32 {\n    price\n        - (price * pct / 100)\n}\n",
    )?;
    let fix = repo.commit("fix discount sign")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    let blame = baseline_blame(&git, fix.as_str())?;

    assert_eq!(blame.candidates.first(), Some(&reformat));
    assert_eq!(top1_id(&report), Some(&bug));
    assert!(report.candidates.first().is_some_and(|c| {
        c.evidence
            .iter()
            .any(|e| matches!(e.kind, EvidenceKind::BlamePeeledThroughCosmetic { .. }))
    }));
    Ok(())
}

#[test]
fn scenario_04_inline_comment_peel_through() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/rate.rs",
        "pub fn timeout_ms(secs: u64) -> u64 {\n    let factor = 1000;\n    secs * factor\n}\n",
    )?;
    let _init = repo.commit("init rate")?;

    repo.write_file(
        "src/rate.rs",
        "pub fn timeout_ms(secs: u64) -> u64 {\n    let factor = 100;\n    secs * factor\n}\n",
    )?;
    let bug = repo.commit("change timeout factor")?;

    repo.write_file(
        "src/rate.rs",
        "pub fn timeout_ms(secs: u64) -> u64 {\n    let factor = 100; // temporary tuning\n    secs * factor\n}\n",
    )?;
    let comment = repo.commit("docs: explain timeout factor")?;

    repo.write_file(
        "src/rate.rs",
        "pub fn timeout_ms(secs: u64) -> u64 {\n    let factor = 1000; // temporary tuning\n    secs * factor\n}\n",
    )?;
    let fix = repo.commit("fix timeout factor")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    let blame = baseline_blame(&git, fix.as_str())?;

    assert_eq!(blame.candidates.first(), Some(&comment));
    assert_eq!(top1_id(&report), Some(&bug));
    Ok(())
}

#[test]
fn scenario_05_tracks_across_git_mv_rename() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/parser.rs",
        "pub fn parse_port(raw: &str) -> u16 {\n    raw.parse::<u16>().unwrap_or(80)\n}\n",
    )?;
    let _init = repo.commit("init parser")?;

    repo.write_file(
        "src/parser.rs",
        "pub fn parse_port(raw: &str) -> u16 {\n    raw.parse::<u16>().unwrap_or(8080)\n}\n",
    )?;
    let bug = repo.commit("change default port")?;

    repo.rename_file("src/parser.rs", "src/net/port_parser.rs")?;
    let _rename = repo.commit("refactor: move parser module")?;

    repo.write_file(
        "src/net/port_parser.rs",
        "pub fn parse_port(raw: &str) -> u16 {\n    raw.parse::<u16>().unwrap_or(443)\n}\n",
    )?;
    let fix = repo.commit("fix default port to 443")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    assert_eq!(top1_id(&report), Some(&bug));
    Ok(())
}

#[test]
fn scenario_06_fix_on_different_line_in_same_function() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/auth.rs",
        "pub fn verify_token(token: &str, expired: bool) -> bool {\n    let max_len = 64;\n    let trimmed = token.trim();\n    if expired {\n        return false;\n    }\n    if trimmed.is_empty() {\n        return false;\n    }\n    trimmed.len() <= max_len\n}\n",
    )?;
    let _init = repo.commit("init auth")?;

    repo.write_file(
        "src/auth.rs",
        "pub fn verify_token(token: &str, expired: bool) -> bool {\n    let max_len = 4;\n    let trimmed = token.trim();\n    if expired {\n        return false;\n    }\n    if trimmed.is_empty() {\n        return false;\n    }\n    trimmed.len() <= max_len\n}\n",
    )?;
    let bug = repo.commit("lower max token length")?;

    // Unrelated lines lower down were edited later (decoy for blame).
    repo.write_file(
        "src/auth.rs",
        "pub fn verify_token(token: &str, expired: bool) -> bool {\n    let max_len = 4;\n    let trimmed = token.trim();\n    if expired {\n        return false;\n    }\n    if trimmed.is_empty() {\n        return false;\n    }\n    !trimmed.is_empty() && trimmed.len() <= max_len\n}\n",
    )?;
    let decoy = repo.commit("tighten empty check")?;

    // Fix patches the lower line instead of line 2 where max_len was set.
    repo.write_file(
        "src/auth.rs",
        "pub fn verify_token(token: &str, expired: bool) -> bool {\n    let max_len = 4;\n    let trimmed = token.trim();\n    if expired {\n        return false;\n    }\n    if trimmed.is_empty() {\n        return false;\n    }\n    !trimmed.is_empty() && trimmed.len() <= max_len.max(64)\n}\n",
    )?;
    let fix = repo.commit("fix token length ceiling")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    let blame = baseline_blame(&git, fix.as_str())?;

    // Plain blame only sees the decoy commit on line 10.
    assert_eq!(blame.candidates.first(), Some(&decoy));
    // git-cause surfaces the earlier `max_len` commit via symbol lineage + pickaxe.
    let bug_rank = report
        .candidates
        .iter()
        .position(|c| c.commit == bug)
        .map(|i| i + 1);
    assert!(
        bug_rank.is_some_and(|r| r <= 2),
        "expected bug in top 2, got {bug_rank:?}"
    );
    assert!(report.candidates.iter().any(|c| {
        c.commit == bug
            && c.evidence
                .iter()
                .any(|e| matches!(e.kind, EvidenceKind::SymbolBodyModified { .. }))
    }));
    Ok(())
}

#[test]
fn scenario_07_production_beats_test_file_history() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/billing.rs",
        "pub fn total(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )?;
    repo.write_file(
        "tests/billing_test.rs",
        "fn check() {\n    assert_eq!(1 + 1, 2);\n}\n",
    )?;
    let _init = repo.commit("init billing")?;

    repo.write_file(
        "src/billing.rs",
        "pub fn total(a: i32, b: i32) -> i32 {\n    a - b\n}\n",
    )?;
    let bug = repo.commit("change billing total")?;

    repo.write_file(
        "tests/billing_test.rs",
        "fn check() {\n    let x = 2;\n    assert_eq!(x, 2);\n}\n",
    )?;
    let _test_churn = repo.commit("chore: expand test fixture")?;

    repo.write_file(
        "src/billing.rs",
        "pub fn total(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )?;
    repo.write_file(
        "tests/billing_test.rs",
        "fn check() {\n    let x = 3;\n    assert_eq!(x, 3);\n}\n",
    )?;
    let fix = repo.commit("fix billing total and update test")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    assert_eq!(top1_id(&report), Some(&bug));
    Ok(())
}

#[test]
fn scenario_08_squash_merge_caps_confidence_and_extracts_pr() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/cache.rs", "pub fn ttl_secs() -> u64 {\n    60\n}\n")?;
    let _init = repo.commit("init cache")?;

    repo.write_file("src/cache.rs", "pub fn ttl_secs() -> u64 {\n    0\n}\n")?;
    let embedded_sha = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    let squash = repo.commit(&format!(
        "feat: add token cache (#42)\n\nSquashed commit of the following:\n\ncommit {embedded_sha}\n* add ttl config\n* wire cache lookup"
    ))?;

    repo.write_file("src/cache.rs", "pub fn ttl_secs() -> u64 {\n    300\n}\n")?;
    let fix = repo.commit("fix zero cache ttl")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;

    let top = report
        .candidates
        .first()
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing top candidate".to_owned(),
        })?;
    assert_eq!(top.commit, squash);
    assert!(top.is_coarse_squash);
    assert_eq!(top.pr_numbers, vec![42]);
    assert_ne!(report.confidence, Confidence::High);
    assert!(report.warnings.iter().any(|w| w.contains("squashed merge")));
    Ok(())
}

#[test]
fn scenario_09_multilanguage_python_ts_go_c() -> Result<()> {
    let cfg = CandidateConfig::default();

    // Python: class method pure-addition fix.
    let mut py_repo = TestRepo::new()?;
    py_repo.write_file(
        "app/parser.py",
        "class Parser:\n    def parse(self, raw):\n        return int(raw)\n",
    )?;
    let py_bug = py_repo.commit("add Parser.parse")?;
    py_repo.write_file(
        "app/parser.py",
        "class Parser:\n    def parse(self, raw):\n        if raw is None:\n            return 0\n        return int(raw)\n",
    )?;
    let py_fix = py_repo.commit("guard None in Parser.parse")?;
    let py_report = analyze_commit(&py_repo.client(), py_fix.as_str(), &cfg)?;
    assert_eq!(top1_id(&py_report), Some(&py_bug));
    assert!(
        py_report
            .fix_profile
            .symbols
            .iter()
            .any(|s| s == "Parser.parse")
    );

    // TypeScript: class method bug behind Prettier reformat.
    let mut ts_repo = TestRepo::new()?;
    ts_repo.write_file(
        "src/cache.ts",
        "class Cache {\n  get(key: string): number {\n    return key.length;\n  }\n}\n",
    )?;
    let _ts_init = ts_repo.commit("init ts cache")?;
    ts_repo.write_file(
        "src/cache.ts",
        "class Cache {\n  get(key: string): number {\n    return key.length + 1;\n  }\n}\n",
    )?;
    let ts_bug = ts_repo.commit("adjust key length")?;
    ts_repo.write_file(
        "src/cache.ts",
        "class Cache {\n  get(\n    key: string,\n  ): number {\n    return (\n      key.length + 1\n    ); // prettier\n  }\n}\n",
    )?;
    let ts_fmt = ts_repo.commit("style: prettier format")?;
    ts_repo.write_file(
        "src/cache.ts",
        "class Cache {\n  get(\n    key: string,\n  ): number {\n    return (\n      key.length\n    ); // prettier\n  }\n}\n",
    )?;
    let ts_fix = ts_repo.commit("fix cache key length")?;
    let ts_git = ts_repo.client();
    let ts_report = analyze_commit(&ts_git, ts_fix.as_str(), &cfg)?;
    let ts_blame = baseline_blame(&ts_git, ts_fix.as_str())?;
    assert_eq!(ts_blame.candidates.first(), Some(&ts_fmt));
    assert_eq!(top1_id(&ts_report), Some(&ts_bug));

    // Go: receiver method bug behind gofmt reformat.
    let mut go_repo = TestRepo::new()?;
    go_repo.write_file(
        "server.go",
        "package app\ntype Server struct{}\nfunc (s *Server) Port() int {\n\treturn 80\n}\n",
    )?;
    let _go_init = go_repo.commit("init go server")?;
    go_repo.write_file(
        "server.go",
        "package app\ntype Server struct{}\nfunc (s *Server) Port() int {\n\treturn 8081\n}\n",
    )?;
    let go_bug = go_repo.commit("change server port")?;
    go_repo.write_file(
        "server.go",
        "package app\n\ntype Server struct{}\n\nfunc (s *Server) Port() int {\n    return 8081 // aligned\n}\n",
    )?;
    let go_fmt = go_repo.commit("style: gofmt")?;
    go_repo.write_file(
        "server.go",
        "package app\n\ntype Server struct{}\n\nfunc (s *Server) Port() int {\n    return 443 // aligned\n}\n",
    )?;
    let go_fix = go_repo.commit("fix server port")?;
    let go_git = go_repo.client();
    let go_report = analyze_commit(&go_git, go_fix.as_str(), &cfg)?;
    let go_blame = baseline_blame(&go_git, go_fix.as_str())?;
    assert_eq!(go_blame.candidates.first(), Some(&go_fmt));
    assert_eq!(top1_id(&go_report), Some(&go_bug));

    // C: pure-addition null guard in function.
    let mut c_repo = TestRepo::new()?;
    c_repo.write_file(
        "src/buf.c",
        "int read_first(const int *ptr) {\n    return *ptr;\n}\n",
    )?;
    let c_bug = c_repo.commit("add read_first")?;
    c_repo.write_file(
        "src/buf.c",
        "int read_first(const int *ptr) {\n    if (ptr == 0) { return -1; }\n    return *ptr;\n}\n",
    )?;
    let c_fix = c_repo.commit("check null ptr in read_first")?;
    let c_report = analyze_commit(&c_repo.client(), c_fix.as_str(), &cfg)?;
    assert_eq!(top1_id(&c_report), Some(&c_bug));
    Ok(())
}

#[test]
fn scenario_10_wide_refactor_decoy_and_fixes_mining_and_cli() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/core.rs",
        "pub fn compute_limit(n: usize) -> usize {\n    n * 2\n}\n",
    )?;
    for idx in 0..18 {
        repo.write_file(
            &format!("src/mod_{idx}.rs"),
            &format!("pub fn f_{idx}() -> usize {{ {idx} }}\n"),
        )?;
    }
    let _init = repo.commit("init repo with 19 files")?;

    // Focused logic bug in core.rs.
    repo.write_file(
        "src/core.rs",
        "pub fn compute_limit(n: usize) -> usize {\n    n * 10\n}\n",
    )?;
    let focused_bug = repo.commit("raise compute_limit multiplier")?;

    // Wide 18-file formatting/refactor sweep touching core.rs as well (cosmetic on core.rs).
    repo.write_file(
        "src/core.rs",
        "pub fn compute_limit(\n    n: usize,\n) -> usize {\n    n * 10 // wide sweep\n}\n",
    )?;
    for idx in 0..18 {
        repo.write_file(
            &format!("src/mod_{idx}.rs"),
            &format!("pub fn f_{idx}() -> usize {{\n    {}\n}}\n", idx + 1),
        )?;
    }
    let wide_sweep = repo.commit("refactor: broad sweep across modules")?;

    // Fix with `Fixes:` trailer for benchmark miner.
    repo.write_file(
        "src/core.rs",
        "pub fn compute_limit(\n    n: usize,\n) -> usize {\n    n * 2 // wide sweep\n}\n",
    )?;
    let fix = repo.commit(&format!(
        "fix: restore compute_limit multiplier\n\nFixes: {}",
        focused_bug.short()
    ))?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    let blame = baseline_blame(&git, fix.as_str())?;

    assert_eq!(blame.candidates.first(), Some(&wide_sweep));
    assert_eq!(top1_id(&report), Some(&focused_bug));

    // Verify `Fixes:` trailer mining + evaluation harness.
    let mined = mine_benchmark_cases(&git, 10)?;
    assert_eq!(mined.len(), 1);
    let eval = evaluate_benchmark(&git, &mined, &cfg)?;
    assert_eq!(eval.git_cause.top1_hits, 1);
    assert_eq!(eval.plain_blame.top1_hits, 0);
    assert_eq!(
        eval.cases.first().map(|c| c.outcome),
        Some(CaseOutcome::CauseWin)
    );

    // Smoke test compiled CLI binary directly (`analyze --explain`, `analyze --json`, `symbols --json`, `bench --json`).
    let bin = env!("CARGO_BIN_EXE_git-cause");
    let analyze_txt = Command::new(bin)
        .args(["analyze", fix.as_str(), "--repo"])
        .arg(repo.path())
        .arg("--explain")
        .output()?;
    assert!(analyze_txt.status.success());
    let txt_out = String::from_utf8_lossy(&analyze_txt.stdout);
    assert!(txt_out.contains(focused_bug.short()));
    assert!(txt_out.contains("blame_peeled_cosmetic"));

    let analyze_json = Command::new(bin)
        .args(["analyze", fix.as_str(), "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    assert!(analyze_json.status.success());
    let parsed_report: git_cause::ranking::CauseReport =
        serde_json::from_slice(&analyze_json.stdout)?;
    assert_eq!(top1_id(&parsed_report), Some(&focused_bug));

    let symbols_json = Command::new(bin)
        .args(["symbols", "src/core.rs", "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    assert!(symbols_json.status.success());
    let parsed_syms: Vec<git_cause::types::SymbolInfo> =
        serde_json::from_slice(&symbols_json.stdout)?;
    assert!(
        parsed_syms
            .iter()
            .any(|s| s.qualified_name == "compute_limit")
    );

    let bench_json = Command::new(bin)
        .args(["bench", "--repo"])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    assert!(bench_json.status.success());
    let parsed_eval: git_cause::eval::EvalReport = serde_json::from_slice(&bench_json.stdout)?;
    assert_eq!(parsed_eval.git_cause.top1_hits, 1);
    Ok(())
}

#[test]
fn scenario_11_edge_cases_root_empty_and_spaces() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/my module.rs", "pub fn value() -> i32 {\n    1\n}\n")?;
    let root = repo.commit("root commit")?;
    let git = repo.client();
    let cfg = CandidateConfig::default();

    let root_report = analyze_commit(&git, root.as_str(), &cfg)?;
    assert_eq!(root_report.confidence, Confidence::Abstain);
    assert_eq!(root_report.abstain_reason, Some(AbstainReason::RootCommit));

    let empty = repo.commit_empty("empty commit")?;
    let empty_report = analyze_commit(&git, empty.as_str(), &cfg)?;
    assert_eq!(empty_report.confidence, Confidence::Abstain);
    assert_eq!(
        empty_report.abstain_reason,
        Some(AbstainReason::NoSubstantiveDiff)
    );

    repo.write_file("src/my module.rs", "pub fn value() -> i32 {\n    99\n}\n")?;
    let bug = repo.commit("bad value in file with spaces")?;
    repo.write_file("src/my module.rs", "pub fn value() -> i32 {\n    42\n}\n")?;
    let fix = repo.commit("fix value in file with spaces")?;
    let space_report = analyze_commit(&git, fix.as_str(), &cfg)?;
    assert_eq!(top1_id(&space_report), Some(&bug));
    Ok(())
}

#[test]
fn scenario_12_comment_replaced_by_guard_is_still_a_substantive_seed() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/divmod.rs",
        "pub fn div(a: i32, b: i32) -> Option<i32> {\n    if b == 0 {\n        return None;\n    }\n    Some(a / b)\n}\n",
    )?;
    let _init = repo.commit("init divmod with guard")?;

    // Bug commit replaces the guard with a comment.
    repo.write_file(
        "src/divmod.rs",
        "pub fn div(a: i32, b: i32) -> Option<i32> {\n    // guard removed: b == 0 returned None\n    Some(a / b)\n}\n",
    )?;
    let bug = repo.commit("drop zero check")?;

    // Fix replaces the comment with a guard: deleted lines are comment-only,
    // added lines are code, so the seed is substantive.
    repo.write_file(
        "src/divmod.rs",
        "pub fn div(a: i32, b: i32) -> Option<i32> {\n    if b == 0 {\n        return None;\n    }\n    Some(a / b)\n}\n",
    )?;
    let fix = repo.commit("restore zero check")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    assert_ne!(report.confidence, Confidence::Abstain);
    assert!(!report.fix_profile.pure_addition_only);
    assert_eq!(top1_id(&report), Some(&bug));
    Ok(())
}

#[test]
fn scenario_13_fix_message_trailers_never_leak_into_analysis() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/a.rs", "pub fn alpha() -> i32 {\n    1\n}\n")?;
    let _init = repo.commit("init alpha")?;

    repo.write_file("src/a.rs", "pub fn alpha() -> i32 {\n    2\n}\n")?;
    let bug = repo.commit("change alpha constant")?;

    // Plausible-looking decoy in the same file, different symbol.
    repo.write_file(
        "src/a.rs",
        "pub fn alpha() -> i32 {\n    2\n}\n\npub fn gamma() -> i32 {\n    7\n}\n",
    )?;
    repo.write_file("src/b.rs", "pub fn beta() -> i32 {\n    7\n}\n")?;
    let decoy = repo.commit("add gamma helper")?;

    repo.write_file(
        "src/a.rs",
        "pub fn alpha() -> i32 {\n    1\n}\n\npub fn gamma() -> i32 {\n    7\n}\n",
    )?;
    let fix = repo.commit(&format!(
        "fix: restore alpha constant\n\nFixes: {decoy}\n\nThis regression was introduced by {decoy}.\n"
    ))?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    assert_eq!(top1_id(&report), Some(&bug));
    assert!(
        report.candidates.iter().all(|c| c.commit != decoy),
        "decoy from the fix message must never become a candidate"
    );
    let json = serde_json::to_string(&report)?;
    assert!(!json.contains("restore alpha constant"));
    Ok(())
}

#[test]
fn scenario_14_fix_commit_that_renames_and_fixes() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/legacy.rs", "pub fn port() -> u16 {\n    80\n}\n")?;
    let _init = repo.commit("init legacy port")?;

    repo.write_file("src/legacy.rs", "pub fn port() -> u16 {\n    8080\n}\n")?;
    let bug = repo.commit("change default port")?;

    repo.rename_file("src/legacy.rs", "src/port.rs")?;
    repo.write_file("src/port.rs", "pub fn port() -> u16 {\n    443\n}\n")?;
    let fix = repo.commit("fix default port and rename module")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    assert_eq!(top1_id(&report), Some(&bug));
    assert!(
        report
            .fix_profile
            .files
            .iter()
            .any(|f| f == "src/legacy.rs")
    );
    Ok(())
}

#[test]
fn scenario_15_peels_through_consecutive_cosmetic_commits() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/rate.rs",
        "pub fn rate() -> u32 {\n    let base = 100;\n    base\n}\n",
    )?;
    let _init = repo.commit("init rate")?;

    repo.write_file(
        "src/rate.rs",
        "pub fn rate() -> u32 {\n    let base = 10;\n    base\n}\n",
    )?;
    let bug = repo.commit("lower base rate")?;

    repo.write_file(
        "src/rate.rs",
        "pub fn rate() -> u32 {\n    let base = 10; // tuned\n    base\n}\n",
    )?;
    let comment = repo.commit("docs: explain base rate")?;

    repo.write_file(
        "src/rate.rs",
        "pub fn rate() -> u32 {\n    let base =\n        10; // tuned\n    base\n}\n",
    )?;
    let reformat = repo.commit("style: wrap initializer")?;

    repo.write_file(
        "src/rate.rs",
        "pub fn rate() -> u32 {\n    let base =\n        100; // tuned\n    base\n}\n",
    )?;
    let fix = repo.commit("restore base rate")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    let blame = baseline_blame(&git, fix.as_str())?;

    // Plain blame lands on the cosmetic reformat commit that last rewrote the deleted lines.
    assert_eq!(blame.candidates.first(), Some(&reformat));
    assert!(!blame.candidates.contains(&bug));
    assert_eq!(top1_id(&report), Some(&bug));
    let peeled_two = report.candidates.first().is_some_and(|c| {
        c.evidence.iter().any(|e| {
            matches!(
                &e.kind,
                EvidenceKind::BlamePeeledThroughCosmetic { skipped_cosmetic, .. }
                    if skipped_cosmetic.len() == 2
            )
        })
    });
    assert!(
        peeled_two,
        "expected blame peel through two cosmetic commits"
    );
    assert!(
        report
            .candidates
            .iter()
            .filter(|c| c.commit == comment)
            .all(|c| c.cosmetic_only && c.score.get() == 0.0),
        "comment commit must only appear as a zero-score cosmetic-only record"
    );
    Ok(())
}

#[test]
fn scenario_16_filters_generated_artifacts_and_preserves_lockfile_only_fixes() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let make_bundle = |tag: &str| -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for i in 0..100 {
            let _ = writeln!(out, "var entry_{i} = '{tag}_{i}';");
        }
        out
    };
    repo.write_file(
        "src/app.js",
        "export function timeoutMs(secs) {\n  return secs * 1000;\n}\n",
    )?;
    repo.write_file("app/dist/bundle.js", &make_bundle("v0"))?;
    repo.write_file(
        "app/dist/bundle.js.map",
        "{\"version\":3,\"names\":[\"a\"]}\n",
    )?;
    repo.write_file("package-lock.json", "{\"lockfileVersion\":3,\"v\":0}\n")?;
    let _init = repo.commit("init app and bundle")?;

    // Real source bug in src/app.js.
    repo.write_file(
        "src/app.js",
        "export function timeoutMs(secs) {\n  return secs * 10;\n}\n",
    )?;
    let bug = repo.commit("lower timeout multiplier")?;

    // Later unrelated bundle rebuild churns all 100 lines in dist/ + lockfile.
    repo.write_file("app/dist/bundle.js", &make_bundle("rebuilt"))?;
    repo.write_file(
        "app/dist/bundle.js.map",
        "{\"version\":3,\"names\":[\"b\"]}\n",
    )?;
    repo.write_file("package-lock.json", "{\"lockfileVersion\":3,\"v\":1}\n")?;
    let bundle_rebuild = repo.commit("chore: rebuild bundle and lockfile")?;

    // Fix edits 1 line in src/app.js AND regenerates all 100 lines of dist/ + map + lockfile.
    repo.write_file(
        "src/app.js",
        "export function timeoutMs(secs) {\n  return secs * 1000;\n}\n",
    )?;
    repo.write_file("app/dist/bundle.js", &make_bundle("fixed"))?;
    repo.write_file(
        "app/dist/bundle.js.map",
        "{\"version\":3,\"names\":[\"c\"]}\n",
    )?;
    repo.write_file("package-lock.json", "{\"lockfileVersion\":3,\"v\":2}\n")?;
    let fix = repo.commit("fix timeout multiplier and rebuild dist")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    let blame = baseline_blame(&git, fix.as_str())?;

    // Plain blame counts 100 deleted lines in app/dist/bundle.js against 1 line in src/app.js.
    assert_eq!(blame.candidates.first(), Some(&bundle_rebuild));
    assert_eq!(top1_id(&report), Some(&bug));
    assert_eq!(report.confidence, Confidence::High);
    assert!(
        report.fix_profile.files == vec!["src/app.js".to_owned()],
        "generated files should be filtered when primary source files changed: {:?}",
        report.fix_profile.files
    );

    // Lockfile-only commit must still extract seeds rather than abstaining.
    repo.write_file("Cargo.lock", "version = 4\nname = \"alpha\"\n")?;
    let lock_bug = repo.commit("add Cargo.lock")?;
    repo.write_file("Cargo.lock", "version = 4\nname = \"beta\"\n")?;
    let lock_fix = repo.commit("update Cargo.lock")?;
    let lock_report = analyze_commit(&git, lock_fix.as_str(), &cfg)?;
    assert_ne!(lock_report.confidence, Confidence::Abstain);
    assert_eq!(top1_id(&lock_report), Some(&lock_bug));
    Ok(())
}

#[test]
fn scenario_17_multi_seed_normalization_penalizes_bulk_root_import() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let make_file = |idx: usize, a: &str, b: &str| -> String {
        format!(
            "pub fn f{idx}_alpha(x: i32) -> i32 {{\n    {a}\n}}\n\n\
             pub fn pad_{idx}_1() -> i32 {{ 1 }}\n\
             pub fn pad_{idx}_2() -> i32 {{ 2 }}\n\
             pub fn pad_{idx}_3() -> i32 {{ 3 }}\n\
             pub fn pad_{idx}_4() -> i32 {{ 4 }}\n\n\
             pub fn f{idx}_beta(x: i32) -> i32 {{\n    {b}\n}}\n"
        )
    };
    for idx in 0..20 {
        repo.write_file(
            &format!("src/m_{idx}.rs"),
            &make_file(idx, "x + 1", "x + 2"),
        )?;
    }
    let root = repo.commit("initial 20-file bulk import")?;

    // Focused 3-file bug commit modifies both functions in m_0, m_1, m_2.
    for idx in 0..3 {
        repo.write_file(
            &format!("src/m_{idx}.rs"),
            &make_file(idx, "x + 99", "x + 88"),
        )?;
    }
    let focused_bug = repo.commit("change constants in m_0..m_2")?;

    // Multi-seed fix restores 6 hunks across the 3 files.
    for idx in 0..3 {
        repo.write_file(
            &format!("src/m_{idx}.rs"),
            &make_file(idx, "x + 1", "x + 2"),
        )?;
    }
    let fix = repo.commit("fix constants in m_0..m_2")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;

    let top = report
        .candidates
        .first()
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing top candidate".to_owned(),
        })?;
    assert_eq!(top.commit, focused_bug);
    assert_ne!(report.confidence, Confidence::Low);
    assert_ne!(report.confidence, Confidence::Abstain);
    assert!(
        top.breakdown
            .iter()
            .any(|b| b.name == "multi_seed_normalization"),
        "expected multi_seed_normalization component in breakdown"
    );

    let root_cand = report
        .candidates
        .iter()
        .find(|c| c.commit == root)
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing root candidate".to_owned(),
        })?;
    assert!(
        root_cand
            .breakdown
            .iter()
            .any(|b| b.name == "wide_refactor_penalty"),
        "root bulk-import commit must receive wide_refactor_penalty"
    );
    assert!(
        root_cand.score < top.score,
        "focused bug ({}) must strictly outscore bulk root ({})",
        top.score,
        root_cand.score
    );
    Ok(())
}

#[test]
fn scenario_18_js_async_test_callback_symbol_lineage() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let make_script = |gate_body: &str| -> String {
        format!(
            "function helperOne() {{ return 1; }}\n\n\
             await asyncTest('Gate A: setup', async () => {{\n\
               assert.equal(helperOne(), 1);\n\
             }});\n\n\
             await asyncTest('Gate Q: timer cleanup', async () => {{\n\
               const valley = renderValley();\n\
               {gate_body}\n\
               assert.ok(valley);\n\
             }});\n"
        )
    };
    repo.write_file("scripts/verify.mjs", &make_script("const ready = true;"))?;
    let root = repo.commit("init verify script")?;

    // Later commit alters Gate Q without adding the teardown call.
    repo.write_file(
        "scripts/verify.mjs",
        &make_script("const ready = Boolean(valley);\n  startTimerLoop();"),
    )?;
    let gate_commit = repo.commit("add timer loop to Gate Q")?;

    // Pure-addition fix inserts teardown inside Gate Q callback.
    repo.write_file(
        "scripts/verify.mjs",
        &make_script("const ready = Boolean(valley);\n  startTimerLoop();\n  destroyTimerLoop();"),
    )?;
    let fix = repo.commit("tear down timer loop in Gate Q")?;

    let git = repo.client();
    let cfg = CandidateConfig::default();
    let report = analyze_commit(&git, fix.as_str(), &cfg)?;
    let blame = baseline_blame(&git, fix.as_str())?;

    assert!(blame.had_no_deleted_lines);
    assert_eq!(top1_id(&report), Some(&gate_commit));
    assert_ne!(top1_id(&report), Some(&root));
    assert!(
        report
            .fix_profile
            .symbols
            .iter()
            .any(|s| s == "asyncTest:Gate Q: timer cleanup"),
        "expected asyncTest symbol, got {:?}",
        report.fix_profile.symbols
    );
    Ok(())
}

#[test]
fn scenario_19_multilanguage_cpp_java_csharp() -> Result<()> {
    let cfg = CandidateConfig::default();

    // C++: clang-format peel-through on out-of-line method definition.
    let mut cpp_repo = TestRepo::new()?;
    cpp_repo.write_file(
        "src/cache.cpp",
        "class Cache {\npublic:\n    int ttl();\n};\nint Cache::ttl() { return 60; }\n",
    )?;
    let _cpp_init = cpp_repo.commit("init cpp cache")?;
    cpp_repo.write_file(
        "src/cache.cpp",
        "class Cache {\npublic:\n    int ttl();\n};\nint Cache::ttl() { return 0; }\n",
    )?;
    let cpp_bug = cpp_repo.commit("zero cpp cache ttl")?;
    cpp_repo.write_file(
        "src/cache.cpp",
        "class Cache {\npublic:\n    int ttl();\n};\n\nint Cache::ttl() {\n    return 0; // clang-format\n}\n",
    )?;
    let cpp_fmt = cpp_repo.commit("style: clang-format")?;
    cpp_repo.write_file(
        "src/cache.cpp",
        "class Cache {\npublic:\n    int ttl();\n};\n\nint Cache::ttl() {\n    return 300; // clang-format\n}\n",
    )?;
    let cpp_fix = cpp_repo.commit("restore cpp cache ttl")?;
    let cpp_git = cpp_repo.client();
    let cpp_report = analyze_commit(&cpp_git, cpp_fix.as_str(), &cfg)?;
    let cpp_blame = baseline_blame(&cpp_git, cpp_fix.as_str())?;
    assert_eq!(cpp_blame.candidates.first(), Some(&cpp_fmt));
    assert_eq!(top1_id(&cpp_report), Some(&cpp_bug));
    assert!(
        cpp_report
            .fix_profile
            .symbols
            .iter()
            .any(|s| s == "Cache::ttl")
    );

    // Java: pure-addition null guard in method.
    let mut java_repo = TestRepo::new()?;
    java_repo.write_file(
        "src/Parser.java",
        "public class Parser {\n    public int length(String raw) {\n        return raw.length();\n    }\n}\n",
    )?;
    let java_bug = java_repo.commit("add Parser.length")?;
    java_repo.write_file(
        "src/Parser.java",
        "public class Parser {\n    public int length(String raw) {\n        if (raw == null) {\n            return 0;\n        }\n        return raw.length();\n    }\n}\n",
    )?;
    let java_fix = java_repo.commit("guard null raw in Parser.length")?;
    let java_report = analyze_commit(&java_repo.client(), java_fix.as_str(), &cfg)?;
    assert_eq!(top1_id(&java_report), Some(&java_bug));
    assert!(
        java_report
            .fix_profile
            .symbols
            .iter()
            .any(|s| s == "Parser.length")
    );

    // C#: formatting peel-through inside file-scoped namespace.
    let mut cs_repo = TestRepo::new()?;
    cs_repo.write_file(
        "src/Billing.cs",
        "namespace App.Billing;\npublic class Calc {\n    public int Total(int a, int b) { return a + b; }\n}\n",
    )?;
    let _cs_init = cs_repo.commit("init cs billing")?;
    cs_repo.write_file(
        "src/Billing.cs",
        "namespace App.Billing;\npublic class Calc {\n    public int Total(int a, int b) { return a - b; }\n}\n",
    )?;
    let cs_bug = cs_repo.commit("change billing operator")?;
    cs_repo.write_file(
        "src/Billing.cs",
        "namespace App.Billing;\n\npublic class Calc {\n    public int Total(int a, int b)\n    {\n        return a - b; // formatted\n    }\n}\n",
    )?;
    let cs_fmt = cs_repo.commit("style: dotnet format")?;
    cs_repo.write_file(
        "src/Billing.cs",
        "namespace App.Billing;\n\npublic class Calc {\n    public int Total(int a, int b)\n    {\n        return a + b; // formatted\n    }\n}\n",
    )?;
    let cs_fix = cs_repo.commit("fix billing operator")?;
    let cs_git = cs_repo.client();
    let cs_report = analyze_commit(&cs_git, cs_fix.as_str(), &cfg)?;
    let cs_blame = baseline_blame(&cs_git, cs_fix.as_str())?;
    assert_eq!(cs_blame.candidates.first(), Some(&cs_fmt));
    assert_eq!(top1_id(&cs_report), Some(&cs_bug));
    assert!(
        cs_report
            .fix_profile
            .symbols
            .iter()
            .any(|s| s == "App.Billing.Calc.Total")
    );
    Ok(())
}

fn build_benchmark_cases() -> Result<Vec<(&'static str, TestRepo, CommitId, CommitId)>> {
    let mut cases = build_rust_benchmark_cases()?;
    cases.extend(build_multilang_benchmark_cases()?);
    Ok(cases)
}

fn build_rust_benchmark_cases() -> Result<Vec<(&'static str, TestRepo, CommitId, CommitId)>> {
    let mut cases = Vec::new();

    // Case 1: Classic single-line Rust fix.
    let mut r = TestRepo::new()?;
    r.write_file("a.rs", "pub fn f(x: i32) -> i32 { x + 1 }\n")?;
    let _ = r.commit("init")?;
    r.write_file("a.rs", "pub fn f(x: i32) -> i32 { x + 2 }\n")?;
    let bug = r.commit("bug")?;
    r.write_file("a.rs", "pub fn f(x: i32) -> i32 { x + 1 }\n")?;
    let fix = r.commit("fix")?;
    cases.push(("classic_rust", r, fix, bug));

    // Case 2: Pure-addition guard fix.
    let mut r = TestRepo::new()?;
    r.write_file(
        "div.rs",
        "pub fn div(a: i32, b: i32) -> Option<i32> {\n    Some(a / b)\n}\n",
    )?;
    let bug = r.commit("bug")?;
    r.write_file("div.rs", "pub fn div(a: i32, b: i32) -> Option<i32> {\n    if b == 0 { return None; }\n    Some(a / b)\n}\n")?;
    let fix = r.commit("fix")?;
    cases.push(("pure_add_rust", r, fix, bug));

    // Case 3: rustfmt reformat sweep.
    let mut r = TestRepo::new()?;
    r.write_file("c.rs", "pub fn g(a: i32) -> i32 { a * 1 }\n")?;
    let _ = r.commit("init")?;
    r.write_file("c.rs", "pub fn g(a: i32) -> i32 { a * 9 }\n")?;
    let bug = r.commit("bug")?;
    r.write_file("c.rs", "pub fn g(\n    a: i32,\n) -> i32 {\n    a * 9\n}\n")?;
    let _ = r.commit("style: rustfmt")?;
    r.write_file("c.rs", "pub fn g(\n    a: i32,\n) -> i32 {\n    a * 1\n}\n")?;
    let fix = r.commit("fix")?;
    cases.push(("rustfmt_peel", r, fix, bug));

    // Case 4: Inline comment edit.
    let mut r = TestRepo::new()?;
    r.write_file("d.rs", "pub fn h() -> i32 {\n    let v = 10;\n    v\n}\n")?;
    let _ = r.commit("init")?;
    r.write_file("d.rs", "pub fn h() -> i32 {\n    let v = 0;\n    v\n}\n")?;
    let bug = r.commit("bug")?;
    r.write_file(
        "d.rs",
        "pub fn h() -> i32 {\n    let v = 0; // note\n    v\n}\n",
    )?;
    let _ = r.commit("comment")?;
    r.write_file(
        "d.rs",
        "pub fn h() -> i32 {\n    let v = 10; // note\n    v\n}\n",
    )?;
    let fix = r.commit("fix")?;
    cases.push(("comment_peel", r, fix, bug));

    Ok(cases)
}

fn build_multilang_benchmark_cases() -> Result<Vec<(&'static str, TestRepo, CommitId, CommitId)>> {
    let mut cases = Vec::new();

    // Case 5: Python pure-addition guard.
    let mut r = TestRepo::new()?;
    r.write_file(
        "svc.py",
        "class Svc:\n    def run(self, x):\n        return 10 / x\n",
    )?;
    let bug = r.commit("bug")?;
    r.write_file("svc.py", "class Svc:\n    def run(self, x):\n        if x == 0:\n            return 0\n        return 10 / x\n")?;
    let fix = r.commit("fix")?;
    cases.push(("pure_add_python", r, fix, bug));

    // Case 6: TypeScript Prettier reformat.
    let mut r = TestRepo::new()?;
    r.write_file(
        "t.ts",
        "function add(a: number, b: number): number { return a + b; }\n",
    )?;
    let _ = r.commit("init")?;
    r.write_file(
        "t.ts",
        "function add(a: number, b: number): number { return a - b; }\n",
    )?;
    let bug = r.commit("bug")?;
    r.write_file(
        "t.ts",
        "function add(\n  a: number,\n  b: number,\n): number {\n  return a - b; // fmt\n}\n",
    )?;
    let _ = r.commit("prettier")?;
    r.write_file(
        "t.ts",
        "function add(\n  a: number,\n  b: number,\n): number {\n  return a + b; // fmt\n}\n",
    )?;
    let fix = r.commit("fix")?;
    cases.push(("prettier_ts", r, fix, bug));

    // Case 7: Go gofmt reformat.
    let mut r = TestRepo::new()?;
    r.write_file("m.go", "package m\nfunc Port() int { return 80 }\n")?;
    let _ = r.commit("init")?;
    r.write_file("m.go", "package m\nfunc Port() int { return 99 }\n")?;
    let bug = r.commit("bug")?;
    r.write_file(
        "m.go",
        "package m\n\nfunc Port() int {\n\treturn 99 // fmt\n}\n",
    )?;
    let _ = r.commit("gofmt")?;
    r.write_file(
        "m.go",
        "package m\n\nfunc Port() int {\n\treturn 443 // fmt\n}\n",
    )?;
    let fix = r.commit("fix")?;
    cases.push(("gofmt_go", r, fix, bug));

    // Case 8: C pure-addition null guard.
    let mut r = TestRepo::new()?;
    r.write_file("b.c", "int deref(const int *p) {\n    return *p;\n}\n")?;
    let bug = r.commit("bug")?;
    r.write_file(
        "b.c",
        "int deref(const int *p) {\n    if (!p) return 0;\n    return *p;\n}\n",
    )?;
    let fix = r.commit("fix")?;
    cases.push(("pure_add_c", r, fix, bug));

    Ok(cases)
}

#[test]
fn head_to_head_adversarial_benchmark_table() -> Result<()> {
    let cfg = CandidateConfig::default();
    let mut cause_top1 = 0usize;
    let mut blame_top1 = 0usize;
    let mut cause_rr = 0.0_f64;
    let mut blame_rr = 0.0_f64;
    let mut rows: Vec<(&'static str, Option<usize>, Option<usize>)> = Vec::new();

    for (name, repo, fix, bug) in build_benchmark_cases()? {
        record_case(
            name,
            &repo,
            fix,
            bug,
            &cfg,
            &mut cause_top1,
            &mut blame_top1,
            &mut cause_rr,
            &mut blame_rr,
            &mut rows,
        )?;
    }

    let total = rows.len();
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "\nHead-to-head benchmark ({total} cases):");
    for (name, c_rank, b_rank) in &rows {
        let _ = writeln!(
            out,
            "  {name:<18} git-cause={c_rank:?}  plain-blame={b_rank:?}"
        );
    }
    #[allow(clippy::cast_precision_loss)]
    let denom = total as f64;
    let _ = writeln!(
        out,
        "Totals: git-cause Top-1 {cause_top1}/{total} (MRR {:.3}) vs plain git blame Top-1 {blame_top1}/{total} (MRR {:.3})",
        cause_rr / denom,
        blame_rr / denom
    );

    assert!(
        cause_top1 >= total,
        "expected 100% Top-1 on adversarial benchmark, got {cause_top1}/{total}"
    );
    assert!(
        blame_top1 * 2 <= total,
        "expected plain git blame <= 50% Top-1, got {blame_top1}/{total}"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
fn record_case(
    name: &'static str,
    repo: &TestRepo,
    fix: CommitId,
    bug: CommitId,
    cfg: &CandidateConfig,
    cause_top1: &mut usize,
    blame_top1: &mut usize,
    cause_rr: &mut f64,
    blame_rr: &mut f64,
    rows: &mut Vec<(&'static str, Option<usize>, Option<usize>)>,
) -> Result<()> {
    let git = repo.client();
    let case = BenchmarkCase {
        id: name.to_owned(),
        fix_commit: fix,
        expected_causes: vec![bug],
        category: None,
        description: None,
        security_label: None,
        source: None,
    };
    let report = evaluate_benchmark(&git, &[case], cfg)?;
    let case_eval = report.cases.first().ok_or_else(|| CauseError::ParseError {
        context: "test",
        detail: "missing case eval".to_owned(),
    })?;
    if case_eval.cause_rank == Some(1) {
        *cause_top1 += 1;
    }
    if case_eval.blame_rank == Some(1) {
        *blame_top1 += 1;
    }
    if let Some(r) = case_eval.cause_rank {
        *cause_rr += 1.0 / (r as f64);
    }
    if let Some(r) = case_eval.blame_rank {
        *blame_rr += 1.0 / (r as f64);
    }
    rows.push((name, case_eval.cause_rank, case_eval.blame_rank));
    Ok(())
}

#[test]
fn mine_fixes_only_skips_issue_number_trailers() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/lib.rs", "pub fn val() -> i32 { 1 }\n")?;
    let _init = repo.commit("init")?;
    repo.write_file("src/lib.rs", "pub fn val() -> i32 { 2 }\n")?;
    let bug = repo.commit("introduce bug")?;
    repo.write_file("src/lib.rs", "pub fn val() -> i32 { 1 }\n")?;
    let fix_msg = format!("fix val\n\nFixes: {}", bug.short());
    let fix = repo.commit(&fix_msg)?;

    // More than max_cases * 4 newer commits referencing issue numbers must not starve Fixes: <sha>.
    for issue in 100..108 {
        repo.write_file(
            "src/lib.rs",
            &format!("pub fn val() -> i32 {{ {issue} }}\n"),
        )?;
        let _noise = repo.commit(&format!("tweak {issue}\n\nFixes: #{issue}"))?;
    }

    let git = repo.client();
    let mined = mine_benchmark_cases_filtered(&git, 1, true)?;
    assert_eq!(mined.len(), 1);
    let case = mined.first().ok_or_else(|| CauseError::ParseError {
        context: "test",
        detail: "missing mined case".to_owned(),
    })?;
    assert_eq!(case.fix_commit, fix);
    assert_eq!(case.expected_causes, vec![bug]);
    Ok(())
}

// Keep unused imports avoided when test helpers evolve.
#[allow(dead_code)]
fn _assert_git_repo_trait<G: GitRepo>(_: &G) {}

#[test]
fn scenario_20_direct_blame_beats_neighbor_edit_in_large_function() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let make_fn = |line2: &str, line8: &str| -> String {
        format!(
            "pub fn process(x: i32) -> i32 {{\n\
             {line2}\n\
                 let s1 = x + 1;\n\
                 let s2 = s1 + 2;\n\
                 let s3 = s2 + 3;\n\
                 let s4 = s3 + 4;\n\
                 let s5 = s4 + 5;\n\
             {line8}\n\
                 s5 + target + neighbor\n\
             }}\n"
        )
    };
    repo.write_file(
        "src/proc.rs",
        &make_fn("    let target = 10;", "    let neighbor = 1;"),
    )?;
    let _init = repo.commit("init process")?;

    // Actual bug commit modifies line 2 (`target`).
    repo.write_file(
        "src/proc.rs",
        &make_fn("    let target = 99;", "    let neighbor = 1;"),
    )?;
    let bug = repo.commit("set target to 99")?;

    // Later unrelated commit modifies a nearby line inside the same function.
    repo.write_file(
        "src/proc.rs",
        &make_fn("    let target = 99;", "    let neighbor = 2;"),
    )?;
    let neighbor_edit = repo.commit("tweak neighbor constant")?;

    // Fix restores line 2 (`target`).
    repo.write_file(
        "src/proc.rs",
        &make_fn("    let target = 10;", "    let neighbor = 2;"),
    )?;
    let fix = repo.commit("restore target to 10")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    assert_eq!(top1_id(&report), Some(&bug));
    assert_ne!(top1_id(&report), Some(&neighbor_edit));
    Ok(())
}

#[test]
fn scenario_21_comment_only_fix_attributes_comment_author() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/doc.rs",
        "/// Returns the default retry limit.\npub fn retries() -> usize {\n    3\n}\n",
    )?;
    let _init = repo.commit("init doc")?;

    repo.write_file(
        "src/doc.rs",
        "/// Returns the timeout in milliseconds.\npub fn retries() -> usize {\n    3\n}\n",
    )?;
    let wrong_comment = repo.commit("rewrite comment inaccurately")?;

    repo.write_file(
        "src/doc.rs",
        "/// Returns the default retry count.\npub fn retries() -> usize {\n    3\n}\n",
    )?;
    let fix = repo.commit("fix inaccurate doc comment")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    assert_ne!(report.confidence, Confidence::Abstain);
    assert_eq!(top1_id(&report), Some(&wrong_comment));
    Ok(())
}

#[test]
fn scenario_22_production_hunk_beats_many_test_hunks() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let make_tests = |v: &str| -> String {
        use std::fmt::Write as _;
        let mut s = String::new();
        for i in 0..7 {
            let _ = writeln!(
                s,
                "#[test]\nfn case_{i}() {{\n    assert_eq!({i} + {v}, {i} + {v});\n}}\n"
            );
        }
        s
    };
    repo.write_file("src/calc.rs", "pub fn factor() -> i32 {\n    2\n}\n")?;
    repo.write_file("tests/calc_test.rs", &make_tests("1"))?;
    let _init = repo.commit("init calc and tests")?;

    // True production bug touches only src/calc.rs.
    repo.write_file("src/calc.rs", "pub fn factor() -> i32 {\n    9\n}\n")?;
    let prod_bug = repo.commit("change factor to 9")?;

    // Test-churn commit touches all 7 test functions (never touches src/calc.rs).
    repo.write_file("tests/calc_test.rs", &make_tests("2"))?;
    let test_churn = repo.commit("update all 7 test cases")?;

    // Fix restores 1 production line AND adjusts all 7 test functions.
    repo.write_file("src/calc.rs", "pub fn factor() -> i32 {\n    2\n}\n")?;
    repo.write_file("tests/calc_test.rs", &make_tests("3"))?;
    let fix = repo.commit("fix factor and refresh tests")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    assert_eq!(top1_id(&report), Some(&prod_bug));
    assert_ne!(top1_id(&report), Some(&test_churn));
    Ok(())
}

#[test]
fn scenario_23_python_black_quote_sweep_peels_through() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("app/cfg.py", "def mode():\n    return 'fast'\n")?;
    let _init = repo.commit("init cfg")?;
    repo.write_file("app/cfg.py", "def mode():\n    return 'broken'\n")?;
    let bug = repo.commit("switch mode to broken")?;
    repo.write_file("app/cfg.py", "def mode():\n    return \"broken\"\n")?;
    let black = repo.commit("style: run black")?;
    repo.write_file("app/cfg.py", "def mode():\n    return \"fast\"\n")?;
    let fix = repo.commit("restore fast mode")?;

    let git = repo.client();
    let report = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;
    let blame = baseline_blame(&git, fix.as_str())?;
    assert_eq!(blame.candidates.first(), Some(&black));
    assert_eq!(top1_id(&report), Some(&bug));
    assert!(report.candidates.first().is_some_and(|c| {
        c.evidence
            .iter()
            .any(|e| matches!(e.kind, EvidenceKind::BlamePeeledThroughCosmetic { .. }))
    }));
    Ok(())
}

#[test]
fn scenario_24_cross_file_header_token_recall() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("include/api.h", "#define API_BASE 1\n")?;
    repo.write_file(
        "src/exports.map",
        "API_1.0 {\n  global:\n    base_fn;\n};\n",
    )?;
    let _init = repo.commit("init header and map")?;

    repo.write_file(
        "include/api.h",
        "#define API_BASE 1\n#define SPECIAL_RING_FLAG 42\n",
    )?;
    let header_commit = repo.commit("add SPECIAL_RING_FLAG to api.h")?;

    // Pure-addition fix in exports.map references SPECIAL_RING_FLAG introduced in include/api.h.
    repo.write_file(
        "src/exports.map",
        "API_1.0 {\n  global:\n    base_fn;\n    SPECIAL_RING_FLAG;\n};\n",
    )?;
    let fix = repo.commit("export SPECIAL_RING_FLAG symbol")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    assert!(
        report.candidates.iter().any(|c| {
            c.commit == header_commit
                && c.evidence.iter().any(|e| {
                    matches!(
                        &e.kind,
                        EvidenceKind::CrossFileTokenMatch { matched_path, token, .. }
                            if matched_path.as_str() == "include/api.h"
                                && token == "SPECIAL_RING_FLAG"
                    )
                })
        }),
        "expected cross-file header commit {} in candidates: {:?}",
        header_commit.short(),
        report
            .candidates
            .iter()
            .map(|c| c.commit.short())
            .collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn scenario_25_pure_addition_in_other_file_does_not_suppress_only_deleted_seed() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(".settings/filters", "entry_a\n")?;
    repo.write_file(
        "src/stats.rs",
        "/// Wrong doc comment.\npub fn stats() -> usize {\n    1\n}\n",
    )?;
    let _init = repo.commit("init filters and stats")?;

    repo.write_file(
        "src/stats.rs",
        "/// Added API with wrong @since tag.\npub fn stats() -> usize {\n    1\n}\n",
    )?;
    let doc_author = repo.commit("add doc comment")?;

    // Pure addition in `.settings/filters` + comment-only modification in `src/stats.rs`.
    repo.write_file(".settings/filters", "entry_a\nentry_b\n")?;
    repo.write_file(
        "src/stats.rs",
        "/// Added API with corrected @since tag.\npub fn stats() -> usize {\n    1\n}\n",
    )?;
    let fix = repo.commit("update filter and fix doc tag")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    assert_ne!(report.confidence, Confidence::Abstain);
    assert!(
        report.candidates.iter().any(|c| c.commit == doc_author),
        "comment author {} must remain in candidates: {:?}",
        doc_author.short(),
        report
            .candidates
            .iter()
            .map(|c| c.commit.short())
            .collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn scenario_26_churn_sweep_loses_to_focused_two_line_commit() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let make_big = |tag: &str| -> String {
        use std::fmt::Write as _;
        let mut s = String::new();
        for i in 0..260 {
            let _ = writeln!(s, "pub fn pad_{i}() -> &'static str {{ \"{tag}_{i}\" }}");
        }
        s
    };
    repo.write_file(
        "src/a.rs",
        "pub fn val() -> i32 {\n    let x = 1;\n    x\n}\n",
    )?;
    repo.write_file("src/big.rs", &make_big("v0"))?;
    let _init = repo.commit("init repo")?;

    // Focused 1-file substantive commit modifies line 2 inside `val`.
    repo.write_file(
        "src/a.rs",
        "pub fn val() -> i32 {\n    let x = 2;\n    x\n}\n",
    )?;
    let focused = repo.commit("focused tiny edit")?;

    // Later 2-file 520-line rewrite sweep modifies line 3 inside `val` plus 260 lines in big.rs.
    repo.write_file(
        "src/a.rs",
        "pub fn val() -> i32 {\n    let x = 2;\n    x + 0\n}\n",
    )?;
    repo.write_file("src/big.rs", &make_big("v1"))?;
    let sweep = repo.commit("rewrite big module")?;

    // Fix replaces both lines 2 and 3 inside `val`, blaming both `focused` and `sweep`.
    repo.write_file(
        "src/a.rs",
        "pub fn val() -> i32 {\n    let x = 3;\n    x + 1\n}\n",
    )?;
    let fix = repo.commit("patch val")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    let sweep_cand = report
        .candidates
        .iter()
        .find(|c| c.commit == sweep)
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing sweep candidate".to_owned(),
        })?;
    assert!(
        sweep_cand
            .breakdown
            .iter()
            .any(|b| b.name == "wide_refactor_penalty"),
        "expected churn-aware wide_refactor_penalty on sweep: {:?}",
        sweep_cand.breakdown
    );
    let focused_cand = report
        .candidates
        .iter()
        .find(|c| c.commit == focused)
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing focused candidate".to_owned(),
        })?;
    assert!(
        focused_cand.score > sweep_cand.score,
        "focused ({}) should outscore churn sweep ({})",
        focused_cand.score,
        sweep_cand.score
    );
    Ok(())
}

#[test]
fn scenario_30_identifier_rename_sweep_peels_through() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/verify.c",
        "int verify(const EVP_MD *md) {\n    int n = EVP_MD_size(md);\n    return n;\n}\n",
    )?;
    let _init = repo.commit("init verify")?;
    // The bug: the digest size is used without checking it is positive.
    repo.write_file(
        "src/verify.c",
        "int verify(const EVP_MD *md) {\n    int n = EVP_MD_size(md);\n    return EVP_MD_size(md) * n;\n}\n",
    )?;
    let bug = repo.commit("multiply by digest size without validation")?;
    // A later repository-wide accessor rename touches only identifier spellings.
    repo.write_file(
        "src/verify.c",
        "int verify(const EVP_MD *md) {\n    int n = EVP_MD_get_size(md);\n    return EVP_MD_get_size(md) * n;\n}\n",
    )?;
    let rename = repo.commit("treewide: rename EVP_MD_size to EVP_MD_get_size")?;
    repo.write_file(
        "src/verify.c",
        "int verify(const EVP_MD *md) {\n    int n = EVP_MD_get_size(md);\n    return EVP_MD_get_size(md) - n;\n}\n",
    )?;
    let fix = repo.commit("subtract digest size instead of multiplying")?;

    let git = repo.client();
    let report = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;
    let blame = baseline_blame(&git, fix.as_str())?;
    assert_eq!(blame.candidates.first(), Some(&rename));
    assert_eq!(top1_id(&report), Some(&bug));
    assert!(report.candidates.first().is_some_and(|c| {
        c.evidence
            .iter()
            .any(|e| matches!(e.kind, EvidenceKind::BlamePeeledThroughCosmetic { .. }))
    }));
    // The rename sweep may still appear through symbol-history or pickaxe evidence, but
    // never as a blamed author of the deleted line.
    assert!(report.candidates.iter().all(|c| {
        c.commit != rename
            || c.evidence.iter().all(|e| {
                !matches!(
                    e.kind,
                    EvidenceKind::DirectLineBlame { .. }
                        | EvidenceKind::BlamePeeledThroughCosmetic { .. }
                )
            })
    }));
    Ok(())
}

#[test]
fn scenario_31_partial_rename_is_not_peeled_through() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/sum.c",
        "int sum(int a, int b) {\n    int n = size(a);\n    n += size(b);\n    return n;\n}\n",
    )?;
    let _init = repo.commit("init sum")?;
    repo.write_file(
        "src/sum.c",
        "int sum(int a, int b) {\n    int n = size(a);\n    n -= size(b);\n    return n;\n}\n",
    )?;
    let _bug = repo.commit("flip accumulation sign")?;
    // Only the buggy line's `size` call is renamed: the other call keeps the old name,
    // so this is not a consistent rename sweep and must not be peeled through.
    repo.write_file(
        "src/sum.c",
        "int sum(int a, int b) {\n    int n = size(a);\n    n -= get_size(b);\n    return n;\n}\n",
    )?;
    let partial = repo.commit("rename one size call")?;
    repo.write_file(
        "src/sum.c",
        "int sum(int a, int b) {\n    int n = size(a);\n    n += size(b);\n    return n;\n}\n",
    )?;
    let fix = repo.commit("restore accumulation sign")?;

    let git = repo.client();
    let report = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;
    assert_eq!(top1_id(&report), Some(&partial));
    let partial_cand = report
        .candidates
        .iter()
        .find(|c| c.commit == partial)
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing partial rename candidate".to_owned(),
        })?;
    assert!(
        partial_cand
            .evidence
            .iter()
            .any(|e| matches!(e.kind, EvidenceKind::DirectLineBlame { .. })),
        "partial rename must keep direct blame: {:?}",
        partial_cand.evidence
    );
    Ok(())
}

#[test]
fn scenario_32_type_swap_is_not_a_rename_sweep() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/off.c",
        "int copy(off_t off_in) {\n    off_t tmp = off_in;\n    return tmp;\n}\n",
    )?;
    let _init = repo.commit("init copy")?;
    repo.write_file(
        "src/off.c",
        "int copy(off_t off_in) {\n    off_t tmp = off_in * 2;\n    return tmp;\n}\n",
    )?;
    let bug = repo.commit("double the offset")?;
    // The type swap rewrites the buggy line itself and has the same token shape as a
    // rename sweep, but it changes the type's width: not behavior-preserving.
    repo.write_file(
        "src/off.c",
        "int copy(off_t off_in) {\n    __off64_t tmp = off_in * 2;\n    return tmp;\n}\n",
    )?;
    let type_swap = repo.commit("use __off64_t for the temporary offset")?;
    repo.write_file(
        "src/off.c",
        "int copy(off_t off_in) {\n    __off64_t tmp = off_in;\n    return tmp;\n}\n",
    )?;
    let fix = repo.commit("stop doubling the offset")?;

    let git = repo.client();
    let report = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;
    let blame = baseline_blame(&git, fix.as_str())?;
    assert_eq!(blame.candidates.first(), Some(&type_swap));
    assert_eq!(top1_id(&report), Some(&type_swap));
    assert!(
        report.candidates.iter().all(|c| {
            c.commit != bug
                || c.evidence
                    .iter()
                    .all(|e| !matches!(e.kind, EvidenceKind::BlamePeeledThroughCosmetic { .. }))
        }),
        "a type swap must never be peeled through"
    );
    Ok(())
}

#[test]
fn scenario_33_guard_removed_and_restored_beats_intro_and_unrelated() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let body = "    int step1 = buf_len + 1;\n    int step2 = step1 + 2;\n    int step3 = step2 + 3;\n    int step4 = step3 + 4;\n";
    repo.write_file(
        "src/buf.c",
        &format!("int check_buf(int buf_len, int max_limit) {{\n    if (buf_len > max_limit) return -1;\n{body}    return step4;\n}}\n"),
    )?;
    let _init = repo.commit("init check_buf with bounds check")?;

    repo.write_file(
        "src/buf.c",
        &format!("int check_buf(int buf_len, int max_limit) {{\n{body}    return step4;\n}}\n"),
    )?;
    let dropped = repo.commit("simplify check_buf")?;

    repo.write_file(
        "src/buf.c",
        "int check_buf(int buf_len, int max_limit) {\n    int step1 = buf_len + 10;\n    int step2 = step1 + 2;\n    int step3 = step2 + 3;\n    int step4 = step3 + 4;\n    return step4;\n}\n",
    )?;
    let unrelated = repo.commit("adjust step1")?;

    repo.write_file(
        "src/buf.c",
        "int check_buf(int buf_len, int max_limit) {\n    if (buf_len > max_limit) return -1;\n    int step1 = buf_len + 10;\n    int step2 = step1 + 2;\n    int step3 = step2 + 3;\n    int step4 = step3 + 4;\n    return step4;\n}\n",
    )?;
    let fix = repo.commit("restore bounds check")?;

    let git = repo.client();
    let report = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;
    let blame = baseline_blame(&git, fix.as_str())?;
    assert_ne!(blame.candidates.first(), Some(&dropped));
    assert_eq!(top1_id(&report), Some(&dropped));
    assert_ne!(top1_id(&report), Some(&unrelated));
    assert!(report.candidates.first().is_some_and(|c| {
        c.evidence
            .iter()
            .any(|e| matches!(e.kind, EvidenceKind::GuardRemoved { .. }))
    }));
    Ok(())
}

#[test]
fn scenario_34_dropped_cleanup_call_restored_attributes_split() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let tail = "    int a = 1;\n    int b = a + 2;\n    int c = b + 3;\n    return c;\n";
    repo.write_file(
        "src/pci.c",
        &format!("int teardown_dev(int pbdev) {{\n    fmb_timer_free(pbdev);\n{tail}}}\n"),
    )?;
    let _init = repo.commit("init teardown_dev")?;

    repo.write_file(
        "src/pci.c",
        &format!("int teardown_dev(int pbdev) {{\n{tail}}}\n"),
    )?;
    let split = repo.commit("split unplug handler")?;

    repo.write_file(
        "src/pci.c",
        "int teardown_dev(int pbdev) {\n    int a = 9;\n    int b = a + 2;\n    int c = b + 3;\n    return c;\n}\n",
    )?;
    let _unrelated = repo.commit("tweak local constant")?;

    repo.write_file(
        "src/pci.c",
        "int teardown_dev(int pbdev) {\n    fmb_timer_free(pbdev);\n    int a = 9;\n    int b = a + 2;\n    int c = b + 3;\n    return c;\n}\n",
    )?;
    let fix = repo.commit("restore timer free")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    assert_eq!(top1_id(&report), Some(&split));
    assert!(report.candidates.first().is_some_and(|c| {
        c.evidence.iter().any(|e| {
            matches!(&e.kind, EvidenceKind::GuardRemoved { token, .. } if token == "fmb_timer_free")
        })
    }));
    Ok(())
}

#[test]
fn scenario_35_in_file_guard_move_not_reported_as_guard_removed() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "src/pkt.c",
        "int handle_pkt(int pkt_len, int max_pkt) {\n    if (pkt_len > max_pkt) return -1;\n    int r = pkt_len + 1;\n    return r;\n}\n",
    )?;
    let _init = repo.commit("init handle_pkt")?;

    repo.write_file(
        "src/pkt.c",
        "int handle_pkt(int pkt_len, int max_pkt) {\n    int r = pkt_len + 1;\n    if (pkt_len > max_pkt) return -1;\n    return r;\n}\n",
    )?;
    let moved = repo.commit("reorder guard inside handle_pkt")?;

    repo.write_file(
        "src/pkt.c",
        "int handle_pkt(int pkt_len, int max_pkt) {\n    if (pkt_len > max_pkt) return -1;\n    int r = pkt_len + 1;\n    if (pkt_len > max_pkt) return -1;\n    return r;\n}\n",
    )?;
    let fix = repo.commit("re-add early guard")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    assert!(
        report.candidates.iter().all(|c| {
            c.commit != moved
                || c.evidence
                    .iter()
                    .all(|e| !matches!(e.kind, EvidenceKind::GuardRemoved { .. }))
        }),
        "an in-file guard move must not emit GuardRemoved"
    );
    Ok(())
}

#[test]
fn scenario_36_operand_introduced_attributes_new_unchecked_member() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let filler = "    int v1 = 1;\n    int v2 = 2;\n    int v3 = 3;\n    int v4 = 4;\n";
    repo.write_file(
        "src/flash.c",
        &format!("struct PFlash {{ int blk_offset; }};\nint load_image(struct PFlash *pfl) {{\n{filler}    return pfl ? 0 : -1;\n}}\n"),
    )?;
    let _init = repo.commit("init load_image")?;

    repo.write_file(
        "src/flash.c",
        &format!("struct PFlash {{ int blk_offset; }};\nint load_image(struct PFlash *pfl) {{\n    int off = pfl->blk_offset;\n{filler}    return off;\n}}\n"),
    )?;
    let add_member = repo.commit("use pfl->blk_offset in load_image")?;

    repo.write_file(
        "src/flash.c",
        "struct PFlash { int blk_offset; };\nint load_image(struct PFlash *pfl) {\n    int off = pfl->blk_offset;\n    int v1 = 1;\n    int v2 = 2;\n    int v3 = 3;\n    int v4 = 99;\n    return off + v4;\n}\n",
    )?;
    let _unrelated = repo.commit("tweak v4")?;

    repo.write_file(
        "src/flash.c",
        "struct PFlash { int blk_offset; };\nint load_image(struct PFlash *pfl) {\n    int off = pfl->blk_offset;\n    int v1 = 1;\n    int v2 = 2;\n    int v3 = 3;\n    int v4 = 99;\n    if (pfl->blk_offset >= 100) return -1;\n    return off + v4;\n}\n",
    )?;
    let fix = repo.commit("validate pfl->blk_offset")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    let member_cand = report
        .candidates
        .iter()
        .find(|c| c.commit == add_member)
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing add_member candidate".to_owned(),
        })?;
    assert!(
        member_cand.evidence.iter().any(|e| matches!(
            &e.kind,
            EvidenceKind::OperandIntroduced {
                token,
                in_existing_symbol: true,
                ..
            } if token == "blk_offset"
        )),
        "expected OperandIntroduced for blk_offset: {:?}",
        member_cand.evidence
    );
    Ok(())
}

#[test]
fn scenario_37_pure_add_follows_directory_rename_in_symbol_history() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file(
        "contrib/vuser/mod.c",
        "int vu_set_mem(int count) {\n    int a = 1;\n    int b = a + count;\n    return b;\n}\n",
    )?;
    let init = repo.commit("add vu_set_mem")?;

    repo.rename_file("contrib/vuser/mod.c", "subprojects/vuser/mod.c")?;
    let moved = repo.commit("move vuser into subprojects")?;

    repo.write_file(
        "subprojects/vuser/mod.c",
        "int vu_set_mem(int count) {\n    if (count > 8) return -1;\n    int a = 1;\n    int b = a + count;\n    return b;\n}\n",
    )?;
    let fix = repo.commit("bound count in vu_set_mem")?;

    let report = analyze_commit(&repo.client(), fix.as_str(), &CandidateConfig::default())?;
    let init_cand = report
        .candidates
        .iter()
        .find(|c| c.commit == init)
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "pre-rename init commit missing from candidates".to_owned(),
        })?;
    assert!(
        init_cand
            .evidence
            .iter()
            .any(|e| matches!(e.kind, EvidenceKind::SymbolIntroduced { .. })),
        "expected SymbolIntroduced on pre-rename commit: {:?}",
        init_cand.evidence
    );
    assert!(
        report.candidates.iter().all(|c| {
            c.commit != moved
                || c.evidence
                    .iter()
                    .all(|e| !matches!(e.kind, EvidenceKind::SymbolIntroduced { .. }))
        }),
        "directory rename commit must not be marked SymbolIntroduced"
    );
    Ok(())
}

#[test]
fn scenario_38_pure_add_guard_zero_leakage_from_fix_message() -> Result<()> {
    let mut clean_repo = TestRepo::new()?;
    let mut noisy_repo = TestRepo::new()?;
    for repo in [&mut clean_repo, &mut noisy_repo] {
        repo.write_file(
            "src/g.c",
            "int handle(int nitems, int limit) {\n    if (nitems > limit) return -1;\n    return nitems;\n}\n",
        )?;
        let _ = repo.commit("init")?;
        repo.write_file(
            "src/g.c",
            "int handle(int nitems, int limit) {\n    return nitems;\n}\n",
        )?;
        let _ = repo.commit("drop check")?;
        repo.write_file(
            "src/g.c",
            "int handle(int nitems, int limit) {\n    if (nitems > limit) return -1;\n    return nitems;\n}\n",
        )?;
    }
    let clean_fix = clean_repo.commit("fix")?;
    let init_short = noisy_repo.git(&["rev-parse", "--short=12", "HEAD~1"])?;
    let noisy_fix = noisy_repo.commit(&format!(
        "fix: fake_guard_tok_xyz nitems_decoy\n\nFixes: {init_short}"
    ))?;

    let cfg = CandidateConfig::default();
    let r_clean = analyze_commit(&clean_repo.client(), clean_fix.as_str(), &cfg)?;
    let r_noisy = analyze_commit(&noisy_repo.client(), noisy_fix.as_str(), &cfg)?;

    let strip = |r: &git_cause::ranking::CauseReport| {
        r.candidates
            .iter()
            .map(|c| (c.commit.clone(), c.score, c.evidence.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(strip(&r_clean), strip(&r_noisy));
    assert_eq!(r_clean.confidence, r_noisy.confidence);
    Ok(())
}
