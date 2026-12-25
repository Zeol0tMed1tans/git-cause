#!/usr/bin/env python3
"""Aggregate security benchmark results by split and diff-shape/label slice.

By default, Holdout cases are excluded so design and tuning stay strictly on Tune.
Pass `--include-holdout` only once per milestone when unsealing the frozen Holdout.
"""

from __future__ import annotations

import argparse
import json
from collections import Counter
from pathlib import Path
from typing import Dict, List, Tuple

REPO_ROOT = Path(__file__).resolve().parent.parent
SPLITS_DIR = REPO_ROOT / "benchmarks" / "splits"
DEFAULT_RESULTS = REPO_ROOT / "benchmarks" / "results" / "security"


def fnv1a_64(data: bytes) -> int:
    h = 0xCBF29CE484222325
    for b in data:
        h ^= b
        h = (h * 0x0100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def splitmix64(state: int) -> Tuple[int, int]:
    state = (state + 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF
    z = state
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & 0xFFFFFFFFFFFFFFFF
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & 0xFFFFFFFFFFFFFFFF
    return state, (z ^ (z >> 31)) & 0xFFFFFFFFFFFFFFFF


def bootstrap_ci95(key: str, outcomes: List[bool], resamples: int = 2000) -> Tuple[float, float]:
    n = len(outcomes)
    if n == 0:
        return 0.0, 0.0
    state = 0x9E3779B97F4A7C15 ^ fnv1a_64(key.encode("utf-8"))
    rates: List[float] = []
    for _ in range(resamples):
        hits = 0
        for _ in range(n):
            state, draw = splitmix64(state)
            if outcomes[draw % n]:
                hits += 1
        rates.append(hits / n)
    rates.sort()
    return rates[50], rates[1949]


def summarize(key: str, cases: List[dict]) -> dict:
    n = len(cases)
    if n == 0:
        return {"total": 0}
    t1 = t3 = t5 = abst = absent = bt1 = cw = bl = th = tm = 0
    rr = brr = 0.0
    outcomes: List[bool] = []
    for c in cases:
        is_abs = c.get("cause_confidence") == "abstain"
        if is_abs:
            abst += 1
        r = c.get("cause_rank")
        hit1 = (not is_abs) and r == 1
        outcomes.append(hit1)
        if r is None:
            absent += 1
        elif not is_abs:
            if r == 1:
                t1 += 1
            if r <= 3:
                t3 += 1
            if r <= 5:
                t5 += 1
            rr += 1.0 / r
        br = c.get("blame_rank")
        if br is not None:
            if br == 1:
                bt1 += 1
            brr += 1.0 / br
        if hit1 and br != 1:
            cw += 1
        elif (not hit1) and br == 1:
            bl += 1
        elif hit1 and br == 1:
            th += 1
        else:
            tm += 1
    lo, hi = bootstrap_ci95(key, outcomes)
    return {
        "total": n,
        "top1": t1,
        "top3": t3,
        "top5": t5,
        "mrr": rr / n,
        "abstentions": abst,
        "absent": absent,
        "blame_top1": bt1,
        "blame_mrr": brr / n,
        "h2h": (cw, bl, th, tm),
        "ci95": (lo, hi),
    }


def load_cases(results_dir: Path) -> List[dict]:
    manifest_meta: Dict[str, dict] = {}
    for mf in sorted((REPO_ROOT / "benchmarks" / "security_manifests").glob("*.json")):
        if mf.stem == "index":
            continue
        for item in json.loads(mf.read_text(encoding="utf-8")):
            manifest_meta[item["id"]] = item

    all_cases: List[dict] = []
    for path in sorted(results_dir.glob("*.json")):
        if "baseline" in path.name or path.name == "manual_dszz_summary.json":
            continue
        data = json.loads(path.read_text(encoding="utf-8"))
        for c in data.get("cases", []):
            row = dict(c)
            row["_repo"] = path.stem
            meta = manifest_meta.get(c["id"], {})
            if not row.get("security_label"):
                row["security_label"] = meta.get("security_label")
            if not row.get("source"):
                row["source"] = meta.get("source", "developer_sha")
            all_cases.append(row)
    return all_cases


def print_block(title: str, cases: List[dict], show_repos: bool = False) -> None:
    print(f"\n=== {title} (n={len(cases)}) ===")
    slices = [
        ("all", cases),
        ("add_only", [c for c in cases if c.get("is_pure_addition")]),
        ("mixed", [c for c in cases if not c.get("is_pure_addition") and not c.get("is_delete_only")]),
        ("delete_only", [c for c in cases if not c.get("is_pure_addition") and c.get("is_delete_only")]),
        ("label:cve", [c for c in cases if c.get("security_label") == "cve"]),
        ("label:security_keyword", [c for c in cases if c.get("security_label") == "security_keyword"]),
    ]
    for name, items in slices:
        if not items:
            continue
        s = summarize(f"{title}:{name}", items)
        n = s["total"]
        pct = 100.0 * s["top1"] / n
        lo, hi = 100.0 * s["ci95"][0], 100.0 * s["ci95"][1]
        cw, bl, _, _ = s["h2h"]
        print(
            f"  {name:24s} n={n:3d}  T1={s['top1']:3d} ({pct:5.1f}% [{lo:4.1f},{hi:4.1f}])  "
            f"T3={s['top3']:3d}  T5={s['top5']:3d}  MRR={s['mrr']:.3f}  "
            f"blame={s['blame_top1']:3d} ({s['blame_mrr']:.3f})  "
            f"W/L={cw}/{bl}  absent={s['absent']:2d}  abstain={s['abstentions']:2d}"
        )
    if show_repos:
        print("  -- per-repo --")
        repos = sorted({c["_repo"] for c in cases})
        for repo in repos:
            items = [c for c in cases if c["_repo"] == repo]
            s = summarize(f"{title}:repo:{repo}", items)
            n = s["total"]
            print(
                f"    {repo:14s} n={n:3d}  T1={s['top1']:2d} ({100.0*s['top1']/n:5.1f}%)  "
                f"T3={s['top3']:2d}  T5={s['top5']:2d}  MRR={s['mrr']:.3f}  "
                f"blame={s['blame_top1']:2d}  absent={s['absent']:2d}"
            )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--results-dir", default=str(DEFAULT_RESULTS))
    parser.add_argument("--split", choices=["v1", "v2"], default="v2")
    parser.add_argument("--include-holdout", action="store_true")
    parser.add_argument("--per-repo", action="store_true")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()

    split_path = SPLITS_DIR / f"security_holdout_{args.split}.json"
    split = json.loads(split_path.read_text(encoding="utf-8"))
    tune_ids = set(split["tune_ids"])
    hold_ids = set(split["holdout_ids"])

    cases = load_cases(Path(args.results_dir))
    tune = [c for c in cases if c["id"] in tune_ids]
    hold = [c for c in cases if c["id"] in hold_ids]
    combined = [c for c in cases if c["id"] in tune_ids or c["id"] in hold_ids]

    if args.json:
        out = {
            "split": args.split,
            "tune": {
                "all": summarize("tune:all", tune),
                "add_only": summarize("tune:add_only", [c for c in tune if c.get("is_pure_addition")]),
                "label:cve": summarize("tune:cve", [c for c in tune if c.get("security_label") == "cve"]),
            },
        }
        if args.include_holdout:
            out["holdout"] = {
                "all": summarize("hold:all", hold),
                "add_only": summarize("hold:add_only", [c for c in hold if c.get("is_pure_addition")]),
                "label:cve": summarize("hold:cve", [c for c in hold if c.get("security_label") == "cve"]),
            }
            out["all"] = {
                "all": summarize("all:all", combined),
                "add_only": summarize("all:add_only", [c for c in combined if c.get("is_pure_addition")]),
                "label:cve": summarize("all:cve", [c for c in combined if c.get("security_label") == "cve"]),
            }
        print(json.dumps(out, indent=2))
        return 0

    print_block(f"{args.split} tune", tune, show_repos=args.per_repo)
    if args.include_holdout:
        print_block(f"{args.split} holdout", hold, show_repos=args.per_repo)
        print_block(f"{args.split} all", combined, show_repos=args.per_repo)
    else:
        print(f"\n[holdout sealed: {len(hold)} cases withheld; pass --include-holdout to unseal]")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
