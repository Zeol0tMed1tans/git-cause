#!/usr/bin/env python3
"""Offline Tune-only miss classifier (never emits per-case Holdout data)."""
import argparse
import json
import os
import subprocess
from collections import Counter

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SPLIT_PATH = os.path.join(REPO_ROOT, "benchmarks/splits/holdout_v1.json")
RESULTS_DIR = os.path.join(REPO_ROOT, "benchmarks/results")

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

def git_lines(repo_dir, args):
    out = subprocess.check_output(["git", "-C", repo_dir] + args, text=True, errors="replace")
    return [line for line in out.splitlines() if line.strip()]

def main():
    parser = argparse.ArgumentParser(description="Classify Tune-split misses only.")
    parser.add_argument("--repo-dir", default="/tmp/git-cause-oss-bench")
    parser.add_argument("--results-dir", default=RESULTS_DIR)
    parser.add_argument("--show-cases", action="store_true")
    args = parser.parse_args()

    split = json.load(open(SPLIT_PATH, encoding="utf-8"))
    cats = Counter()
    by_repo = Counter()
    rows = []

    for slug, fn in RESULT_FILES.items():
        path = os.path.join(args.results_dir, fn)
        if not os.path.exists(path):
            continue
        tune_ids = set(split["repos"].get(slug, {}).get("tune", []))
        hold_ids = set(split["repos"].get(slug, {}).get("holdout", []))
        data = json.load(open(path, encoding="utf-8"))
        repo_dir = os.path.join(args.repo_dir, f"{slug}.git")
        for c in data["cases"]:
            cid = c["id"]
            if cid in hold_ids or cid not in tune_ids:
                continue
            rank = c["cause_rank"]
            if rank == 1:
                cats["rank_1"] += 1
                continue
            by_repo[slug] += 1
            if c["cause_confidence"] == "abstain":
                cat = "abstained"
            elif rank is not None and rank <= 3:
                cat = "rank_2_3"
            elif rank is not None:
                cat = "rank_4_plus"
            elif os.path.isdir(repo_dir):
                fix = c["fix_commit"]
                exp = c["expected_causes"][0]
                exp_parents = git_lines(repo_dir, ["rev-list", "--parents", "-n", "1", exp])[0].split()
                if len(exp_parents) > 2:
                    cat = "cause_is_merge_commit"
                else:
                    fix_files = set(git_lines(repo_dir, ["diff-tree", "--no-commit-id", "--name-only", "-r", fix]))
                    if len(exp_parents) == 2:
                        exp_files = set(git_lines(repo_dir, ["diff", "--name-only", exp_parents[1], exp]))
                    else:
                        exp_files = set(git_lines(repo_dir, ["diff-tree", "--no-commit-id", "--root", "--name-only", "-r", exp]))
                    cat = "same_file_absent" if (fix_files & exp_files) else "cross_file_absent"
            else:
                cat = "absent_unclassified"
            cats[cat] += 1
            rows.append((slug, cid, rank, c["blame_rank"], cat, c.get("diagnostics")))

    print("Tune split classification (Holdout sealed):", dict(cats))
    print("Tune misses by repo:", dict(by_repo))
    if args.show_cases:
        for slug, cid, rank, blame, cat, diag in rows:
            extra = ""
            if diag:
                extra = f" cands={diag['candidate_count']} top1={diag['top1_score']} exp={diag['expected_cause_score']}"
            print(f"  [{slug}] {cid} rank={rank} blame={blame} cat={cat}{extra}")

if __name__ == "__main__":
    main()
