//! BYO-key LLM adjudicator with secret-safe curl transport and citation guardrails.
//!
//! Strictly obeys the zero-leakage invariant: `build_adjudication_packet` never reads
//! or transmits the target fix commit's message or trailers.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::error::{CauseError, Result};
use crate::git::GitRepo;
use crate::ranking::CauseReport;
use crate::types::CommitId;

const MAX_FIX_DIFF_BYTES: usize = 12 * 1024;
const MAX_CANDIDATE_DIFF_BYTES: usize = 8 * 1024;

/// User-selectable LLM provider backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProvider {
    /// Automatically detect from environment variables (or local OpenAI-compatible `--api-base`).
    #[default]
    Auto,
    /// Anthropic Messages API (`ANTHROPIC_API_KEY`).
    Anthropic,
    /// `OpenAI` Chat Completions or compatible local endpoint (`OPENAI_API_KEY`).
    OpenAi,
    /// Google Gemini `generateContent` API (`GEMINI_API_KEY`).
    Gemini,
}

/// Concrete provider resolved for a single adjudication call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedProvider {
    /// Anthropic Messages API.
    Anthropic,
    /// `OpenAI` / compatible Chat Completions API.
    OpenAi,
    /// Google Gemini API.
    Gemini,
}

impl ResolvedProvider {
    /// Default model identifier for this provider when `--model` is omitted.
    #[must_use]
    pub const fn default_model(self) -> &'static str {
        match self {
            Self::Anthropic => "claude-sonnet-4-6",
            Self::OpenAi => "gpt-4o-mini",
            Self::Gemini => "gemini-2.5-flash",
        }
    }

    /// Environment variable holding this provider's API key.
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::OpenAi => "OPENAI_API_KEY",
            Self::Gemini => "GEMINI_API_KEY",
        }
    }
}

/// Configuration for Stage 3 LLM adjudication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdjudicateConfig {
    /// Provider selection (`Auto` inspects env vars or `--api-base`).
    pub provider: LlmProvider,
    /// Optional explicit model name.
    pub model: Option<String>,
    /// Optional custom endpoint base URL (e.g. `http://127.0.0.1:11434` for Ollama).
    pub api_base: Option<String>,
    /// Number of top non-cosmetic candidates passed to the model (clamped to `1..=5`).
    pub max_candidates: usize,
    /// HTTP request timeout.
    pub timeout: Duration,
    /// Whether to attempt optional `gh pr view` enrichment on candidate PR numbers.
    pub fetch_pr: bool,
    /// Optional failure symptom or test output supplied via `--failure`.
    pub failure_context: Option<String>,
}

impl Default for AdjudicateConfig {
    fn default() -> Self {
        Self {
            provider: LlmProvider::Auto,
            model: None,
            api_base: None,
            max_candidates: 3,
            timeout: Duration::from_secs(60),
            fetch_pr: false,
            failure_context: None,
        }
    }
}

/// Minimal HTTP POST JSON request passed to [`HttpTransport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    /// Target endpoint URL.
    pub url: String,
    /// Request headers `(name, value)`.
    pub headers: Vec<(String, String)>,
    /// UTF-8 JSON body.
    pub body: String,
    /// Maximum wall-clock timeout.
    pub timeout: Duration,
}

/// HTTP response returned by [`HttpTransport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// Numeric HTTP status code.
    pub status: u16,
    /// Raw UTF-8 response body.
    pub body: String,
}

/// Pluggable HTTP transport for testability and offline unit testing.
pub trait HttpTransport {
    /// Sends a JSON HTTP POST request.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::LlmTransportError`] or [`CauseError::Io`] on transport failure.
    fn post_json(&self, req: &HttpRequest) -> Result<HttpResponse>;
}

/// Secret-safe `curl` transport passing headers via a `0o600` temp file so API keys
/// never appear in process arguments (`ps`).
#[derive(Clone, Copy, Debug, Default)]
pub struct CurlHttpTransport;

impl HttpTransport for CurlHttpTransport {
    fn post_json(&self, req: &HttpRequest) -> Result<HttpResponse> {
        let mut header_file = NamedTempFile::new()?;
        set_private_permissions(header_file.path())?;
        for (name, value) in &req.headers {
            writeln!(header_file, "{name}: {value}")?;
        }
        header_file.flush()?;

        let mut body_file = NamedTempFile::new()?;
        body_file.write_all(req.body.as_bytes())?;
        body_file.flush()?;

        let max_time = req.timeout.as_secs().max(1).to_string();
        let output = Command::new("curl")
            .args([
                "--silent",
                "--show-error",
                "--connect-timeout",
                "15",
                "--max-time",
                &max_time,
                "--request",
                "POST",
                "--write-out",
                "\n%{http_code}",
                "-H",
            ])
            .arg(format!("@{}", header_file.path().display()))
            .arg("--data-binary")
            .arg(format!("@{}", body_file.path().display()))
            .arg(&req.url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|err| CauseError::LlmTransportError {
                status: None,
                detail: format!("failed to spawn curl: {err}"),
            })?;
        if !output.status.success() {
            return Err(CauseError::LlmTransportError {
                status: None,
                detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        parse_curl_response(&output.stdout)
    }
}

#[cfg(unix)]
fn set_private_permissions(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn set_private_permissions(_path: &std::path::Path) -> Result<()> {
    Ok(())
}

/// Splits `curl --write-out "\n%{http_code}"` stdout into body and numeric HTTP status.
///
/// # Errors
///
/// Returns [`CauseError::LlmTransportError`] if the trailing status line is absent or invalid.
pub fn parse_curl_response(stdout: &[u8]) -> Result<HttpResponse> {
    let text = String::from_utf8_lossy(stdout);
    let (body, code_raw) = text
        .rsplit_once('\n')
        .ok_or_else(|| CauseError::LlmTransportError {
            status: None,
            detail: "missing HTTP status trailer from curl output".to_owned(),
        })?;
    let status = code_raw
        .trim()
        .parse::<u16>()
        .map_err(|err| CauseError::LlmTransportError {
            status: None,
            detail: format!("invalid HTTP status '{code_raw}': {err}"),
        })?;
    Ok(HttpResponse {
        status,
        body: body.to_owned(),
    })
}

/// Optional pull-request discussion fetcher (e.g. via `gh`).
pub trait PrContextProvider {
    /// Fetches a short summary for PR `pr_number`, returning `Ok(None)` if unavailable.
    ///
    /// # Errors
    ///
    /// Only returns errors on unexpected fatal failures; missing CLI/auth should return `Ok(None)`.
    fn fetch_pr(&self, pr_number: u32) -> Result<Option<String>>;
}

/// Default `gh pr view` context provider degrading gracefully if `gh` is missing or unauthenticated.
#[derive(Clone, Debug)]
pub struct GhPrContext {
    repo_root: std::path::PathBuf,
}

impl GhPrContext {
    /// Creates a `gh` PR fetcher anchored at `repo_root`.
    #[must_use]
    pub fn new(repo_root: impl Into<std::path::PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
        }
    }
}

impl PrContextProvider for GhPrContext {
    fn fetch_pr(&self, pr_number: u32) -> Result<Option<String>> {
        let Ok(output) = Command::new("gh")
            .current_dir(&self.repo_root)
            .args([
                "pr",
                "view",
                &pr_number.to_string(),
                "--json",
                "title,body,url",
            ])
            .output()
        else {
            return Ok(None);
        };
        if !output.status.success() {
            return Ok(None);
        }
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
            return Ok(None);
        };
        let title = val
            .get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let body = val
            .get("body")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let url = val
            .get("url")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let combined = format!(
            "PR #{pr_number}: {title}\nURL: {url}\n{}",
            truncate_utf8(body, 1500)
        );
        Ok(Some(combined))
    }
}

/// Evidence packet sent for one surviving candidate commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidatePacket {
    /// Full candidate commit SHA.
    pub commit: CommitId,
    /// Candidate commit subject.
    pub subject: String,
    /// Candidate commit body (truncated safely).
    pub body: String,
    /// Candidate unified-zero diff (truncated safely).
    pub diff: String,
    /// Deterministic evidence summaries produced by Stages 1 & 2.
    pub deterministic_evidence: Vec<String>,
    /// Optional PR text from `gh`.
    pub pr_context: Option<String>,
}

/// Minimal zero-leakage adjudication packet passed to the LLM.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdjudicationPacket {
    /// Fix commit SHA (commit message and trailers intentionally excluded).
    pub fix_commit: CommitId,
    /// Fix diff (`parent..fix`, truncated safely).
    pub fix_diff: String,
    /// Optional failure symptom / stack trace.
    pub failure_summary: Option<String>,
    /// Surviving non-cosmetic candidates (1..=5).
    pub candidates: Vec<CandidatePacket>,
}

/// Discrete adjudication verdict returned by the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmVerdict {
    /// The commit introduced the defect behavior.
    Introduced,
    /// The commit did not introduce the defect behavior.
    DidNotIntroduce,
    /// Insufficient evidence to decide confidently.
    CannotTell,
}

/// Per-candidate verdict with mandatory cited evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateAdjudication {
    /// Candidate commit SHA.
    pub commit: CommitId,
    /// Verdict assigned to this candidate.
    pub verdict: LlmVerdict,
    /// Concrete cited diff lines, symbols, or commit facts supporting `verdict`.
    pub cited_evidence: Vec<String>,
    /// Short explanation of why the commit was written this way.
    pub why_written: String,
}

/// Validated LLM adjudication report fused into [`CauseReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdjudicationReport {
    /// Provider used.
    pub provider: ResolvedProvider,
    /// Model used.
    pub model: String,
    /// Overall verdict.
    pub verdict: LlmVerdict,
    /// Selected cause commit when `verdict == LlmVerdict::Introduced`.
    pub cause_commit: Option<CommitId>,
    /// Concise `"why it was written this way"` summary.
    pub rationale: Option<String>,
    /// Per-candidate verdicts.
    pub candidates: Vec<CandidateAdjudication>,
    /// Guardrail or disagreement warnings.
    pub warnings: Vec<String>,
}

/// Builds a minimal diff-only adjudication packet.
///
/// Strictly never reads `fix_commit`'s commit message or trailers.
///
/// # Errors
///
/// Propagates git diff and metadata errors.
pub fn build_adjudication_packet(
    repo: &impl GitRepo,
    report: &CauseReport,
    config: &AdjudicateConfig,
    pr_provider: Option<&impl PrContextProvider>,
) -> Result<AdjudicationPacket> {
    let fix_diff = if let Some(ref parent) = report.parent_commit {
        let raw = repo.diff_unified_zero(parent, &report.fix_commit)?;
        truncate_utf8(&raw, MAX_FIX_DIFF_BYTES).to_owned()
    } else {
        String::new()
    };

    let limit = config.max_candidates.clamp(1, 5);
    let mut candidates = Vec::new();
    for cand in report
        .candidates
        .iter()
        .filter(|c| !c.cosmetic_only)
        .take(limit)
    {
        let meta = repo.commit_meta(&cand.commit)?;
        let diff = if let Some(first_parent) = meta.parents.first() {
            let raw = repo.diff_unified_zero(first_parent, &cand.commit)?;
            truncate_utf8(&raw, MAX_CANDIDATE_DIFF_BYTES).to_owned()
        } else {
            "(root commit — no parent diff)".to_owned()
        };
        let pr_context = if config.fetch_pr
            && let Some(provider) = pr_provider
            && let Some(&pr_num) = cand.pr_numbers.first()
        {
            provider.fetch_pr(pr_num)?
        } else {
            None
        };
        let deterministic_evidence = cand
            .breakdown
            .iter()
            .map(|b| format!("{} ({:+.3}): {}", b.name, b.delta, b.detail))
            .collect();
        candidates.push(CandidatePacket {
            commit: cand.commit.clone(),
            subject: meta.subject,
            body: truncate_utf8(&meta.body, 2000).to_owned(),
            diff,
            deterministic_evidence,
            pr_context,
        });
    }

    Ok(AdjudicationPacket {
        fix_commit: report.fix_commit.clone(),
        fix_diff,
        failure_summary: config.failure_context.clone(),
        candidates,
    })
}

/// Resolves the LLM provider and optional API key from config and environment variables.
///
/// # Errors
///
/// Returns [`CauseError::LlmConfigError`] when no provider credentials are available
/// (unless `api_base` is supplied for a local OpenAI-compatible server).
pub fn resolve_provider_and_key(
    config: &AdjudicateConfig,
) -> Result<(ResolvedProvider, Option<String>)> {
    let get_key = |provider: ResolvedProvider| -> Option<String> {
        std::env::var(provider.env_var())
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    resolve_provider_with_lookup(config, get_key)
}

fn resolve_provider_with_lookup<F>(
    config: &AdjudicateConfig,
    lookup: F,
) -> Result<(ResolvedProvider, Option<String>)>
where
    F: Fn(ResolvedProvider) -> Option<String>,
{
    match config.provider {
        LlmProvider::Auto => {
            for candidate in [
                ResolvedProvider::Anthropic,
                ResolvedProvider::OpenAi,
                ResolvedProvider::Gemini,
            ] {
                if let Some(key) = lookup(candidate) {
                    return Ok((candidate, Some(key)));
                }
            }
            if config.api_base.is_some() {
                return Ok((ResolvedProvider::OpenAi, None));
            }
            Err(CauseError::LlmConfigError {
                detail: "no API key found; set ANTHROPIC_API_KEY, OPENAI_API_KEY, GEMINI_API_KEY, or pass --api-base for a local server".to_owned(),
            })
        }
        LlmProvider::Anthropic => {
            let key =
                lookup(ResolvedProvider::Anthropic).ok_or_else(|| CauseError::LlmConfigError {
                    detail: "missing ANTHROPIC_API_KEY".to_owned(),
                })?;
            Ok((ResolvedProvider::Anthropic, Some(key)))
        }
        LlmProvider::OpenAi => {
            let key = lookup(ResolvedProvider::OpenAi);
            if key.is_none() && config.api_base.is_none() {
                return Err(CauseError::LlmConfigError {
                    detail: "missing OPENAI_API_KEY (or pass --api-base for a local OpenAI-compatible server)".to_owned(),
                });
            }
            Ok((ResolvedProvider::OpenAi, key))
        }
        LlmProvider::Gemini => {
            let key =
                lookup(ResolvedProvider::Gemini).ok_or_else(|| CauseError::LlmConfigError {
                    detail: "missing GEMINI_API_KEY".to_owned(),
                })?;
            Ok((ResolvedProvider::Gemini, Some(key)))
        }
    }
}

/// Builds a provider-specific JSON HTTP request.
///
/// # Errors
///
/// Returns [`CauseError::LlmConfigError`] if a required API key is missing, or
/// [`CauseError::Json`] if body serialization fails.
pub fn build_provider_request(
    provider: ResolvedProvider,
    model: &str,
    api_base: Option<&str>,
    api_key: Option<&str>,
    system_prompt: &str,
    user_prompt: &str,
    timeout: Duration,
) -> Result<HttpRequest> {
    match provider {
        ResolvedProvider::Anthropic => {
            let key = api_key.ok_or_else(|| CauseError::LlmConfigError {
                detail: "Anthropic requests require ANTHROPIC_API_KEY".to_owned(),
            })?;
            let base = api_base
                .unwrap_or("https://api.anthropic.com")
                .trim_end_matches('/');
            let url = format!("{base}/v1/messages");
            let payload = serde_json::json!({
                "model": model,
                "max_tokens": 1024,
                "temperature": 0,
                "system": system_prompt,
                "messages": [{ "role": "user", "content": user_prompt }],
            });
            Ok(HttpRequest {
                url,
                headers: vec![
                    ("x-api-key".to_owned(), key.to_owned()),
                    ("anthropic-version".to_owned(), "2023-06-01".to_owned()),
                    ("content-type".to_owned(), "application/json".to_owned()),
                ],
                body: serde_json::to_string(&payload)?,
                timeout,
            })
        }
        ResolvedProvider::OpenAi => {
            let url = match api_base.map(|b| b.trim_end_matches('/')) {
                None => "https://api.openai.com/v1/chat/completions".to_owned(),
                Some(b) if b.ends_with("/chat/completions") => b.to_owned(),
                Some(b) if b.ends_with("/v1") => format!("{b}/chat/completions"),
                Some(b) => format!("{b}/v1/chat/completions"),
            };
            let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
            if let Some(key) = api_key {
                headers.push(("authorization".to_owned(), format!("Bearer {key}")));
            }
            let payload = serde_json::json!({
                "model": model,
                "temperature": 0,
                "response_format": { "type": "json_object" },
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt },
                ],
            });
            Ok(HttpRequest {
                url,
                headers,
                body: serde_json::to_string(&payload)?,
                timeout,
            })
        }
        ResolvedProvider::Gemini => {
            let key = api_key.ok_or_else(|| CauseError::LlmConfigError {
                detail: "Gemini requests require GEMINI_API_KEY".to_owned(),
            })?;
            let base = api_base
                .unwrap_or("https://generativelanguage.googleapis.com")
                .trim_end_matches('/');
            let url = format!("{base}/v1beta/models/{model}:generateContent");
            let payload = serde_json::json!({
                "systemInstruction": { "parts": [{ "text": system_prompt }] },
                "contents": [{ "role": "user", "parts": [{ "text": user_prompt }] }],
                "generationConfig": {
                    "temperature": 0,
                    "responseMimeType": "application/json",
                },
            });
            Ok(HttpRequest {
                url,
                headers: vec![
                    ("x-goog-api-key".to_owned(), key.to_owned()),
                    ("content-type".to_owned(), "application/json".to_owned()),
                ],
                body: serde_json::to_string(&payload)?,
                timeout,
            })
        }
    }
}

/// Extracts the assistant text string from a provider JSON response envelope.
///
/// # Errors
///
/// Returns [`CauseError::LlmResponseError`] if the envelope lacks text content.
pub fn extract_provider_text(provider: ResolvedProvider, response_body: &str) -> Result<String> {
    let val: serde_json::Value = serde_json::from_str(response_body)?;
    let extracted = match provider {
        ResolvedProvider::Anthropic => val
            .get("content")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.iter().find_map(|item| item.get("text")))
            .and_then(serde_json::Value::as_str),
        ResolvedProvider::OpenAi => val
            .get("choices")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(serde_json::Value::as_str),
        ResolvedProvider::Gemini => val
            .get("candidates")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|p| p.get("text"))
            .and_then(serde_json::Value::as_str),
    };
    extracted
        .map(str::to_owned)
        .ok_or_else(|| CauseError::LlmResponseError {
            detail: "provider response did not contain assistant text content".to_owned(),
        })
}

#[derive(Deserialize)]
struct RawAdjudication {
    verdict: LlmVerdict,
    #[serde(default)]
    cause_commit: Option<String>,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    cited_evidence: Vec<String>,
    #[serde(default)]
    candidates: Vec<RawCandidateVerdict>,
}

#[derive(Deserialize)]
struct RawCandidateVerdict {
    commit: String,
    verdict: LlmVerdict,
    #[serde(default)]
    cited_evidence: Vec<String>,
    #[serde(default)]
    why_written: String,
}

/// Parses and validates raw assistant JSON against `allowed_candidates` and citation rules.
///
/// Enforces two hard anti-hallucination guardrails:
/// 1. Any returned commit SHA not present in `allowed_candidates` is rejected (`CannotTell`).
/// 2. Any `Introduced` verdict with zero non-empty citations is downgraded to `CannotTell`.
///
/// # Errors
///
/// Returns [`CauseError::LlmResponseError`] or [`CauseError::Json`] if JSON is malformed.
pub fn parse_and_validate_adjudication(
    raw_text: &str,
    allowed_candidates: &[CommitId],
    provider: ResolvedProvider,
    model: &str,
) -> Result<AdjudicationReport> {
    let cleaned = strip_json_fence(raw_text);
    let parsed: RawAdjudication = serde_json::from_str(cleaned)?;
    let mut warnings = Vec::new();
    let mut candidates = Vec::new();

    for raw_cand in parsed.candidates {
        let Some(commit) = match_allowed_commit(&raw_cand.commit, allowed_candidates) else {
            warnings.push(format!(
                "LLM returned unrecognized candidate commit '{}'; ignored",
                raw_cand.commit
            ));
            continue;
        };
        let citations: Vec<String> = raw_cand
            .cited_evidence
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let verdict = if raw_cand.verdict == LlmVerdict::Introduced && citations.is_empty() {
            warnings.push(format!(
                "LLM marked {} as 'introduced' without cited evidence; downgraded to cannot_tell",
                commit.short()
            ));
            LlmVerdict::CannotTell
        } else {
            raw_cand.verdict
        };
        candidates.push(CandidateAdjudication {
            commit,
            verdict,
            cited_evidence: citations,
            why_written: raw_cand.why_written.trim().to_owned(),
        });
    }

    let top_citations: Vec<String> = parsed
        .cited_evidence
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();

    let (mut verdict, mut cause_commit) = match parsed.verdict {
        LlmVerdict::Introduced => {
            if let Some(ref raw_id) = parsed.cause_commit {
                match_allowed_commit(raw_id, allowed_candidates).map_or_else(
                    || {
                        warnings.push(format!(
                            "LLM returned hallucinated cause commit '{raw_id}'; abstained"
                        ));
                        (LlmVerdict::CannotTell, None)
                    },
                    |matched| (LlmVerdict::Introduced, Some(matched)),
                )
            } else {
                warnings.push(
                    "LLM returned 'introduced' without a cause_commit SHA; abstained".to_owned(),
                );
                (LlmVerdict::CannotTell, None)
            }
        }
        other => (other, None),
    };

    if verdict == LlmVerdict::Introduced
        && let Some(ref cid) = cause_commit
    {
        let cand_has_citations = candidates
            .iter()
            .find(|c| &c.commit == cid)
            .is_some_and(|c| !c.cited_evidence.is_empty());
        if !cand_has_citations && top_citations.is_empty() {
            warnings.push("LLM returned 'introduced' without cited evidence; abstained".to_owned());
            verdict = LlmVerdict::CannotTell;
            cause_commit = None;
        } else if !candidates.iter().any(|c| &c.commit == cid) {
            candidates.push(CandidateAdjudication {
                commit: cid.clone(),
                verdict: LlmVerdict::Introduced,
                cited_evidence: top_citations,
                why_written: parsed.rationale.clone().unwrap_or_default(),
            });
        }
    }

    Ok(AdjudicationReport {
        provider,
        model: model.to_owned(),
        verdict,
        cause_commit,
        rationale: parsed
            .rationale
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty()),
        candidates,
        warnings,
    })
}

/// Runs end-to-end Stage 3 LLM adjudication using caller-supplied transport and PR fetcher.
///
/// # Errors
///
/// Propagates git, config, transport, and response validation errors.
pub fn adjudicate_with_transport(
    repo: &impl GitRepo,
    report: &CauseReport,
    config: &AdjudicateConfig,
    provider: ResolvedProvider,
    api_key: Option<&str>,
    transport: &impl HttpTransport,
    pr_provider: Option<&impl PrContextProvider>,
) -> Result<AdjudicationReport> {
    let packet = build_adjudication_packet(repo, report, config, pr_provider)?;
    if packet.candidates.is_empty() {
        return Ok(AdjudicationReport {
            provider,
            model: config
                .model
                .clone()
                .unwrap_or_else(|| provider.default_model().to_owned()),
            verdict: LlmVerdict::CannotTell,
            cause_commit: None,
            rationale: None,
            candidates: Vec::new(),
            warnings: vec!["no non-cosmetic candidates available for LLM adjudication".to_owned()],
        });
    }

    let allowed: Vec<CommitId> = packet.candidates.iter().map(|c| c.commit.clone()).collect();
    let model = config
        .model
        .as_deref()
        .unwrap_or_else(|| provider.default_model());
    let system_prompt = system_prompt_text();
    let user_prompt = serde_json::to_string_pretty(&packet)?;

    let request = build_provider_request(
        provider,
        model,
        config.api_base.as_deref(),
        api_key,
        system_prompt,
        &user_prompt,
        config.timeout,
    )?;
    let response = transport.post_json(&request)?;
    if !(200..300).contains(&response.status) {
        return Err(CauseError::LlmTransportError {
            status: Some(response.status),
            detail: truncate_utf8(&response.body, 512).to_owned(),
        });
    }
    let assistant_text = extract_provider_text(provider, &response.body)?;
    parse_and_validate_adjudication(&assistant_text, &allowed, provider, model)
}

const fn system_prompt_text() -> &'static str {
    "You are a forensic software engineer identifying which candidate commit truly introduced a defect fixed by `fix_diff`.\n\
Respond ONLY with strict JSON matching this schema:\n\
{\n  \"verdict\": \"introduced\" | \"did_not_introduce\" | \"cannot_tell\",\n  \"cause_commit\": \"<full SHA from candidates or null>\",\n  \"rationale\": \"<short explanation of why the commit was written this way>\",\n  \"cited_evidence\": [\"<exact line/symbol/diff evidence>\"],\n  \"candidates\": [\n    {\n      \"commit\": \"<full SHA from candidates>\",\n      \"verdict\": \"introduced\" | \"did_not_introduce\" | \"cannot_tell\",\n      \"cited_evidence\": [\"<exact line/symbol/diff evidence>\"],\n      \"why_written\": \"<short rationale>\"\n    }\n  ]\n}\n\
Rules:\n\
1. Only cite commits from `candidates`.\n\
2. Never return \"introduced\" without concrete non-empty `cited_evidence` referencing diff hunks or symbols.\n\
3. If evidence is ambiguous or insufficient, return \"cannot_tell\"."
}

fn match_allowed_commit(raw: &str, allowed: &[CommitId]) -> Option<CommitId> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.len() < 7 || !lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if let Some(exact) = allowed.iter().find(|c| c.as_str() == lower) {
        return Some(exact.clone());
    }
    let mut matches = allowed.iter().filter(|c| c.as_str().starts_with(&lower));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first.clone())
}

fn strip_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```JSON"))
        .or_else(|| trimmed.strip_prefix("```"))
        && let Some(end) = rest.rfind("```")
        && let Some(inner) = rest.get(..end)
    {
        return inner.trim();
    }
    trimmed
}

/// Truncates `text` to at most `max_bytes` without splitting a UTF-8 codepoint.
#[must_use]
pub fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> Result<CommitId> {
        CommitId::parse(&format!("{n:040x}"))
    }

    #[test]
    fn provider_request_and_response_round_trip() -> Result<()> {
        let req_a = build_provider_request(
            ResolvedProvider::Anthropic,
            "claude-sonnet-4-6",
            None,
            Some("sk-ant"),
            "sys",
            "usr",
            Duration::from_secs(10),
        )?;
        assert!(req_a.url.ends_with("/v1/messages"));
        assert!(
            req_a
                .headers
                .iter()
                .any(|(k, v)| k == "x-api-key" && v == "sk-ant")
        );
        let env_a = r#"{"content":[{"type":"text","text":"{\"verdict\":\"cannot_tell\"}"}]}"#;
        assert_eq!(
            extract_provider_text(ResolvedProvider::Anthropic, env_a)?,
            r#"{"verdict":"cannot_tell"}"#
        );

        let req_o = build_provider_request(
            ResolvedProvider::OpenAi,
            "llama3",
            Some("http://127.0.0.1:11434"),
            None,
            "sys",
            "usr",
            Duration::from_secs(10),
        )?;
        assert_eq!(req_o.url, "http://127.0.0.1:11434/v1/chat/completions");
        assert!(!req_o.headers.iter().any(|(k, _)| k == "authorization"));
        let env_o = r#"{"choices":[{"message":{"content":"{\"verdict\":\"cannot_tell\"}"}}]}"#;
        assert_eq!(
            extract_provider_text(ResolvedProvider::OpenAi, env_o)?,
            r#"{"verdict":"cannot_tell"}"#
        );

        let req_g = build_provider_request(
            ResolvedProvider::Gemini,
            "gemini-2.5-flash",
            None,
            Some("gem-key"),
            "sys",
            "usr",
            Duration::from_secs(10),
        )?;
        assert!(
            req_g
                .url
                .contains("/v1beta/models/gemini-2.5-flash:generateContent")
        );
        let env_g =
            r#"{"candidates":[{"content":{"parts":[{"text":"{\"verdict\":\"cannot_tell\"}"}]}}]}"#;
        assert_eq!(
            extract_provider_text(ResolvedProvider::Gemini, env_g)?,
            r#"{"verdict":"cannot_tell"}"#
        );
        Ok(())
    }

    #[test]
    fn validates_citations_hallucinations_and_json_fences() -> Result<()> {
        let c1 = id(1)?;
        let c2 = id(2)?;
        let allowed = vec![c1.clone(), c2];

        // Valid fenced JSON passes.
        let good = format!(
            "```json\n{{\"verdict\":\"introduced\",\"cause_commit\":\"{}\",\"rationale\":\"dropped check\",\"cited_evidence\":[\"removed if x == 0\"],\"candidates\":[{{\"commit\":\"{}\",\"verdict\":\"introduced\",\"cited_evidence\":[\"removed if x == 0\"],\"why_written\":\"simplify\"}}]}}\n```",
            c1.as_str(),
            c1.as_str()
        );
        let parsed =
            parse_and_validate_adjudication(&good, &allowed, ResolvedProvider::Anthropic, "m")?;
        assert_eq!(parsed.verdict, LlmVerdict::Introduced);
        assert_eq!(parsed.cause_commit, Some(c1.clone()));
        assert_eq!(parsed.warnings, Vec::<String>::new());

        // Hallucinated SHA downgraded to CannotTell.
        let hall = format!(
            "{{\"verdict\":\"introduced\",\"cause_commit\":\"{}\",\"cited_evidence\":[\"line 1\"]}}",
            id(99)?.as_str()
        );
        let parsed_hall =
            parse_and_validate_adjudication(&hall, &allowed, ResolvedProvider::OpenAi, "m")?;
        assert_eq!(parsed_hall.verdict, LlmVerdict::CannotTell);
        assert_eq!(parsed_hall.cause_commit, None);
        assert_ne!(parsed_hall.warnings, Vec::<String>::new());

        // Missing citations downgraded to CannotTell.
        let no_cite = format!(
            "{{\"verdict\":\"introduced\",\"cause_commit\":\"{}\",\"cited_evidence\":[],\"candidates\":[{{\"commit\":\"{}\",\"verdict\":\"introduced\",\"cited_evidence\":[\"   \"]}}]}}",
            c1.as_str(),
            c1.as_str()
        );
        let parsed_nc =
            parse_and_validate_adjudication(&no_cite, &allowed, ResolvedProvider::Gemini, "m")?;
        assert_eq!(parsed_nc.verdict, LlmVerdict::CannotTell);
        assert_eq!(parsed_nc.cause_commit, None);
        assert_ne!(parsed_nc.warnings, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn parse_curl_response_and_truncate_utf8() -> Result<()> {
        let ok = parse_curl_response(b"{\"hello\":\"world\"}\n200")?;
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, "{\"hello\":\"world\"}");
        assert!(parse_curl_response(b"no-newline").is_err());

        let emoji = "a\u{1F600}b"; // 1 + 4 + 1 bytes
        assert_eq!(truncate_utf8(emoji, 3), "a");
        assert_eq!(truncate_utf8(emoji, 5), "a\u{1F600}");
        Ok(())
    }

    #[test]
    fn resolve_provider_supports_local_api_base_without_key() -> Result<()> {
        let cfg = AdjudicateConfig {
            provider: LlmProvider::Auto,
            api_base: Some("http://localhost:11434".to_owned()),
            ..AdjudicateConfig::default()
        };
        let (provider, key) = resolve_provider_with_lookup(&cfg, |_| None)?;
        assert_eq!(provider, ResolvedProvider::OpenAi);
        assert_eq!(key, None);
        Ok(())
    }
}
