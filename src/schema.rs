//! Machine-readable CLI contract documents (`git-cause schema` / `capabilities`).

use std::process::Command;

use serde_json::{Value, json};

use crate::types::{Language, REPORT_SCHEMA_VERSION, report_schema_version};

const LANGUAGES: [Language; 10] = [
    Language::Rust,
    Language::Python,
    Language::TypeScript,
    Language::Tsx,
    Language::JavaScript,
    Language::Go,
    Language::C,
    Language::Cpp,
    Language::Java,
    Language::CSharp,
];

/// Returns the static JSON/schema contract document describing every subcommand,
/// report envelope, exit code, and error shape.
#[must_use]
pub fn schema_document() -> Value {
    json!({
        "schema_version": REPORT_SCHEMA_VERSION,
        "cli_version": env!("CARGO_PKG_VERSION"),
        "exit_codes": {
            "0": "ok",
            "1": "runtime_error",
            "2": "usage_error",
            "3": "abstain_or_no_result",
            "4": "risk_threshold_exceeded"
        },
        "error_envelope": {
            "stream": "stderr",
            "shape": {"error": {"code": "stable_snake_case", "message": "human readable", "hint": "string or null"}}
        },
        "output_modes": {
            "default": "human-readable text (unchanged for TTY and piped output)",
            "json": "pass --json on a subcommand for compact single-line JSON",
            "opt_in_auto": "--agent emits compact JSON for every subcommand; GIT_CAUSE_FORMAT=auto emits compact JSON only when stdout is not a TTY",
            "overrides": ["--json", "--agent", "--text"]
        },
        "notes": {
            "ref": "refs/notes/cause",
            "note_schema_version": 1,
            "evidence_tiers": [
                "abstain",
                "heuristic_low",
                "heuristic_medium",
                "llm_adjudicated",
                "deterministic_high",
                "verified_revert",
                "verified_bisect",
                "verified_bisect_revert"
            ]
        },
        "commands": commands_schema(),
    })
}

fn commands_schema() -> Value {
    json!({
            "analyze": {
                "json_report": "CauseReport",
                "exit_codes": [0, 1, 3],
                "no_result_when": "confidence == 'abstain'",
                "save_note_gates": ["--min-confidence", "--min-tier", "--require-verified"],
                "key_fields": ["schema_version", "fix_commit", "confidence", "abstain_reason", "candidates", "verification", "adjudication", "warnings"]
            },
            "verify": {
                "json_report": "VerificationReport",
                "exit_codes": [0, 1],
                "key_fields": ["schema_version", "bad_commit", "good_commit", "status", "bisect", "reverts", "probes"]
            },
            "blame": {
                "aliases": ["why"],
                "json_report": "BlameCauseReport",
                "exit_codes": [0, 1, 3],
                "no_result_when": "defect_commit == null",
                "key_fields": ["schema_version", "path", "line", "line_commit", "substantive_commit", "defect_commit", "causal_chain", "source", "warnings"]
            },
            "check": {
                "aliases": ["risk"],
                "json_report": "CheckReport",
                "exit_codes": [0, 1, 4],
                "key_fields": ["schema_version", "base_commit", "head_commit", "overall_risk", "risk_score", "files_checked", "hunks_checked", "findings", "warnings"]
            },
            "history": {
                "json_report": "FileHistoryReport",
                "exit_codes": [0, 1, 3],
                "no_result_when": "entries is empty",
                "key_fields": ["schema_version", "path", "entries", "hotspots", "reconciled_count", "stale_count"]
            },
            "notes list": {
                "json_report": "NotesListReport",
                "exit_codes": [0, 1, 3],
                "no_result_when": "notes is empty",
                "key_fields": ["schema_version", "notes"]
            },
            "notes show": {
                "json_report": "CausalNote or null",
                "exit_codes": [0, 1, 3],
                "no_result_when": "null"
            },
            "bench": {
                "json_report": "EvalReport",
                "exit_codes": [0, 1],
                "key_fields": ["schema_version", "git_cause", "plain_blame", "cause_wins", "blame_wins", "ties_hit", "ties_miss", "abstain_reasons", "slices", "total_elapsed_ms", "cases"]
            },
            "symbols": {
                "json_report": "SymbolInfo[]",
                "exit_codes": [0, 1]
            },
            "mcp": {
                "subcommands": ["serve", "install", "uninstall", "status"],
                "serve_flags": ["--repo", "--allow-exec"],
                "tools": [
                    "git_cause_analyze",
                    "git_cause_blame",
                    "git_cause_check",
                    "git_cause_history",
                    "git_cause_notes",
                    "git_cause_capabilities",
                    "git_cause_verify"
                ],
                "exec_gated_tools": ["git_cause_verify"],
                "exit_codes": [0, 1, 2]
            },
            "schema": {"json_report": "SchemaDocument", "exit_codes": [0]},
            "capabilities": {"json_report": "CapabilitiesDocument", "exit_codes": [0]}
    })
}

/// Detects available runtime capabilities. Credential environment variables are reported
/// only as booleans; their values are never read into the output.
#[must_use]
pub fn capabilities_document() -> Value {
    let key_set = |name: &str| std::env::var(name).is_ok_and(|value| !value.trim().is_empty());
    json!({
        "schema_version": report_schema_version(),
        "version": env!("CARGO_PKG_VERSION"),
        "git_version": tool_version("git"),
        "curl_available": tool_available("curl"),
        "gh_available": tool_available("gh"),
        "claude_cli_available": crate::adjudicate::claude_cli_available(),
        "claude_cli_logged_in": crate::adjudicate::claude_cli_logged_in(),
        "llm_keys_set": {
            "ANTHROPIC_API_KEY": key_set("ANTHROPIC_API_KEY"),
            "OPENAI_API_KEY": key_set("OPENAI_API_KEY"),
            "GEMINI_API_KEY": key_set("GEMINI_API_KEY")
        },
        "adjudication_providers": ["anthropic", "openai", "gemini", "claude_cli"],
        "repro_verification": true,
        "mcp_stdio": true,
        "notes_ref": "refs/notes/cause",
        "languages": LANGUAGES.iter().map(|l| l.as_str()).collect::<Vec<_>>()
    })
}

fn tool_version(tool: &str) -> Option<String> {
    let output = Command::new(tool).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().next().map(|line| line.trim().to_owned())
}

fn tool_available(tool: &str) -> bool {
    Command::new(tool)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_document_lists_contract_and_capabilities_hide_key_values() {
        let schema = schema_document();
        assert_eq!(
            schema.get("schema_version"),
            Some(&json!(REPORT_SCHEMA_VERSION))
        );
        assert_eq!(
            schema.get("exit_codes").and_then(|v| v.get("3")),
            Some(&json!("abstain_or_no_result"))
        );
        assert_eq!(
            schema.get("exit_codes").and_then(|v| v.get("4")),
            Some(&json!("risk_threshold_exceeded"))
        );
        assert!(
            schema
                .get("commands")
                .and_then(|v| v.get("analyze"))
                .is_some_and(Value::is_object)
        );
        assert!(
            schema
                .get("commands")
                .and_then(|v| v.get("blame"))
                .and_then(|v| v.get("aliases"))
                .is_some_and(Value::is_array)
        );

        let caps = capabilities_document();
        assert_eq!(
            caps.get("schema_version"),
            Some(&json!(REPORT_SCHEMA_VERSION))
        );
        assert!(
            caps.get("llm_keys_set")
                .and_then(|v| v.get("ANTHROPIC_API_KEY"))
                .is_some_and(Value::is_boolean)
        );
        assert!(caps.get("languages").is_some_and(Value::is_array));
    }

    #[test]
    fn schema_bench_key_fields_match_eval_report_struct() -> crate::error::Result<()> {
        let schema = schema_document();
        // Every documented key field must exist on the serialized report struct.
        let bench_fields = schema
            .get("commands")
            .and_then(|v| v.get("bench"))
            .and_then(|v| v.get("key_fields"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_ne!(bench_fields.len(), 0);
        let empty_metrics = || crate::eval::MethodMetrics {
            total: 0,
            top1_hits: 0,
            top3_hits: 0,
            top5_hits: 0,
            mrr: 0.0,
            abstentions: 0,
            selective_top1_precision: 0.0,
            pure_addition_total: 0,
            pure_addition_top1_hits: 0,
            avg_candidates: 0.0,
        };
        let empty_bench = crate::eval::EvalReport {
            schema_version: REPORT_SCHEMA_VERSION,
            git_cause: empty_metrics(),
            plain_blame: empty_metrics(),
            cause_wins: 0,
            blame_wins: 0,
            ties_hit: 0,
            ties_miss: 0,
            abstain_reasons: std::collections::BTreeMap::new(),
            slices: std::collections::BTreeMap::new(),
            total_elapsed_ms: 0,
            cases: Vec::new(),
        };
        let bench_value = serde_json::to_value(&empty_bench)?;
        for field in bench_fields {
            let Some(name) = field.as_str() else {
                return Err(crate::error::CauseError::ParseError {
                    context: "schema",
                    detail: "bench key_fields must be strings".to_owned(),
                });
            };
            assert!(
                bench_value.get(name).is_some(),
                "bench key field {name} missing from EvalReport"
            );
        }
        Ok(())
    }
}
