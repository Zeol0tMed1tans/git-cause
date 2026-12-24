//! RAII throwaway git worktree manager and timeout-safe shell repro runner.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crate::bisect::ReproOutcome;
use crate::error::{CauseError, Result};
use crate::types::CommitId;

const OUTPUT_TAIL_BYTES: u64 = 2048;
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Result of attempting `git revert --no-commit` inside the throwaway worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevertApplyOutcome {
    /// Revert applied cleanly with no conflicts.
    Clean,
    /// Revert could not be applied cleanly (conflict or non-applicable change); tree was reset.
    Conflict,
    /// Target commit is a root commit and cannot be reverted directly.
    RootCommit,
}

/// Output captured from a single reproduction command execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReproExecution {
    /// Mapped bisect outcome (`Pass`, `Fail`, `Skip`, or `TimedOut`).
    pub outcome: ReproOutcome,
    /// Wall-clock elapsed time in milliseconds.
    pub duration_ms: u64,
    /// Tail of combined stdout and stderr (trimmed, capped at 2 KiB).
    pub output_tail: String,
}

/// Interface for executing a reproduction check inside a checked-out worktree.
pub trait ReproRunner {
    /// Executes the reproduction command with `worktree_path` as its working directory.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::ReproError`] or [`CauseError::Io`] if spawning fails.
    fn run(&self, worktree_path: &Path) -> Result<ReproExecution>;
}

/// Shell-based [`ReproRunner`] with temp-file output capture (deadlock-free) and timeout.
#[derive(Clone, Debug)]
pub struct ShellReproRunner {
    command: String,
    timeout: Duration,
}

impl ShellReproRunner {
    /// Constructs a runner executing `command` via `sh -c` with a per-probe `timeout`.
    #[must_use]
    pub fn new(command: impl Into<String>, timeout: Duration) -> Self {
        Self {
            command: command.into(),
            timeout,
        }
    }

    /// Returns the shell command string.
    #[must_use]
    pub fn command(&self) -> &str {
        &self.command
    }

    /// Returns the per-probe timeout.
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }
}

impl ReproRunner for ShellReproRunner {
    fn run(&self, worktree_path: &Path) -> Result<ReproExecution> {
        let mut out_file = tempfile::tempfile()?;
        let err_file = out_file.try_clone()?;

        let start = Instant::now();
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(&self.command)
            .current_dir(worktree_path)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out_file.try_clone()?))
            .stderr(Stdio::from(err_file));
        // On Unix, place the repro in its own process group so a timeout can kill the
        // whole process tree (e.g. `cargo test` children), not just the `sh` wrapper —
        // orphaned grandchildren would otherwise keep running and interfere with the
        // next probe's checkout in the throwaway worktree.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|err| CauseError::ReproError {
            command: self.command.clone(),
            detail: err.to_string(),
        })?;

        let status = loop {
            if let Some(exit) = child.try_wait().map_err(|err| CauseError::ReproError {
                command: self.command.clone(),
                detail: err.to_string(),
            })? {
                break Some(exit);
            }
            if start.elapsed() >= self.timeout {
                kill_process_tree(&mut child);
                break None;
            }
            thread::sleep(POLL_INTERVAL);
        };

        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let output_tail = read_file_tail(&mut out_file);
        let outcome = status.map_or(ReproOutcome::TimedOut, |exit| match exit.code() {
            Some(0) => ReproOutcome::Pass,
            Some(125) => ReproOutcome::Skip,
            other => ReproOutcome::Fail { exit_code: other },
        });

        Ok(ReproExecution {
            outcome,
            duration_ms,
            output_tail,
        })
    }
}

/// Kills the entire process group led by `child` (when isolated) and reaps the child.
///
/// On Unix the repro is spawned with `process_group(0)`, so its pid is also its process
/// group id. We signal the group using the shell's `kill` builtin (no `unsafe`, no libc):
/// the group id is passed as `$1` so the leading `-` is never parsed as an option.
#[cfg(unix)]
fn kill_process_tree(child: &mut std::process::Child) {
    let _ = Command::new("sh")
        .arg("-c")
        .args(["kill -s KILL -- \"-$1\" 2>/dev/null", "sh"])
        .arg(child.id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    // Fallback in case the group signal did not reach the direct child.
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(unix))]
fn kill_process_tree(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// RAII wrapper around a detached throwaway `git worktree`.
///
/// Never modifies the primary repository's working tree, index, or `HEAD`.
/// Guarantees removal and pruning on [`Drop`].
pub struct WorktreeGuard {
    repo_root: PathBuf,
    // Kept alive so the directory persists until after `git worktree remove`.
    _temp_dir: TempDir,
    worktree_path: PathBuf,
    cleaned_up: bool,
}

impl WorktreeGuard {
    /// Attaches a fresh detached throwaway worktree at `start_commit`.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::WorktreeError`] if creating the worktree fails.
    pub fn create(repo_root: &Path, start_commit: &CommitId) -> Result<Self> {
        let temp_dir = TempDir::new()?;
        let worktree_path = temp_dir.path().join("wt");
        let output = Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args([
                "-c",
                "core.quotePath=false",
                "-c",
                "color.ui=never",
                "--no-pager",
                "worktree",
                "add",
                "--detach",
                "--quiet",
            ])
            .arg(&worktree_path)
            .arg(start_commit.as_str())
            .output()?;
        if !output.status.success() {
            return Err(CauseError::WorktreeError {
                detail: format!(
                    "git worktree add failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            });
        }
        Ok(Self {
            repo_root: repo_root.to_path_buf(),
            _temp_dir: temp_dir,
            worktree_path,
            cleaned_up: false,
        })
    }

    /// Returns the filesystem path of the throwaway worktree.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.worktree_path
    }

    /// Resets any pending state and checks out `commit` in detached `HEAD` mode.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::WorktreeError`] if resetting or checking out fails.
    pub fn checkout(&self, commit: &CommitId) -> Result<()> {
        self.abort_and_reset()?;
        run_wt_git(
            &self.worktree_path,
            &[
                "checkout",
                "--detach",
                "--force",
                "--quiet",
                commit.as_str(),
            ],
        )
    }

    /// Attempts `git revert --no-commit` on the currently checked-out tree.
    ///
    /// On conflict or non-zero exit, aborts the revert and resets the worktree cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::WorktreeError`] if resetting after a failed revert fails.
    pub fn try_revert_no_commit(
        &self,
        commit: &CommitId,
        parent_count: usize,
    ) -> Result<RevertApplyOutcome> {
        if parent_count == 0 {
            return Ok(RevertApplyOutcome::RootCommit);
        }
        let mut args = vec!["revert", "--no-commit"];
        if parent_count > 1 {
            args.push("-m");
            args.push("1");
        }
        args.push(commit.as_str());

        let output = Command::new("git")
            .arg("-C")
            .arg(&self.worktree_path)
            .args([
                "-c",
                "core.quotePath=false",
                "-c",
                "color.ui=never",
                "--no-pager",
            ])
            .args(&args)
            .output()?;
        if output.status.success() {
            return Ok(RevertApplyOutcome::Clean);
        }
        self.abort_and_reset()?;
        Ok(RevertApplyOutcome::Conflict)
    }

    /// Explicitly removes and prunes the throwaway worktree, surfacing errors.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::WorktreeError`] if `git worktree remove` fails.
    pub fn cleanup(mut self) -> Result<()> {
        let res = self.remove_worktree();
        self.cleaned_up = true;
        res
    }

    fn abort_and_reset(&self) -> Result<()> {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&self.worktree_path)
            .args(["revert", "--abort"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        run_wt_git(&self.worktree_path, &["reset", "--hard", "--quiet"])?;
        run_wt_git(&self.worktree_path, &["clean", "-fd", "--quiet"])
    }

    fn remove_worktree(&self) -> Result<()> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.repo_root)
            .args(["worktree", "remove", "--force"])
            .arg(&self.worktree_path)
            .output()?;
        let _ = Command::new("git")
            .arg("-C")
            .arg(&self.repo_root)
            .args(["worktree", "prune"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !output.status.success() {
            return Err(CauseError::WorktreeError {
                detail: format!(
                    "git worktree remove failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            });
        }
        Ok(())
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        if self.cleaned_up {
            return;
        }
        let _ = self.remove_worktree();
        self.cleaned_up = true;
    }
}

fn run_wt_git(wt_path: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(wt_path)
        .args([
            "-c",
            "core.quotePath=false",
            "-c",
            "color.ui=never",
            "--no-pager",
        ])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(CauseError::WorktreeError {
            detail: format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    Ok(())
}

fn read_file_tail(file: &mut std::fs::File) -> String {
    let Ok(len) = file.seek(SeekFrom::End(0)) else {
        return String::new();
    };
    let start = len.saturating_sub(OUTPUT_TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_runner_maps_exit_codes_timeout_and_large_output() -> Result<()> {
        let dir = TempDir::new()?;

        let pass = ShellReproRunner::new("exit 0", Duration::from_secs(5)).run(dir.path())?;
        assert_eq!(pass.outcome, ReproOutcome::Pass);

        let fail =
            ShellReproRunner::new("echo boom; exit 1", Duration::from_secs(5)).run(dir.path())?;
        assert_eq!(fail.outcome, ReproOutcome::Fail { exit_code: Some(1) });
        assert!(fail.output_tail.contains("boom"));

        let skip = ShellReproRunner::new("exit 125", Duration::from_secs(5)).run(dir.path())?;
        assert_eq!(skip.outcome, ReproOutcome::Skip);

        let start = Instant::now();
        let timed_out =
            ShellReproRunner::new("sleep 5", Duration::from_millis(150)).run(dir.path())?;
        assert_eq!(timed_out.outcome, ReproOutcome::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2));

        // Emit >128 KiB to confirm temp-file redirection never deadlocks on OS pipe buffers.
        let large = ShellReproRunner::new(
            "i=0; while [ $i -lt 4000 ]; do echo '0123456789012345678901234567890123456789'; i=$((i+1)); done",
            Duration::from_secs(5),
        )
        .run(dir.path())?;
        assert_eq!(large.outcome, ReproOutcome::Pass);
        assert!(large.output_tail.len() <= 2048);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_grandchild_processes() -> Result<()> {
        let dir = TempDir::new()?;
        let pid_file = dir.path().join("child.pid");
        // The shell records its background child's pid and then waits on it.
        let command = format!(
            "sh -c 'sleep 30 & echo $! > \"{}\"; wait'",
            pid_file.display()
        );
        let runner = ShellReproRunner::new(command, Duration::from_millis(300));
        let exec = runner.run(dir.path())?;
        assert_eq!(exec.outcome, ReproOutcome::TimedOut);

        let pid = std::fs::read_to_string(&pid_file)?.trim().to_owned();
        assert!(!pid.is_empty(), "pid file should have been written");
        // Give the kernel a moment to reap the killed grandchild.
        let mut alive = true;
        for _ in 0..50 {
            let status = Command::new("kill")
                .args(["-0", &pid])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            if !status.success() {
                alive = false;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive, "grandchild process {pid} survived the timeout");
        Ok(())
    }
}
