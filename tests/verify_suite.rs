//! Adversarial integration tests covering throwaway worktrees, DAG bisect,
//! candidate-revert confirmation, pre-flight guards, and CLI verification commands.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use git_cause::bisect::BisectOutcome;
use git_cause::candidates::{CandidateConfig, EvidenceKind};
use git_cause::error::{CauseError, Result};
use git_cause::git::{CachingGit, CliGit};
use git_cause::ranking::{CauseReport, analyze_commit, apply_verification};
use git_cause::types::{CommitId, Confidence};
use git_cause::verify::{
    RevertVerdict, VerificationReport, VerificationStatus, VerifyConfig, verify_for_fix,
    verify_standalone,
};
use git_cause::worktree::ShellReproRunner;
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

    fn merge_no_ff(&mut self, branch: &str, message: &str) -> Result<CommitId> {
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
            .args(["merge", "--no-ff", "-q", "-m", message, branch])
            .output()?;
        if !output.status.success() {
            return Err(CauseError::GitCommandFailed {
                args: vec!["merge".to_owned(), branch.to_owned()],
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        CommitId::parse(&self.git(&["rev-parse", "HEAD"])?)
    }

    fn worktree_count(&self) -> Result<usize> {
        let out = self.git(&["worktree", "list", "--porcelain"])?;
        Ok(out
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count())
    }

    fn client(&self) -> CachingGit<CliGit> {
        CachingGit::new(CliGit::new(self.dir.path()))
    }
}

fn verify_cfg() -> VerifyConfig {
    VerifyConfig {
        timeout: Duration::from_secs(10),
        ..VerifyConfig::default()
    }
}

#[test]
fn scenario_v1_cross_file_hidden_bug_found_by_bisect_and_revert() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("config.txt", "mode=safe\n")?;
    repo.write_file("src/app.rs", "pub fn run() -> &'static str { \"ok\" }\n")?;
    let _init = repo.commit("init")?;

    repo.write_file("config.txt", "mode=broken\n")?;
    let hidden_bug = repo.commit("flip config mode")?;

    repo.write_file("src/app.rs", "pub fn run() -> &'static str { \"v2\" }\n")?;
    let _noise = repo.commit("bump app label")?;

    // Fix patches src/app.rs only, never touching config.txt.
    repo.write_file(
        "src/app.rs",
        "pub fn run() -> &'static str { \"patched\" }\n",
    )?;
    let fix = repo.commit("fix broken mode in app")?;

    let check_cmd = "grep -q 'patched' src/app.rs || grep -q 'mode=safe' config.txt";
    let git = repo.client();
    let stage1 = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;
    // Deterministic analysis only saw src/app.rs history, never config.txt.
    assert!(!stage1.candidates.iter().any(|c| c.commit == hidden_bug));

    let runner = ShellReproRunner::new(check_cmd, Duration::from_secs(10));
    let ver = verify_for_fix(&git, repo.path(), &stage1, &runner, &verify_cfg())?;
    assert_eq!(ver.status, VerificationStatus::Completed);
    assert_eq!(
        ver.bisect,
        Some(BisectOutcome::ExactFirstBad {
            commit: hidden_bug.clone()
        })
    );

    let fused = apply_verification(stage1, ver, &git)?;
    let top = fused
        .candidates
        .first()
        .ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing top candidate".to_owned(),
        })?;
    assert_eq!(top.commit, hidden_bug);
    assert_eq!(fused.confidence, Confidence::High);
    assert!(
        top.evidence
            .iter()
            .any(|e| matches!(e.kind, EvidenceKind::BisectFirstBad))
    );
    assert!(
        top.evidence
            .iter()
            .any(|e| matches!(e.kind, EvidenceKind::RevertConfirmedFix))
    );
    assert_eq!(repo.worktree_count()?, 1);
    Ok(())
}

#[test]
fn scenario_v2_revert_breaks_tie_between_two_candidates() -> Result<()> {
    let mut repo = TestRepo::new()?;
    let pad = "    let p1 = 10;\n    let p2 = 20;\n    let p3 = 30;\n    let p4 = 40;\n    let p5 = 50;\n";
    repo.write_file(
        "src/svc.rs",
        &format!("pub fn check() -> i32 {{\n    let a = 1;\n{pad}    let b = 2;\n    a + b + p1 + p2 + p3 + p4 + p5\n}}\n"),
    )?;
    let _init = repo.commit("init")?;

    repo.write_file(
        "src/svc.rs",
        &format!("pub fn check() -> i32 {{\n    let a = 99;\n{pad}    let b = 2;\n    a + b + p1 + p2 + p3 + p4 + p5\n}}\n"),
    )?;
    let bug = repo.commit("break a constant")?;

    repo.write_file(
        "src/svc.rs",
        &format!("pub fn check() -> i32 {{\n    let a = 99;\n{pad}    let b = 3;\n    a + b + p1 + p2 + p3 + p4 + p5\n}}\n"),
    )?;
    let decoy = repo.commit("tweak unrelated b constant")?;

    repo.write_file(
        "src/svc.rs",
        &format!("pub fn check() -> i32 {{\n    let a = 1;\n{pad}    let b = 3;\n    a + b + p1 + p2 + p3 + p4 + p5\n}}\n"),
    )?;
    let fix = repo.commit("restore a constant")?;

    let check_cmd = "grep -q 'let a = 1;' src/svc.rs";
    let git = repo.client();
    let stage1 = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;
    let runner = ShellReproRunner::new(check_cmd, Duration::from_secs(10));
    let ver = verify_for_fix(&git, repo.path(), &stage1, &runner, &verify_cfg())?;

    let bug_rev = ver.reverts.iter().find(|r| r.commit == bug);
    let decoy_rev = ver.reverts.iter().find(|r| r.commit == decoy);
    assert_eq!(
        bug_rev.map(|r| r.verdict),
        Some(RevertVerdict::ConfirmedFixByRevert)
    );
    assert_eq!(
        decoy_rev.map(|r| r.verdict),
        Some(RevertVerdict::RevertDidNotFix)
    );

    let fused = apply_verification(stage1, ver, &git)?;
    assert_eq!(fused.candidates.first().map(|c| &c.commit), Some(&bug));
    assert_eq!(fused.confidence, Confidence::High);
    Ok(())
}

#[test]
fn scenario_v3_revert_conflict_still_isolated_by_exact_bisect() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/core.rs", "pub fn val() -> i32 { 1 }\n")?;
    let _init = repo.commit("init")?;

    // Bug introduced on line 1.
    repo.write_file("src/core.rs", "pub fn val() -> i32 { -1 }\n")?;
    let bug = repo.commit("introduce negative val")?;

    // Later commit rewrites the exact same line while keeping the bug -> revert conflict.
    repo.write_file(
        "src/core.rs",
        "pub fn val() -> i32 { -1 /* rewritten */ }\n",
    )?;
    let _rewrite = repo.commit("annotate negative val")?;

    repo.write_file("src/core.rs", "pub fn val() -> i32 { 1 /* rewritten */ }\n")?;
    let fix = repo.commit("restore positive val")?;

    let check_cmd = "! grep -q -- '-1' src/core.rs";
    let git = repo.client();
    let stage1 = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;
    let runner = ShellReproRunner::new(check_cmd, Duration::from_secs(10));
    let ver = verify_for_fix(&git, repo.path(), &stage1, &runner, &verify_cfg())?;

    assert_eq!(
        ver.bisect,
        Some(BisectOutcome::ExactFirstBad {
            commit: bug.clone()
        })
    );
    let bug_rev = ver.reverts.iter().find(|r| r.commit == bug);
    assert_eq!(bug_rev.map(|r| r.verdict), Some(RevertVerdict::Conflict));

    let fused = apply_verification(stage1, ver, &git)?;
    assert_eq!(fused.candidates.first().map(|c| &c.commit), Some(&bug));
    assert_eq!(fused.confidence, Confidence::High);
    assert_eq!(repo.worktree_count()?, 1);
    Ok(())
}

#[test]
fn scenario_v4_skipped_commits_exit_125_away_and_adjacent() -> Result<()> {
    // Subcase A: skipped commit is away from the bug boundary -> exact first-bad found.
    let mut repo_a = TestRepo::new()?;
    repo_a.write_file("state.txt", "good\n")?;
    let good_a = repo_a.commit("good")?;
    repo_a.write_file("state.txt", "skip\n")?;
    let _skip_a = repo_a.commit("broken build")?;
    repo_a.write_file("state.txt", "good2\n")?;
    let _good2_a = repo_a.commit("fix build")?;
    repo_a.write_file("state.txt", "bad\n")?;
    let bug_a = repo_a.commit("introduce bug")?;
    repo_a.write_file("state.txt", "bad2\n")?;
    let bad_a = repo_a.commit("later commit")?;

    let repro = "grep -q 'skip' state.txt && exit 125; ! grep -q 'bad' state.txt";
    let runner = ShellReproRunner::new(repro, Duration::from_secs(10));
    let cfg_a = VerifyConfig {
        good_rev: Some(good_a.as_str().to_owned()),
        ..verify_cfg()
    };
    let ver_a = verify_standalone(
        &repo_a.client(),
        repo_a.path(),
        bad_a.as_str(),
        &runner,
        &cfg_a,
    )?;
    assert_eq!(
        ver_a.bisect,
        Some(BisectOutcome::ExactFirstBad { commit: bug_a })
    );

    // Subcase B: skipped commit sits directly before the bug -> ambiguous boundary.
    let mut repo_b = TestRepo::new()?;
    repo_b.write_file("state.txt", "good\n")?;
    let good_b = repo_b.commit("good")?;
    repo_b.write_file("state.txt", "skip\n")?;
    let skip_b = repo_b.commit("broken build before bug")?;
    repo_b.write_file("state.txt", "bad\n")?;
    let bug_b = repo_b.commit("introduce bug right after skip")?;

    let cfg_b = VerifyConfig {
        good_rev: Some(good_b.as_str().to_owned()),
        ..verify_cfg()
    };
    let ver_b = verify_standalone(
        &repo_b.client(),
        repo_b.path(),
        bug_b.as_str(),
        &runner,
        &cfg_b,
    )?;
    match ver_b.bisect {
        Some(BisectOutcome::AmbiguousWithSkipped {
            bad_commit,
            candidates,
        }) => {
            assert_eq!(bad_commit, bug_b);
            assert!(candidates.contains(&skip_b));
            assert!(candidates.contains(&bug_b));
        }
        other => {
            return Err(CauseError::BisectError {
                detail: format!("expected AmbiguousWithSkipped, got {other:?}"),
            });
        }
    }
    Ok(())
}

#[test]
fn scenario_v5_diamond_merge_dag_branch_and_merge_bugs() -> Result<()> {
    // Subcase A: bug lives on side branch.
    let mut repo_a = TestRepo::new()?;
    repo_a.write_file("main.txt", "ok\n")?;
    repo_a.write_file("feat.txt", "ok\n")?;
    let base_a = repo_a.commit("base")?;
    repo_a.git(&["checkout", "-q", "-b", "feat"])?;
    repo_a.write_file("feat.txt", "bad\n")?;
    let branch_bug = repo_a.commit("break feat branch")?;
    repo_a.git(&["checkout", "-q", "main"])?;
    repo_a.write_file("main.txt", "ok2\n")?;
    let _main_ok = repo_a.commit("main progress")?;
    let merge_a = repo_a.merge_no_ff("feat", "merge feat")?;

    let check_a = "! grep -q 'bad' feat.txt";
    let runner_a = ShellReproRunner::new(check_a, Duration::from_secs(10));
    let cfg_a = VerifyConfig {
        good_rev: Some(base_a.as_str().to_owned()),
        ..verify_cfg()
    };
    let ver_a = verify_standalone(
        &repo_a.client(),
        repo_a.path(),
        merge_a.as_str(),
        &runner_a,
        &cfg_a,
    )?;
    assert_eq!(
        ver_a.bisect,
        Some(BisectOutcome::ExactFirstBad { commit: branch_bug })
    );

    // Subcase B: both parents pass; merge commit introduces combined interaction bug.
    let mut repo_b = TestRepo::new()?;
    repo_b.write_file("left.txt", "0\n")?;
    repo_b.write_file("right.txt", "0\n")?;
    let base_b = repo_b.commit("base")?;
    repo_b.git(&["checkout", "-q", "-b", "feat"])?;
    repo_b.write_file("right.txt", "1\n")?;
    let _right = repo_b.commit("set right=1")?;
    repo_b.git(&["checkout", "-q", "main"])?;
    repo_b.write_file("left.txt", "1\n")?;
    let _left = repo_b.commit("set left=1")?;
    let merge_bug = repo_b.merge_no_ff("feat", "merge interaction")?;

    // Fails only when BOTH left.txt and right.txt equal 1.
    let check_b = "! (grep -q '1' left.txt && grep -q '1' right.txt)";
    let runner_b = ShellReproRunner::new(check_b, Duration::from_secs(10));
    let cfg_b = VerifyConfig {
        good_rev: Some(base_b.as_str().to_owned()),
        ..verify_cfg()
    };
    let ver_b = verify_standalone(
        &repo_b.client(),
        repo_b.path(),
        merge_bug.as_str(),
        &runner_b,
        &cfg_b,
    )?;
    assert_eq!(
        ver_b.bisect,
        Some(BisectOutcome::ExactFirstBad { commit: merge_bug })
    );
    Ok(())
}

#[test]
fn scenario_v6_standalone_exponential_backoff_and_root_bug() -> Result<()> {
    // 12-commit history with no --good supplied: backoff locates bug at commit #8.
    let mut repo = TestRepo::new()?;
    let mut bug = None;
    for idx in 1..=12_u32 {
        let content = if idx >= 8 {
            format!("FAIL {idx}\n")
        } else {
            format!("PASS {idx}\n")
        };
        repo.write_file("status.txt", &content)?;
        let id = repo.commit(&format!("commit {idx}"))?;
        if idx == 8 {
            bug = Some(id);
        }
    }
    let expected = bug.ok_or_else(|| CauseError::BisectError {
        detail: "bug commit missing".to_owned(),
    })?;
    let runner = ShellReproRunner::new("grep -q 'PASS' status.txt", Duration::from_secs(10));
    let ver = verify_standalone(&repo.client(), repo.path(), "HEAD", &runner, &verify_cfg())?;
    assert_eq!(ver.status, VerificationStatus::Completed);
    assert_eq!(
        ver.bisect,
        Some(BisectOutcome::ExactFirstBad { commit: expected })
    );
    assert!(ver.good_commit.is_some());

    // Root-commit bug.
    let mut root_repo = TestRepo::new()?;
    root_repo.write_file("status.txt", "FAIL\n")?;
    let root = root_repo.commit("root broken")?;
    root_repo.write_file("other.txt", "x\n")?;
    let _c2 = root_repo.commit("second")?;
    let root_ver = verify_standalone(
        &root_repo.client(),
        root_repo.path(),
        "HEAD",
        &runner,
        &verify_cfg(),
    )?;
    assert_eq!(
        root_ver.bisect,
        Some(BisectOutcome::BugPresentAtRoot { root })
    );
    Ok(())
}

#[test]
fn scenario_v7_invalid_repro_preserves_stage1_report() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/lib.rs", "pub fn f() -> i32 { 1 }\n")?;
    let _init = repo.commit("init")?;
    repo.write_file("src/lib.rs", "pub fn f() -> i32 { 2 }\n")?;
    let bug = repo.commit("bug")?;
    repo.write_file("src/lib.rs", "pub fn f() -> i32 { 1 }\n")?;
    let fix = repo.commit("fix")?;

    let git = repo.client();
    let stage1 = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;

    let always_pass = ShellReproRunner::new("exit 0", Duration::from_secs(5));
    let ver_pass = verify_for_fix(&git, repo.path(), &stage1, &always_pass, &verify_cfg())?;
    assert_eq!(ver_pass.status, VerificationStatus::InvalidReproBadPassed);
    let fused_pass = apply_verification(stage1.clone(), ver_pass, &git)?;
    assert_eq!(fused_pass.candidates.first().map(|c| &c.commit), Some(&bug));
    assert_eq!(
        fused_pass.candidates.first().map(|c| c.score),
        stage1.candidates.first().map(|c| c.score)
    );

    let always_fail = ShellReproRunner::new("exit 1", Duration::from_secs(5));
    let ver_fail = verify_for_fix(&git, repo.path(), &stage1, &always_fail, &verify_cfg())?;
    assert_eq!(ver_fail.status, VerificationStatus::InvalidReproFixFailed);
    let fused_fail = apply_verification(stage1.clone(), ver_fail, &git)?;
    assert_eq!(
        fused_fail.candidates.first().map(|c| c.score),
        stage1.candidates.first().map(|c| c.score)
    );
    Ok(())
}

#[test]
fn scenario_v8_primary_worktree_untouched_and_zero_leaked_worktrees() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("flag.txt", "ok\n")?;
    let _init = repo.commit("init")?;
    repo.write_file("flag.txt", "bad\n")?;
    let _bug = repo.commit("break flag")?;
    repo.write_file("flag.txt", "ok\n")?;
    let fix = repo.commit("fix flag")?;

    // Leave uncommitted dirty state in the user's primary working tree.
    repo.write_file("flag.txt", "DIRTY_USER_EDIT\n")?;
    repo.write_file("untracked.tmp", "keep me\n")?;

    let runner = ShellReproRunner::new("grep -q 'ok' flag.txt", Duration::from_secs(10));
    let git = repo.client();
    let stage1 = analyze_commit(&git, fix.as_str(), &CandidateConfig::default())?;
    let _ = verify_for_fix(&git, repo.path(), &stage1, &runner, &verify_cfg())?;
    let _ = verify_standalone(&git, repo.path(), "HEAD~1", &runner, &verify_cfg())?;

    assert_eq!(
        fs::read_to_string(repo.path().join("flag.txt"))?,
        "DIRTY_USER_EDIT\n"
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("untracked.tmp"))?,
        "keep me\n"
    );
    assert_eq!(repo.worktree_count()?, 1);
    Ok(())
}

#[test]
fn scenario_v9_cli_analyze_repro_and_verify_json_smoke() -> Result<()> {
    let mut repo = TestRepo::new()?;
    repo.write_file("src/val.rs", "pub fn v() -> i32 { 1 }\n")?;
    let _init = repo.commit("init")?;
    repo.write_file("src/val.rs", "pub fn v() -> i32 { 9 }\n")?;
    let bug = repo.commit("break val")?;
    repo.write_file("src/val.rs", "pub fn v() -> i32 { 1 }\n")?;
    let fix = repo.commit("fix val")?;

    let bin = env!("CARGO_BIN_EXE_git-cause");
    let check_cmd = "grep -q '{ 1 }' src/val.rs";

    let analyze_txt = Command::new(bin)
        .args(["analyze", fix.as_str(), "--repo"])
        .arg(repo.path())
        .args(["--repro", check_cmd, "--explain"])
        .output()?;
    assert!(analyze_txt.status.success());
    let txt = String::from_utf8_lossy(&analyze_txt.stdout);
    assert!(txt.contains("verified: bisect+revert"));
    assert!(txt.contains(bug.short()));

    let analyze_json = Command::new(bin)
        .args(["analyze", fix.as_str(), "--repo"])
        .arg(repo.path())
        .args(["--repro", check_cmd, "--json"])
        .output()?;
    assert!(analyze_json.status.success());
    let parsed: CauseReport = serde_json::from_slice(&analyze_json.stdout)?;
    assert_eq!(parsed.candidates.first().map(|c| &c.commit), Some(&bug));
    assert_eq!(parsed.confidence, Confidence::High);

    let verify_json = Command::new(bin)
        .args([
            "verify",
            "--repro",
            check_cmd,
            "--bad",
            bug.as_str(),
            "--repo",
        ])
        .arg(repo.path())
        .arg("--json")
        .output()?;
    assert!(verify_json.status.success());
    let parsed_ver: VerificationReport = serde_json::from_slice(&verify_json.stdout)?;
    assert_eq!(parsed_ver.status, VerificationStatus::Completed);
    assert_eq!(
        parsed_ver.bisect,
        Some(BisectOutcome::ExactFirstBad { commit: bug })
    );
    assert_eq!(repo.worktree_count()?, 1);
    Ok(())
}
