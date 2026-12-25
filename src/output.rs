//! Human-readable and JSON formatters writing to an injected `std::io::Write`.

use std::io::Write;

use crate::adjudicate::{AdjudicationReport, LlmVerdict};
use crate::bisect::BisectOutcome;
use crate::candidates::{EvidenceItem, EvidenceKind};
use crate::check::{CheckReport, RiskSignal};
use crate::error::Result;
use crate::eval::{CaseOutcome, EvalReport};
use crate::notes::{CausalNote, NoteResolution, NotesListReport, ReconciledNote};
use crate::query::{BlameCauseReport, BlameCauseSource, FileHistoryReport};
use crate::ranking::{CandidateVerification, CauseReport};
use crate::types::{AbstainReason, Confidence, REPORT_SCHEMA_VERSION, SymbolInfo};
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
        write_json(out, report)?;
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
    if let Some(ref adj) = report.adjudication {
        write_adjudication_summary(out, adj)?;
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
        if let Some(ref ca) = candidate.adjudication
            && !ca.why_written.is_empty()
        {
            writeln!(out, "     why   : {}", ca.why_written)?;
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
        write_json(out, report)?;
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
    writeln!(
        out,
        "  head-to-head: {} win, {} loss, {} tie-hit, {} tie-miss",
        report.cause_wins, report.blame_wins, report.ties_hit, report.ties_miss
    )?;
    if c.total > 0 {
        let avg_ms = report.total_elapsed_ms / (c.total as u64);
        writeln!(
            out,
            "  runtime: {} ms total ({avg_ms} ms/case)",
            report.total_elapsed_ms
        )?;
    }
    if !report.abstain_reasons.is_empty() {
        let parts: Vec<String> = report
            .abstain_reasons
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        writeln!(out, "  abstain reasons: {}", parts.join(", "))?;
    }
    for (key, s) in &report.slices {
        let denom = if s.total == 0 {
            1.0
        } else {
            usize_to_f64(s.total)
        };
        let pct = (usize_to_f64(s.top1_hits) / denom) * 100.0;
        let lo = s.top1_ci95_low * 100.0;
        let hi = s.top1_ci95_high * 100.0;
        writeln!(
            out,
            "  slice {key}: Top-1 {}/{} ({pct:.1}%, 95% CI [{lo:.1}%, {hi:.1}%]), Top-3 {}/{}, MRR {:.3} (blame {}/{})",
            s.top1_hits, s.total, s.top3_hits, s.total, s.mrr, s.blame_top1_hits, s.total
        )?;
    }

    write_eval_case_rows(out, &report.cases)
}

fn write_eval_case_rows(out: &mut impl Write, cases: &[crate::eval::CaseEval]) -> Result<()> {
    if cases.is_empty() {
        return Ok(());
    }
    writeln!(out, "\nPer-case results:")?;
    for case in cases {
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
    Ok(())
}

/// Writes extracted tree-sitter symbols for a source file.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_symbols(out: &mut impl Write, symbols: &[SymbolInfo], json: bool) -> Result<()> {
    if json {
        write_json(out, &symbols)?;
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
        EvidenceKind::CrossFileTokenMatch {
            seed_path,
            matched_path,
            token,
        } => {
            format!("cross-file pickaxe '{token}' ({seed_path} -> {matched_path})")
        }
        EvidenceKind::GuardRemoved {
            path,
            token,
            guard_text,
        } => {
            format!("guard/cleanup removed '{token}' in {path}: {guard_text}")
        }
        EvidenceKind::OperandIntroduced {
            path,
            token,
            in_existing_symbol,
        } => {
            let scope = if *in_existing_symbol {
                "symbol"
            } else {
                "file"
            };
            format!("guarded operand '{token}' introduced in {scope} ({path})")
        }
        EvidenceKind::ContextAnchorBlame { path, lines } => {
            format!("anchor blame {path}:{lines}")
        }
        EvidenceKind::BisectFirstBad => "bisect proved exact first-bad commit".to_owned(),
        EvidenceKind::RevertConfirmedFix => {
            "clean revert on pre-fix parent made repro pass".to_owned()
        }
        EvidenceKind::LlmAdjudicated { cited_evidence, .. } => {
            format!("llm adjudicated (citations: {})", cited_evidence.join("; "))
        }
    }
}

fn write_adjudication_summary(out: &mut impl Write, adj: &AdjudicationReport) -> Result<()> {
    let verdict = match adj.verdict {
        LlmVerdict::Introduced => "introduced",
        LlmVerdict::DidNotIntroduce => "did_not_introduce",
        LlmVerdict::CannotTell => "cannot_tell",
    };
    let picked = adj
        .cause_commit
        .as_ref()
        .map_or("none", crate::types::CommitId::short);
    writeln!(
        out,
        "LLM        : {verdict} ({picked}) via {:?}/{}",
        adj.provider, adj.model
    )?;
    if let Some(ref rat) = adj.rationale {
        writeln!(out, "Rationale  : {rat}")?;
    }
    Ok(())
}

/// Writes a [`BlameCauseReport`] for `git-cause blame <file:line>`.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_blame_cause_report(
    out: &mut impl Write,
    report: &BlameCauseReport,
    json: bool,
) -> Result<()> {
    if json {
        write_json(out, report)?;
        return Ok(());
    }
    writeln!(out, "Location   : {}:{}", report.path, report.line)?;
    if let Some(ref sym) = report.enclosing_symbol {
        writeln!(out, "Symbol     : {sym}")?;
    }
    writeln!(
        out,
        "Line from  : {} {}",
        report.line_commit.short(),
        report.line_subject
    )?;
    if let Some(ref sub) = report.substantive_commit {
        writeln!(out, "Substantive: {}", sub.short())?;
    }
    if let Some(ref defect) = report.defect_commit {
        let subj = report.defect_subject.as_deref().unwrap_or("");
        writeln!(out, "Defect by  : {} {subj}", defect.short())?;
    }
    if report.causal_chain.len() > 1 {
        let chain = report
            .causal_chain
            .iter()
            .map(crate::types::CommitId::short)
            .collect::<Vec<_>>()
            .join(" -> ");
        writeln!(out, "Chain      : {chain}")?;
    }
    if let Some(ref rat) = report.rationale {
        writeln!(out, "Rationale  : {rat}")?;
    }
    let src = match report.source {
        BlameCauseSource::CachedNoteOnLineCommit => "cached causal note on line commit",
        BlameCauseSource::CachedNoteReferencingLineCommit => {
            "cached causal note referencing this commit as cause"
        }
        BlameCauseSource::CosmeticPeelThrough => "AST cosmetic peel-through (no cached note)",
        BlameCauseSource::LiveTrace => "live causal trace",
        BlameCauseSource::BlameOnly => "blame only (no cached note)",
    };
    writeln!(out, "Source     : {src}")?;
    for w in &report.warnings {
        writeln!(out, "Warning    : {w}")?;
    }
    Ok(())
}

/// Writes a [`FileHistoryReport`] for `git-cause history <file>`.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_file_history_report(
    out: &mut impl Write,
    report: &FileHistoryReport,
    json: bool,
) -> Result<()> {
    if json {
        write_json(out, report)?;
        return Ok(());
    }
    writeln!(
        out,
        "Causal history for {} ({} file commit(s), {} link(s), {} reconciled, {} stale)",
        report.path,
        report.total_file_commits,
        report.entries.len(),
        report.reconciled_count,
        report.stale_count
    )?;
    for entry in &report.entries {
        let cause = entry
            .cause_commit
            .as_ref()
            .map_or("abstain", crate::types::CommitId::short);
        let res_tag = match entry.resolution {
            NoteResolution::Exact => "",
            NoteResolution::ReconciledByPatchId { .. } => " [reconciled:patch-id]",
            NoteResolution::ReconciledByMetadata { .. } => " [reconciled:meta]",
            NoteResolution::Stale { .. } => " [stale]",
        };
        writeln!(
            out,
            "  fix {} -> cause {cause} ({:?}) [tier:{}]{res_tag}  {}",
            entry.fix_commit.short(),
            entry.confidence,
            entry.evidence_tier.as_str(),
            entry.fix_subject
        )?;
        if let Some(ref rat) = entry.rationale {
            writeln!(out, "    why: {rat}")?;
        }
    }
    if !report.hotspots.is_empty() {
        writeln!(out, "\nHotspots:")?;
        for hs in &report.hotspots {
            writeln!(
                out,
                "  {} ({} fix(es))  {}",
                hs.commit.short(),
                hs.defect_count,
                hs.subject
            )?;
        }
    }
    Ok(())
}

/// Writes reconciled causal notes for `git-cause notes list`.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_notes_list(out: &mut impl Write, notes: &[ReconciledNote], json: bool) -> Result<()> {
    if json {
        let report = NotesListReport {
            schema_version: REPORT_SCHEMA_VERSION,
            notes: notes.to_vec(),
        };
        write_json(out, &report)?;
        return Ok(());
    }
    if notes.is_empty() {
        writeln!(out, "No causal notes recorded in refs/notes/cause.")?;
        return Ok(());
    }
    for rec in notes {
        let cause = rec
            .effective_cause
            .as_ref()
            .map_or("abstain", crate::types::CommitId::short);
        let status = match rec.resolution {
            NoteResolution::Exact => "exact",
            NoteResolution::ReconciledByPatchId { .. } => "reconciled:patch-id",
            NoteResolution::ReconciledByMetadata { .. } => "reconciled:meta",
            NoteResolution::Stale { .. } => "stale",
        };
        writeln!(
            out,
            "{} -> {}  [{status}] [tier:{}]  ({:?})  {}",
            rec.effective_fix.short(),
            cause,
            rec.note.effective_evidence_tier().as_str(),
            rec.note.confidence,
            rec.note.fix_subject
        )?;
    }
    Ok(())
}

/// Writes a single [`CausalNote`] for `git-cause notes show`.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_note_show(out: &mut impl Write, note: Option<&CausalNote>, json: bool) -> Result<()> {
    if json {
        write_json(out, &note)?;
        return Ok(());
    }
    let Some(n) = note else {
        writeln!(out, "No causal note found.")?;
        return Ok(());
    };
    let text = crate::notes::format_causal_note(n)?;
    write!(out, "{text}")?;
    Ok(())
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
        write_json(out, report)?;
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

/// Writes a [`CheckReport`] produced by `git-cause check` / `risk`.
///
/// # Errors
///
/// Returns I/O or JSON serialization errors.
pub fn write_check_report(out: &mut impl Write, report: &CheckReport, json: bool) -> Result<()> {
    if json {
        write_json(out, report)?;
        return Ok(());
    }
    writeln!(
        out,
        "Diff range : {}..{}",
        report.base_commit.short(),
        report.head_commit.short()
    )?;
    writeln!(
        out,
        "Risk       : {} (score {}) — {} file(s), {} hunk(s) checked",
        report.overall_risk.as_str(),
        report.risk_score,
        report.files_checked,
        report.hunks_checked
    )?;
    for warn in &report.warnings {
        writeln!(out, "Warning    : {warn}")?;
    }
    if report.findings.is_empty() {
        writeln!(out, "No regression-history risk signals found.")?;
        return Ok(());
    }
    writeln!(out, "\nFindings:")?;
    for finding in &report.findings {
        let sym = finding
            .symbol
            .as_deref()
            .map_or_else(String::new, |s| format!(" ({s})"));
        writeln!(
            out,
            "  [{}] {}:{} score {}{sym}",
            finding.risk.as_str().to_ascii_uppercase(),
            finding.path,
            finding.lines,
            finding.score
        )?;
        for sig in &finding.signals {
            writeln!(out, "    - {}", format_risk_signal(sig))?;
        }
    }
    Ok(())
}

fn format_risk_signal(signal: &RiskSignal) -> String {
    match signal {
        RiskSignal::PriorFixLine {
            fix_commit,
            fix_subject,
            original_cause,
            rationale,
            evidence_tier: _,
        } => {
            let cause_note = original_cause
                .as_ref()
                .map_or_else(String::new, |c| format!(" (cause {})", c.short()));
            let why = rationale
                .as_deref()
                .map_or_else(String::new, |r| format!(" — {r}"));
            format!(
                "touches prior fix {} {fix_subject}{cause_note}{why}",
                fix_commit.short()
            )
        }
        RiskSignal::KnownDefectOrigin {
            cause_commit,
            cause_subject,
            recorded_fixes,
        } => format!(
            "touches known defect origin {} {cause_subject} ({} fix note(s))",
            cause_commit.short(),
            recorded_fixes.len()
        ),
        RiskSignal::HotspotSymbol {
            symbol,
            defect_count,
            ..
        } => format!("hotspot symbol {symbol} ({defect_count} prior fix(es))"),
        RiskSignal::UnrecordedFixCommitTouch {
            fix_commit,
            fix_subject,
            traced_cause,
        } => {
            let traced = traced_cause
                .as_ref()
                .map_or_else(String::new, |c| format!(" (traced cause {})", c.short()));
            format!(
                "touches unrecorded fix {} {fix_subject}{traced}",
                fix_commit.short()
            )
        }
    }
}

/// Writes a compact single-line JSON document followed by a newline.
fn write_json<T: serde::Serialize>(out: &mut impl Write, value: &T) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

#[allow(clippy::cast_precision_loss)]
const fn usize_to_f64(value: usize) -> f64 {
    value as f64
}
