#!/usr/bin/env python3
"""Leave-one-repo-out shadow-classifier leakage audit (Tune split only).

Quantifies how accurately a regularized linear ranker can pick the true cause commit
among the top-5 non-cosmetic candidates under three nested information sets:
  1. metadata_side_channel    — timestamp rank, diff size, squash/PR flags only
  2. message_blind_packet     — metadata + fix-diff/candidate-diff token overlap + score terms
  3. sha_redacted_fix_message — message-blind packet + SHA/Fixes-redacted fix message overlap

Strictly reads only Tune-split cases from `benchmarks/splits/holdout_v1.json`.
"""

from __future__ import annotations

import argparse
import json
import math
import re
import subprocess
from pathlib import Path
from typing import Dict, List, Set, Tuple

REPO_ROOT = Path(__file__).resolve().parent.parent
SPLIT_PATH = REPO_ROOT / "benchmarks" / "splits" / "holdout_v1.json"
RESULTS_DIR = REPO_ROOT / "benchmarks" / "results"
DEFAULT_OUT = RESULTS_DIR / "leakage_audit_tune.json"

RESULT_FILES = {
    "liburing": "liburing_fixes_all.json",
    "libbpf": "libbpf_fixes_100.json",
    "fish_shell": "multilang_fish_shell.json",
    "aya": "multilang_aya.json",
    "pytest": "multilang_pytest.json",
    "codemirror5": "multilang_codemirror5.json",
    "express": "multilang_express.json",
    "eslint": "multilang_eslint.json",
    "ebpf": "multilang_ebpf.json",
    "fzf": "multilang_fzf.json",
    "fish_shell_cpp": "multilang_fish_shell_cpp.json",
    "fmt": "multilang_fmt.json",
    "nlohmann_json": "multilang_nlohmann_json.json",
    "jgit": "multilang_jgit.json",
    "junit5": "multilang_junit5.json",
    "gitextensions": "multilang_gitextensions.json",
}

TOK_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]{2,}")
HEX_RE = re.compile(r"\b[0-9a-f]{7,40}\b", re.IGNORECASE)
STOP_TOKENS = {
    "the", "and", "for", "with", "from", "that", "this", "not", "are", "was", "were",
    "have", "has", "had", "but", "into", "when", "where", "which", "return", "const",
    "static", "void", "int", "char", "struct", "class", "def", "pub", "let", "var",
    "null", "none", "true", "false", "else", "elif", "while", "switch", "case", "break",
    "continue", "size_t", "unsigned", "signed", "self", "this", "auto", "bool",
    "fix", "fixes", "bug", "error", "warning", "include", "define", "ifdef", "endif",
}


def run_git(repo_dir: Path, args: List[str]) -> str:
    proc = subprocess.run(
        ["git", "-C", str(repo_dir), "-c", "core.quotePath=false", *args],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    return proc.stdout if proc.returncode == 0 else ""


def tokenize(text: str) -> Set[str]:
    return {t.lower() for t in TOK_RE.findall(text) if t.lower() not in STOP_TOKENS}


def diff_changed_text(diff_text: str) -> str:
    lines: List[str] = []
    for line in diff_text.splitlines():
        if (line.startswith("+") and not line.startswith("+++")) or (
            line.startswith("-") and not line.startswith("---")
        ):
            lines.append(line[1:])
    return "\n".join(lines)


def redact_fix_message(msg: str) -> str:
    kept: List[str] = []
    for line in msg.splitlines():
        if line.strip().lower().startswith("fixes:"):
            continue
        cleaned = HEX_RE.sub(" ", line)
        kept.append(cleaned)
    return "\n".join(kept)


def commit_diff_and_stats(repo_dir: Path, sha: str) -> Tuple[str, int, int, int]:
    numstat = run_git(repo_dir, ["show", "--numstat", "--format=", "-m", "--first-parent", sha])
    ins = dels = files = 0
    for line in numstat.splitlines():
        parts = line.split("\t")
        if len(parts) >= 3:
            files += 1
            if parts[0].isdigit():
                ins += int(parts[0])
            if parts[1].isdigit():
                dels += int(parts[1])
    diff_text = run_git(repo_dir, ["show", "--unified=0", "--format=", "-m", "--first-parent", sha])
    return diff_changed_text(diff_text[:65536]), ins, dels, files


def jaccard(a: Set[str], b: Set[str]) -> float:
    if not a or not b:
        return 0.0
    inter = len(a & b)
    if inter == 0:
        return 0.0
    return inter / len(a | b)


def extract_case_records(repo_dir: Path, bin_path: Path, slug: str, case: dict) -> dict | None:
    fix = case["fix_commit"]
    expected = {s.lower() for s in case["expected_causes"]}
    proc = subprocess.run(
        [str(bin_path), "analyze", fix, "--repo", str(repo_dir), "--json"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if proc.returncode != 0:
        return None
    report = json.loads(proc.stdout)
    cands = [c for c in report.get("candidates", []) if not c.get("cosmetic_only")][:5]
    if len(cands) < 2:
        return None
    labels = [1 if c["commit"].lower() in expected else 0 for c in cands]
    if sum(labels) == 0 or sum(labels) == len(labels):
        return None

    fix_diff_text, _, _, _ = commit_diff_and_stats(repo_dir, fix)
    fix_diff_toks = tokenize(fix_diff_text)
    raw_fix_msg = run_git(repo_dir, ["log", "-1", "--format=%s%n%b", fix])
    redacted_msg = redact_fix_message(raw_fix_msg)
    fix_msg_toks = tokenize(redacted_msg)

    timestamps = sorted(c["timestamp"] for c in cands)
    n_ts = max(len(timestamps) - 1, 1)

    rows: List[dict] = []
    for cand, label in zip(cands, labels):
        sha = cand["commit"]
        c_diff_text, ins, dels, files = commit_diff_and_stats(repo_dir, sha)
        c_diff_toks = tokenize(c_diff_text)
        c_msg_raw = run_git(repo_dir, ["log", "-1", "--format=%s%n%b", sha])
        c_msg_toks = tokenize(c_msg_raw)

        ts_rank = timestamps.index(cand["timestamp"]) / n_ts
        meta_feats = [
            ts_rank,
            math.log1p(ins),
            math.log1p(dels),
            math.log1p(files),
            1.0 if cand.get("is_coarse_squash") else 0.0,
            1.0 if cand.get("pr_numbers") else 0.0,
        ]

        comp_names = {b["name"] for b in cand.get("breakdown", [])}
        blind_feats = meta_feats + [
            math.log1p(len(fix_diff_toks & c_diff_toks)),
            jaccard(fix_diff_toks, c_diff_toks),
            math.log1p(len(fix_diff_toks & c_msg_toks)),
            jaccard(fix_diff_toks, c_msg_toks),
            float(cand.get("score", 0.0)),
            1.0 if ("direct_line_blame" in comp_names or "blame_peeled_cosmetic" in comp_names) else 0.0,
            1.0 if "symbol_body_modified" in comp_names else 0.0,
            1.0 if "symbol_introduced" in comp_names else 0.0,
            1.0 if "context_anchor_blame" in comp_names else 0.0,
            1.0 if "pickaxe_token_match" in comp_names else 0.0,
            1.0 if "guard_removed" in comp_names else 0.0,
            1.0 if "operand_introduced" in comp_names else 0.0,
        ]

        msg_feats = blind_feats + [
            math.log1p(len(fix_msg_toks & c_msg_toks)),
            jaccard(fix_msg_toks, c_msg_toks),
            math.log1p(len(fix_msg_toks & c_diff_toks)),
            jaccard(fix_msg_toks, c_diff_toks),
        ]

        rows.append(
            {
                "label": label,
                "metadata_side_channel": meta_feats,
                "message_blind_packet": blind_feats,
                "sha_redacted_fix_message": msg_feats,
            }
        )

    return {"repo": slug, "id": case["id"], "candidates": rows}


def standardize_fit(xs: List[List[float]]) -> Tuple[List[float], List[float]]:
    dim = len(xs[0])
    means = [sum(row[j] for row in xs) / len(xs) for j in range(dim)]
    stds = []
    for j in range(dim):
        var = sum((row[j] - means[j]) ** 2 for row in xs) / len(xs)
        stds.append(math.sqrt(var) if var > 1e-12 else 1.0)
    return means, stds


def standardize_apply(x: List[float], means: List[float], stds: List[float]) -> List[float]:
    return [(x[j] - means[j]) / stds[j] for j in range(len(x))]


def sigmoid(z: float) -> float:
    if z >= 0:
        ez = math.exp(-min(z, 40.0))
        return 1.0 / (1.0 + ez)
    ez = math.exp(max(z, -40.0))
    return ez / (1.0 + ez)


def train_pairwise_ranker(train_cases: List[dict], feat_key: str, l2: float = 1.0, steps: int = 250, lr: float = 0.08) -> Tuple[List[float], List[float], List[float]]:
    all_x = [row[feat_key] for c in train_cases for row in c["candidates"]]
    means, stds = standardize_fit(all_x)
    dim = len(means)
    diffs: List[List[float]] = []
    for c in train_cases:
        pos = [standardize_apply(r[feat_key], means, stds) for r in c["candidates"] if r["label"] == 1]
        neg = [standardize_apply(r[feat_key], means, stds) for r in c["candidates"] if r["label"] == 0]
        for xp in pos:
            for xn in neg:
                diffs.append([xp[j] - xn[j] for j in range(dim)])
    w = [0.0] * dim
    n_pairs = max(len(diffs), 1)
    for _ in range(steps):
        grad = [-l2 * w[j] / n_pairs for j in range(dim)]
        for d in diffs:
            dot = sum(w[j] * d[j] for j in range(dim))
            coeff = 1.0 - sigmoid(dot)
            for j in range(dim):
                grad[j] += coeff * d[j] / n_pairs
        for j in range(dim):
            w[j] += lr * grad[j]
    return w, means, stds


def eval_loro(cases: List[dict], feat_key: str) -> dict:
    repos = sorted({c["repo"] for c in cases})
    top1_hits = 0
    pair_correct = 0.0
    pair_total = 0
    for held in repos:
        train = [c for c in cases if c["repo"] != held]
        test = [c for c in cases if c["repo"] == held]
        if not train or not test:
            continue
        w, means, stds = train_pairwise_ranker(train, feat_key)
        for c in test:
            scored = []
            for r in c["candidates"]:
                x = standardize_apply(r[feat_key], means, stds)
                s = sum(w[j] * x[j] for j in range(len(w)))
                scored.append((s, r["label"]))
            best = max(range(len(scored)), key=lambda i: (scored[i][0], -i))
            if scored[best][1] == 1:
                top1_hits += 1
            pos = [s for s, lbl in scored if lbl == 1]
            neg = [s for s, lbl in scored if lbl == 0]
            for sp in pos:
                for sn in neg:
                    pair_total += 1
                    if sp > sn:
                        pair_correct += 1.0
                    elif sp == sn:
                        pair_correct += 0.5
    n = len(cases)
    return {
        "feature_set": feat_key,
        "cases": n,
        "top1_hits": top1_hits,
        "top1_accuracy": round(top1_hits / n, 4) if n else 0.0,
        "pairwise_auc": round(pair_correct / pair_total, 4) if pair_total else 0.0,
        "pairs_evaluated": pair_total,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-dir", default="/tmp/git-cause-oss-bench")
    parser.add_argument("--bin", default=str(REPO_ROOT / "target" / "release" / "git-cause"))
    parser.add_argument("--out", default=str(DEFAULT_OUT))
    args = parser.parse_args()

    split = json.loads(SPLIT_PATH.read_text(encoding="utf-8"))
    repo_root = Path(args.repo_dir)
    bin_path = Path(args.bin)

    total_tune = 0
    skipped_single_or_absent = 0
    eligible: List[dict] = []

    for slug, fn in RESULT_FILES.items():
        path = RESULTS_DIR / fn
        repo_dir = repo_root / f"{slug}.git"
        if not path.exists() or not repo_dir.is_dir():
            continue
        tune_ids = set(split["repos"].get(slug, {}).get("tune", []))
        hold_ids = set(split["repos"].get(slug, {}).get("holdout", []))
        data = json.loads(path.read_text(encoding="utf-8"))
        for case in data["cases"]:
            cid = case["id"]
            if cid in hold_ids or cid not in tune_ids:
                continue
            total_tune += 1
            rec = extract_case_records(repo_dir, bin_path, slug, case)
            if rec is None:
                skipped_single_or_absent += 1
            else:
                eligible.append(rec)

    results = {}
    for key in ("metadata_side_channel", "message_blind_packet", "sha_redacted_fix_message"):
        results[key] = eval_loro(eligible, key)

    report = {
        "schema_version": 1,
        "split": "holdout_v1.json (tune only; holdout sealed)",
        "cv": "leave-one-repo-out regularized pairwise logistic ranker (L2=1.0)",
        "tune_total_scanned": total_tune,
        "eligible_contested_top5": len(eligible),
        "skipped_single_or_absent_in_top5": skipped_single_or_absent,
        "repos_represented": sorted({c["repo"] for c in eligible}),
        "results": results,
        "deltas": {
            "blind_minus_metadata_auc": round(
                results["message_blind_packet"]["pairwise_auc"]
                - results["metadata_side_channel"]["pairwise_auc"],
                4,
            ),
            "message_minus_blind_auc": round(
                results["sha_redacted_fix_message"]["pairwise_auc"]
                - results["message_blind_packet"]["pairwise_auc"],
                4,
            ),
            "message_minus_blind_top1": round(
                results["sha_redacted_fix_message"]["top1_accuracy"]
                - results["message_blind_packet"]["top1_accuracy"],
                4,
            ),
        },
    }
    out_path = Path(args.out)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
