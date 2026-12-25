#!/usr/bin/env python3
"""Tune-only miss analyzer for the security benchmark.

For every Tune-split case that the recorded deterministic run did not rank #1, re-runs
`git-cause analyze` and reports where the developer-labeled cause landed, what evidence it
carried, and what the wrong top-1 carried. Holdout cases are never inspected.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
from collections import Counter
from pathlib import Path
from typing import Dict, List, Optional

REPO_ROOT = Path(__file__).resolve().parent.parent
SPLIT_PATH = REPO_ROOT / "benchmarks" / "splits" / "security_holdout_v1.json"


def git_subject(git_dir: Path, sha: str) -> str:
    proc = subprocess.run(
        ["git", f"--git-dir={git_dir}", "log", "-1", "--format=%cs %s", sha],
        capture_output=True,
        text=True,
        errors="replace",
    )
    return proc.stdout.strip()[:90]


def kinds(candidate: dict) -> Counter:
    counter: Counter = Counter()
    for item in candidate.get("evidence", []):
        counter[item["kind"]["kind"]] += 1
    return counter


def find(candidates: List[dict], sha: str) -> Optional[int]:
    for idx, cand in enumerate(candidates):
        if cand["commit"].startswith(sha[:12]):
            return idx
    return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", default="/tmp/git-cause-sec-bench")
    parser.add_argument("--results-dir", default="/tmp/sec-results")
    parser.add_argument("--repo", default="")
    parser.add_argument("--bin", default=str(REPO_ROOT / "target" / "release" / "git-cause"))
    args = parser.parse_args()

    split = json.loads(SPLIT_PATH.read_text(encoding="utf-8"))
    tune_ids = set(split["tune_ids"])
    work_dir = Path(args.work_dir)
    results_dir = Path(args.results_dir)

    summary: Counter = Counter()
    for manifest in sorted((REPO_ROOT / "benchmarks" / "security_manifests").glob("*.json")):
        slug = manifest.stem
        if slug == "index" or (args.repo and slug != args.repo):
            continue
        result_path = results_dir / f"{slug}.json"
        if not result_path.exists():
            continue
        results = json.loads(result_path.read_text(encoding="utf-8"))
        by_id: Dict[str, dict] = {case["id"]: case for case in results["cases"]}
        git_dir = work_dir / f"{slug}.git"
        for case in json.loads(manifest.read_text(encoding="utf-8")):
            if case["id"] not in tune_ids:
                continue
            recorded = by_id.get(case["id"])
            if recorded and recorded["cause_rank"] == 1:
                summary["hit"] += 1
                continue
            proc = subprocess.run(
                [args.bin, "analyze", case["fix_commit"], "--repo", str(git_dir), "--json"],
                capture_output=True,
                text=True,
                errors="replace",
            )
            if proc.returncode != 0:
                print(f"[{slug}] {case['id']} analyze failed: {proc.stderr.strip()[:160]}")
                summary["analyze_failed"] += 1
                continue
            report = json.loads(proc.stdout)
            candidates = report["candidates"]
            expected = case["expected_causes"][0]
            idx = find(candidates, expected)
            summary["miss"] += 1
            if idx is None:
                bucket = "absent_from_candidates"
            elif idx < 3:
                bucket = "rank_2_3"
            elif idx < 5:
                bucket = "rank_4_5"
            else:
                bucket = "rank_6_plus"
            summary[bucket] += 1
            head = candidates[0]
            print(
                f"[{slug}] {case['id']} pure={recorded['is_pure_addition'] if recorded else '?'} "
                f"conf={report['confidence']} fix={git_subject(git_dir, case['fix_commit'])}"
            )
            if idx is None:
                print(f"    cause ABSENT ({len(candidates)} candidates): {git_subject(git_dir, expected)}")
            else:
                cand = candidates[idx]
                print(
                    f"    cause #{idx + 1} score={cand['score']:.3f} {dict(kinds(cand))} "
                    f"{git_subject(git_dir, expected)}"
                )
            print(
                f"    top1  score={head['score']:.3f} {dict(kinds(head))} {git_subject(git_dir, head['commit'])}"
            )
            for comp in head["breakdown"]:
                if comp["delta"] < -0.1 or "wide" in comp["name"]:
                    print(f"        top1 {comp['name']} {comp['delta']:.3f} {comp['detail'][:90]}")

    print("summary:", dict(summary))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
