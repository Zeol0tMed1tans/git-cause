#!/usr/bin/env python3
"""Evaluate git-cause on the external manual D-SZZ benchmark without vendoring data.

D-SZZ (`github.com/XSecLab-UTD/D-SZZ`) ships GPL-3.0 code with an unstated dataset
license, so this script downloads `data/dataset.zip` and target bare repositories
strictly into an untracked scratch directory and writes ONLY aggregate metrics to
`benchmarks/results/security/manual_dszz_summary.json` (no dataset rows stored).
"""

from __future__ import annotations

import argparse
import io
import json
import subprocess
import sys
import zipfile
from pathlib import Path
from typing import Dict, List, Tuple

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_OUT = REPO_ROOT / "benchmarks" / "results" / "security" / "manual_dszz_summary.json"
DEFAULT_BIN = REPO_ROOT / "target" / "release" / "git-cause"
DEFAULT_GH = "/Users/bicury/.gemini/config/plugins/github/skills/github/scripts/gh"


def run_cmd(args: List[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        args,
        text=True,
        encoding="utf-8",
        errors="replace",
        capture_output=True,
        check=check,
    )


def ensure_dataset_zip(ext_dir: Path, gh_bin: str) -> Path:
    zip_path = ext_dir / "dataset.zip"
    if zip_path.is_file() and zip_path.stat().st_size > 0:
        return zip_path
    proc = subprocess.run(
        ["curl", "-fsSL", "https://raw.githubusercontent.com/XSecLab-UTD/D-SZZ/main/data/dataset.zip", "-o", str(zip_path)],
        capture_output=True,
        check=False,
    )
    if proc.returncode == 0 and zip_path.is_file() and zip_path.stat().st_size > 0:
        return zip_path
    api_proc = subprocess.run(
        [gh_bin, "api", "repos/XSecLab-UTD/D-SZZ/contents/data/dataset.zip", "--jq", ".content"],
        capture_output=True,
        text=True,
        check=True,
    )
    import base64
    zip_path.write_bytes(base64.b64decode(api_proc.stdout))
    return zip_path


def ensure_bare_repo(dest: Path, slug: str, gh_bin: str) -> None:
    if dest.is_dir():
        return
    if Path(gh_bin).is_file():
        res = run_cmd([gh_bin, "repo", "clone", slug, str(dest), "--", "--bare", "--single-branch"], check=False)
        if res.returncode == 0:
            return
    run_cmd(["git", "clone", "--bare", "--single-branch", f"https://github.com/{slug}.git", str(dest)])


def resolve_valid_cases(git_dir: Path, rows: List[dict], repo_slug: str) -> Tuple[List[dict], int]:
    cases: List[dict] = []
    skipped = 0
    for row in rows:
        url = str(row.get("url", ""))
        if "/commit/" not in url:
            skipped += 1
            continue
        fix_sha = url.rsplit("/commit/", 1)[1].strip().lower()
        raw_causes = [str(c).strip().lower() for c in row.get("commit", []) if str(c).strip()]
        if not fix_sha or not raw_causes:
            skipped += 1
            continue
        fix_check = run_cmd(["git", f"--git-dir={git_dir}", "rev-list", "--parents", "-n", "1", fix_sha], check=False)
        if fix_check.returncode != 0 or not fix_check.stdout.strip():
            skipped += 1
            continue
        parts = fix_check.stdout.strip().split()
        if len(parts) != 2:
            skipped += 1
            continue
        full_fix, first_parent = parts[0], parts[1]
        valid_causes: List[str] = []
        for csha in raw_causes:
            rc = run_cmd(["git", f"--git-dir={git_dir}", "rev-parse", "--verify", "--quiet", f"{csha}^{{commit}}"], check=False)
            full_c = rc.stdout.strip().lower()
            if rc.returncode != 0 or len(full_c) != 40 or full_c == full_fix:
                continue
            anc = run_cmd(["git", f"--git-dir={git_dir}", "merge-base", "--is-ancestor", full_c, first_parent], check=False)
            if anc.returncode == 0 and full_c not in valid_causes:
                valid_causes.append(full_c)
        if not valid_causes:
            skipped += 1
            continue
        cases.append(
            {
                "id": f"dszz-{repo_slug}-{full_fix[:12]}",
                "fix_commit": full_fix,
                "expected_causes": valid_causes,
                "category": "manual_cve",
                "security_label": "cve",
                "source": "manual",
            }
        )
    return cases, skipped


def summarize_cases(cases: List[dict]) -> dict:
    n = len(cases)
    if n == 0:
        return {"total": 0}
    t1 = t3 = t5 = abst = absent = bt1 = bt3 = cw = bl = th = tm = 0
    rr = brr = 0.0
    for c in cases:
        is_abs = c.get("cause_confidence") == "abstain"
        if is_abs:
            abst += 1
        r = c.get("cause_rank")
        hit1 = (not is_abs) and r == 1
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
            if br <= 3:
                bt3 += 1
            brr += 1.0 / br
        if hit1 and br != 1:
            cw += 1
        elif (not hit1) and br == 1:
            bl += 1
        elif hit1 and br == 1:
            th += 1
        else:
            tm += 1
    return {
        "total": n,
        "top1_hits": t1,
        "top3_hits": t3,
        "top5_hits": t5,
        "mrr": round(rr / n, 6),
        "abstentions": abst,
        "absent_from_candidates": absent,
        "blame_top1_hits": bt1,
        "blame_top3_hits": bt3,
        "blame_mrr": round(brr / n, 6),
        "cause_wins": cw,
        "blame_wins": bl,
        "ties_hit": th,
        "ties_miss": tm,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", required=True, help="Directory holding sec-bench bare clones")
    parser.add_argument("--out", default=str(DEFAULT_OUT))
    parser.add_argument("--bin", default=str(DEFAULT_BIN))
    parser.add_argument("--gh", default=DEFAULT_GH)
    parser.add_argument("--jobs", type=int, default=8, help="Parallel per-case workers")
    args = parser.parse_args()

    work_dir = Path(args.work_dir)
    ext_dir = work_dir / "external_dszz"
    ext_dir.mkdir(parents=True, exist_ok=True)
    zip_path = ensure_dataset_zip(ext_dir, args.gh)

    ensure_bare_repo(ext_dir / "tcpdump.git", "the-tcpdump-group/tcpdump", args.gh)
    ensure_bare_repo(ext_dir / "vim.git", "vim/vim", args.gh)

    with zipfile.ZipFile(zip_path) as zf:
        tcpdump_raw = json.loads(zf.read("tcpdump.json"))
        vim_raw = json.loads(zf.read("vim.json"))
        nvdnew_raw = json.loads(zf.read("nvdnew.json"))
    openssl_raw = [r for r in nvdnew_raw if "openssl/openssl" in str(r.get("url", "")).lower()]

    targets = [
        ("tcpdump", ext_dir / "tcpdump.git", tcpdump_raw),
        ("vim", ext_dir / "vim.git", vim_raw),
        ("openssl", work_dir / "openssl.git", openssl_raw),
    ]

    per_repo: Dict[str, dict] = {}
    all_eval_cases: List[dict] = []
    total_elapsed_ms = 0
    for name, git_dir, rows in targets:
        if not git_dir.is_dir():
            print(f"[skip] {name}: missing {git_dir}", file=sys.stderr)
            continue
        cases, skipped = resolve_valid_cases(git_dir, rows, name)
        manifest_path = ext_dir / f"{name}_manifest.json"
        manifest_path.write_text(json.dumps(cases), encoding="utf-8")
        print(f"[dszz] {name:10s} raw={len(rows):3d} valid={len(cases):3d} skipped={skipped:2d}")
        if not cases:
            continue
        from concurrent.futures import ThreadPoolExecutor

        def eval_one(case_item: dict) -> Tuple[dict, int]:
            tmp_manifest = ext_dir / f"single_{case_item['id']}.json"
            tmp_manifest.write_text(json.dumps([case_item]), encoding="utf-8")
            try:
                proc = subprocess.run(
                    [args.bin, "bench", "--repo", str(git_dir), "--manifest", str(tmp_manifest), "--json"],
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    check=True,
                )
                rep = json.loads(proc.stdout)
                return rep["cases"][0], int(rep.get("total_elapsed_ms", 0))
            finally:
                tmp_manifest.unlink(missing_ok=True)

        eval_cases: List[dict] = []
        repo_elapsed = 0
        with ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
            for ce, ms in pool.map(eval_one, cases):
                eval_cases.append(ce)
                repo_elapsed += ms
        total_elapsed_ms += repo_elapsed
        all_eval_cases.extend(eval_cases)
        # Compute slice summary via the Rust evaluator's schema shape (plus blame_top3).
        per_repo[name] = {
            "raw_entries": len(rows),
            "skipped_entries": skipped,
            "elapsed_ms_sum": repo_elapsed,
            "all": summarize_cases(eval_cases),
            "add_only": summarize_cases([c for c in eval_cases if c.get("is_pure_addition")]),
            "mixed": summarize_cases([c for c in eval_cases if not c.get("is_pure_addition") and not c.get("is_delete_only")]),
            "delete_only": summarize_cases([c for c in eval_cases if not c.get("is_pure_addition") and c.get("is_delete_only")]),
        }

    summary = {
        "schema_version": 1,
        "dataset": "XSecLab-UTD/D-SZZ (external download, aggregate metrics only; no dataset rows committed)",
        "source_url": "https://github.com/XSecLab-UTD/D-SZZ",
        "license_note": "Repository code is GPL-3.0; dataset license unstated. Only aggregate metrics are stored here.",
        "total_elapsed_ms": total_elapsed_ms,
        "aggregate": {
            "all": summarize_cases(all_eval_cases),
            "add_only": summarize_cases([c for c in all_eval_cases if c.get("is_pure_addition")]),
            "mixed": summarize_cases([c for c in all_eval_cases if not c.get("is_pure_addition") and not c.get("is_delete_only")]),
            "delete_only": summarize_cases([c for c in all_eval_cases if not c.get("is_pure_addition") and c.get("is_delete_only")]),
        },
        "repos": per_repo,
    }
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(f"[dszz] aggregate: {summary['aggregate']['all']}")
    print(f"[dszz] add_only : {summary['aggregate']['add_only']}")
    print(f"[dszz] wrote {out_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
