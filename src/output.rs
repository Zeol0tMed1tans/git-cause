//! Human-readable and JSON formatters writing to an injected `std::io::Write`.

use std::io::Write;

use crate::bisect::BisectOutcome;
use crate::candidates::{EvidenceItem, EvidenceKind};
use crate::error::Result;
use crate::eval::{CaseOutcome, EvalReport};
use crate::ranking::{CandidateVerification, CauseReport};
use crate::types::{AbstainReason, Confidence, SymbolInfo};
use crate::verify::{RevertVerdict, VerificationReport, VerificationStatus};

/// Writes a [`CauseReport`] in human-readable terminal format or JSON.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_cause_report(
    out: &mut impl Write,
    report: &CauseReport,
    top: usize,
    explain: bool,
    json: bool,
) -> Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, report)?;
        writeln!(out)?;
        return Ok(());
    }

    writeln!(out, "Fix commit : {}", report.fix_commit.short())?;
    if let Some(parent) = &report.parent_commit {
        writeln!(out, "Parent     : {}", parent.short())?;
    }
    writeln!(
        out,
        "Confidence : {}",
        format_confidence(report.confidence, report.abstain_reason)
    )?;
    if !report.fix_profile.symbols.is_empty() {
        writeln!(
            out,
            "Symbols    : {}",
            report.fix_profile.symbols.join(", ")
        )?;
    }
    if report.fix_profile.pure_addition_only {
        writeln!(out, "Profile    : pure-addition fix (0 deleted lines)")?;
    }
    if let Some(ref ver) = report.verification {
        write_verification_summary(out, ver)?;
    }
    for warning in &report.warnings {
        writeln!(out, "Warning    : {warning}")?;
    }

    if report.candidates.is_empty() {
        writeln!(out, "\nNo candidate causal commits found.")?;
        return Ok(());
    }

    writeln!(out, "\nCandidates:")?;
    for (idx, candidate) in report.candidates.iter().take(top).enumerate() {
        let rank = idx + 1;
        let squash_tag = if candidate.is_coarse_squash {
            " [squash]"
        } else {
            ""
        };
        let cosmetic_tag = if candidate.cosmetic_only {
            " [cosmetic]"
        } else {
            ""
        };
        let verify_tag = candidate
            .verification
            .as_ref()
            .map_or("", format_candidate_verification);
        writeln!(
            out,
            "  {rank}. {} (score {}) {}{}{}{}",
            candidate.commit.short(),
            candidate.score,
            candidate.subject,
            squash_tag,
            cosmetic_tag,
            verify_tag
        )?;
        if let Some(sym) = &candidate.primary_symbol {
            writeln!(out, "     symbol: {sym}")?;
        }
        if !candidate.pr_numbers.is_empty() {
            let prs = candidate
                .pr_numbers
                .iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(out, "     pr    : {prs}")?;
        }
        for item in &candidate.evidence {
            writeln!(out, "     ev    : {}", format_evidence(item))?;
        }
        if explain {
            for comp in &candidate.breakdown {
                writeln!(
                    out,
                    "     score : {:+.3}  {} — {}",
                    comp.delta, comp.name, comp.detail
                )?;
            }
        }
    }
    Ok(())
}

/// Writes an [`EvalReport`] in tabular terminal format or JSON.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_eval_report(out: &mut impl Write, report: &EvalReport, json: bool) -> Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, report)?;
        writeln!(out)?;
        return Ok(());
    }

    let c = &report.git_cause;
    let b = &report.plain_blame;
    writeln!(out, "Benchmark summary ({} case(s)):", c.total)?;
    writeln!(
        out,
        "  {:<18} {:>8} {:>8} {:>8} {:>7} {:>8} {:>9}",
        "Method", "Top-1", "Top-3", "Top-5", "MRR", "Abstain", "AvgCands"
    )?;
    writeln!(
        out,
        "  {:<18} {:>3}/{:<4} {:>3}/{:<4} {:>3}/{:<4} {:>7.3} {:>8} {:>9.2}",
        "git-cause",
        c.top1_hits,
        c.total,
        c.top3_hits,
        c.total,
        c.top5_hits,
        c.total,
        c.mrr,
        c.abstentions,
        c.avg_candidates
    )?;
    writeln!(
        out,
        "  {:<18} {:>3}/{:<4} {:>3}/{:<4} {:>3}/{:<4} {:>7.3} {:>8} {:>9.2}",
        "plain git blame",
        b.top1_hits,
        b.total,
        b.top3_hits,
        b.total,
        b.top5_hits,
        b.total,
        b.mrr,
        b.abstentions,
        b.avg_candidates
    )?;
    if c.pure_addition_total > 0 {
        writeln!(
            out,
            "  pure-addition Top-1: git-cause {}/{}, plain git blame {}/{}",
            c.pure_addition_top1_hits,
            c.pure_addition_total,
            b.pure_addition_top1_hits,
            b.pure_addition_total
        )?;
    }
    writeln!(
        out,
        "  selective Top-1 precision: git-cause {:.1}%, plain git blame {:.1}%",
        c.selective_top1_precision * 100.0,
        b.selective_top1_precision * 100.0
    )?;

    if !report.cases.is_empty() {
        writeln!(out, "\nPer-case results:")?;
        for case in &report.cases {
            let outcome = match case.outcome {
                CaseOutcome::CauseWin => "WIN",
                CaseOutcome::BlameWin => "LOSS",
                CaseOutcome::TieHit => "TIE+",
                CaseOutcome::TieMiss => "MISS",
            };
            let cause_r = case
                .cause_rank
                .map_or_else(|| "-".to_owned(), |r| format!("#{r}"));
            let blame_r = case
                .blame_rank
                .map_or_else(|| "-".to_owned(), |r| format!("#{r}"));
            writeln!(
                out,
                "  [{outcome:<4}] {:<24} cause={cause_r:<4} blame={blame_r:<4} conf={:?}",
                case.id, case.cause_confidence
            )?;
        }
    }
    Ok(())
}

/// Writes extracted tree-sitter symbols for a source file.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_symbols(out: &mut impl Write, symbols: &[SymbolInfo], json: bool) -> Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, symbols)?;
        writeln!(out)?;
        return Ok(());
    }
    if symbols.is_empty() {
        writeln!(out, "No symbols found.")?;
        return Ok(());
    }
    for sym in symbols {
        writeln!(
            out,
            "{:<10} {:<32} L{}",
            format!("{:?}", sym.kind),
            sym.qualified_name,
            sym.span
        )?;
    }
    Ok(())
}

const fn format_confidence(confidence: Confidence, reason: Option<AbstainReason>) -> &'static str {
    match (confidence, reason) {
        (Confidence::High, _) => "high",
        (Confidence::Medium, _) => "medium",
        (Confidence::Low, _) => "low",
        (Confidence::Abstain, Some(AbstainReason::RootCommit)) => "abstain (root commit)",
        (Confidence::Abstain, Some(AbstainReason::NoSubstantiveDiff)) => {
            "abstain (no substantive diff)"
        }
        (Confidence::Abstain, Some(AbstainReason::NoCandidates)) => "abstain (no candidates)",
        (Confidence::Abstain, Some(AbstainReason::OnlyCosmeticCandidates)) => {
            "abstain (only cosmetic candidates)"
        }
        (Confidence::Abstain, None) => "abstain",
    }
}

fn format_evidence(item: &EvidenceItem) -> String {
    match &item.kind {
        EvidenceKind::DirectLineBlame { path, lines } => {
            format!("direct blame {path}:{lines}")
        }
        EvidenceKind::BlamePeeledThroughCosmetic {
            path,
            lines,
            skipped_cosmetic,
        } => {
            let skipped = skipped_cosmetic
                .iter()
                .map(crate::types::CommitId::short)
                .collect::<Vec<_>>()
                .join(", ");
            format!("blame peeled past [{skipped}] -> {path}:{lines}")
        }
        EvidenceKind::SymbolIntroduced { path, symbol } => {
            format!("symbol introduced: {symbol} in {path}")
        }
        EvidenceKind::SymbolBodyModified {
            path,
            symbol,
            hunk_distance,
        } => {
            format!("symbol modified: {symbol} in {path} (dist {hunk_distance})")
        }
        EvidenceKind::PickaxeTokenMatch { path, token } => {
            format!("pickaxe '{token}' in {path}")
        }
        EvidenceKind::ContextAnchorBlame { path, lines } => {
            format!("anchor blame {path}:{lines}")
        }
        EvidenceKind::BisectFirstBad => "bisect proved exact first-bad commit".to_owned(),
        EvidenceKind::RevertConfirmedFix => {
            "clean revert on pre-fix parent made repro pass".to_owned()
        }
    }
}

/// Writes a standalone [`VerificationReport`] in terminal or JSON format.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_verification_report(
    out: &mut impl Write,
    report: &VerificationReport,
    json: bool,
) -> Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, report)?;
        writeln!(out)?;
        return Ok(());
    }
    writeln!(out, "Bad commit : {}", report.bad_commit.short())?;
    if let Some(ref good) = report.good_commit {
        writeln!(out, "Good bound : {}", good.short())?;
    }
    write_verification_summary(out, report)?;
    for rev in &report.reverts {
        writeln!(
            out,
            "Revert     : {} -> {}",
            rev.commit.short(),
            format_revert_verdict(rev.verdict)
        )?;
    }
    for warning in &report.warnings {
        writeln!(out, "Warning    : {warning}")?;
    }
    Ok(())
}

fn write_verification_summary(out: &mut impl Write, ver: &VerificationReport) -> Result<()> {
    let status = match ver.status {
        VerificationStatus::Completed => "completed",
        VerificationStatus::InvalidReproFixFailed => "invalid repro (failed on fix commit)",
        VerificationStatus::InvalidReproBadPassed => "invalid repro (passed on bad commit)",
        VerificationStatus::InvalidReproUntestable => "invalid repro (untestable)",
    };
    writeln!(out, "Verify     : {status} ({} probe(s))", ver.probes.len())?;
    if let Some(ref bisect) = ver.bisect {
        match bisect {
            BisectOutcome::ExactFirstBad { commit } => {
                writeln!(out, "Bisect     : exact first-bad {}", commit.short())?;
            }
            BisectOutcome::AmbiguousWithSkipped {
                bad_commit,
                candidates,
            } => {
                let ids = candidates
                    .iter()
                    .map(crate::types::CommitId::short)
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(
                    out,
                    "Bisect     : ambiguous near {} (candidates: {ids})",
                    bad_commit.short()
                )?;
            }
            BisectOutcome::BugPresentAtRoot { root } => {
                writeln!(out, "Bisect     : bug present at root {}", root.short())?;
            }
            BisectOutcome::NoGoodCommitFound { oldest_tested } => {
                writeln!(
                    out,
                    "Bisect     : no good commit found (oldest tested: {})",
                    oldest_tested.short()
                )?;
            }
            BisectOutcome::EmptyRange => {
                writeln!(out, "Bisect     : empty range")?;
            }
        }
    }
    Ok(())
}

const fn format_candidate_verification(v: &CandidateVerification) -> &'static str {
    let revert_ok = matches!(v.revert, Some(RevertVerdict::ConfirmedFixByRevert));
    let revert_no = matches!(v.revert, Some(RevertVerdict::RevertDidNotFix));
    let revert_conflict = matches!(v.revert, Some(RevertVerdict::Conflict));
    match (
        v.bisect_exact_first_bad,
        revert_ok,
        revert_no,
        revert_conflict,
    ) {
        (true, true, _, _) => " [verified: bisect+revert]",
        (true, false, true, _) => " [verified: bisect; revert did not fix]",
        (true, false, false, true) => " [verified: bisect; revert conflict]",
        (true, false, _, _) => " [verified: bisect]",
        (false, true, _, _) => " [verified: revert-confirmed]",
        (false, false, true, _) => " [revert-did-not-fix]",
        (false, false, false, true) => " [revert-conflict]",
        _ if v.bisect_ambiguous_candidate => " [bisect-ambiguous]",
        _ => "",
    }
}

const fn format_revert_verdict(verdict: RevertVerdict) -> &'static str {
    match verdict {
        RevertVerdict::ConfirmedFixByRevert => "confirmed fix (repro passed)",
        RevertVerdict::RevertDidNotFix => "did not fix (repro still failed)",
        RevertVerdict::Conflict => "revert conflict",
        RevertVerdict::Untestable => "untestable (skip/timeout)",
        RevertVerdict::RootCommit => "root commit (cannot revert)",
    }
}
