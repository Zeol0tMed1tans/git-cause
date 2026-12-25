#!/usr/bin/env python3
"""Mine developer-labeled *security* causal commit cases from public OSS git repos.

A case is kept when a fix commit (a) explicitly cites the bug-introducing commit by SHA
(`Fixes: <sha>`, `introduced/broken/regressed/caused in/by <sha>`, `regression in/from <sha>`,
`bug introduced in <sha>`, ...) and (b) its message marks the fix as security-relevant
(`CVE-YYYY-NNNN`, overflow, use-after-free, out-of-bounds, injection, ...).

Labels come from the developer's citation only; no human cherry-picking. Merge commits,
reverts, and changes that touch no primary source file of the target language are skipped.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Dict, List, Optional, Tuple

RECORD_SEP = "\x1e"
FIELD_SEP = "\x00"

PATTERNS: List[Tuple[str, re.Pattern[str]]] = [
    (
        "fixes_trailer",
        re.compile(
            r"^[ \t]*Fixes:[ \t]*[^#\s0-9a-f]*(?:commit[ \t]+|https?://\S+/commit/)?([0-9a-f]{7,40})\b",
            re.IGNORECASE | re.MULTILINE,
        ),
    ),
    (
        "introduced_by_sha",
        re.compile(
            r"\b(?:introduced|broken|regressed|caused)[ \t]+(?:in|by)[ \t]+"
            r"(?:commit[ \t]+|https?://\S+/commit/)?([0-9a-f]{7,40})\b",
            re.IGNORECASE,
        ),
    ),
    (
        "regression_from_sha",
        re.compile(
            r"\bregression[ \t]+(?:in|from)[ \t]+"
            r"(?:commit[ \t]+|https?://\S+/commit/)?([0-9a-f]{7,40})\b",
            re.IGNORECASE,
        ),
    ),
    (
        "bug_introduced",
        re.compile(
            r"\bbug\b[ \t]+(?:introduced|added)[ \t]+(?:in|by)[ \t]+"
            r"(?:commit[ \t]+|https?://\S+/commit/)?([0-9a-f]{7,40})\b",
            re.IGNORECASE,
        ),
    ),
    (
        "introduced_since",
        re.compile(
            r"\bintroduced[ \t]+(?:since|with|through)[ \t]+"
            r"(?:commit[ \t]+|https?://\S+/commit/)?([0-9a-f]{7,40})\b",
            re.IGNORECASE,
        ),
    ),
    (
        "regression_since",
        re.compile(
            r"\bregression[ \t]+(?:since|introduced)[ \t]+"
            r"(?:commit[ \t]+|https?://\S+/commit/)?([0-9a-f]{7,40})\b",
            re.IGNORECASE,
        ),
    ),
]

CVE_RE = re.compile(r"\bCVE-\d{4}-\d{4,}\b", re.IGNORECASE)
SECURITY_RE = re.compile(
    r"\b("
    r"security|vulnerab\w*|overflow\w*|underflow\w*|use[- ]after[- ]free|out[- ]of[- ]bounds|"
    r"buffer overrun|heap[- ]buffer|stack[- ]buffer|double[- ]free|injection|XSS|CSRF|SSRF|"
    r"sanitiz\w*|malicious|exploit\w*|traversal|disclosure|spoof\w*|privilege|"
    r"denial[- ]of[- ]service|null[- ]deref\w*|uninitialized|TOCTOU|bypass\w*|forgery|"
    r"memory corruption|integer (?:over|under)flow|race condition|side[- ]channel"
    r")\b",
    re.IGNORECASE,
)

GENERATED_DIRS = {
    "dist",
    "build",
    "vendor",
    "node_modules",
    "target",
    "out",
    "bin",
    "obj",
    "third_party",
    "test",
    "tests",
}

DEFAULT_REPOS: List[Dict[str, object]] = [
    {
        "slug": "curl",
        "url": "https://github.com/curl/curl.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "openssl",
        "url": "https://github.com/openssl/openssl.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "libxml2",
        "url": "https://gitlab.gnome.org/GNOME/libxml2.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "git",
        "url": "https://github.com/git/git.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "systemd",
        "url": "https://github.com/systemd/systemd.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "qemu",
        "url": "https://github.com/qemu/qemu.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "dpdk",
        "url": "https://github.com/DPDK/dpdk.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "xen",
        "url": "https://github.com/xen-project/xen.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "ovs",
        "url": "https://github.com/openvswitch/ovs.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "mbedtls",
        "url": "https://github.com/Mbed-TLS/mbedtls.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "libarchive",
        "url": "https://github.com/libarchive/libarchive.git",
        "language": "c",
        "extensions": [".c", ".h"],
    },
    {
        "slug": "rustls",
        "url": "https://github.com/rustls/rustls.git",
        "language": "rust",
        "extensions": [".rs"],
    },
]

GREP_ERE = (
    r"Fixes:[[:space:]]*[^[:space:]#0-9a-f]*(commit[[:space:]]+|https?://[^[:space:]]+/commit/)?[0-9a-f]{7,}"
    r"|(introduced|broken|regressed|caused)[[:space:]]+(in|by|since|with|through)[[:space:]]+"
    r"(commit[[:space:]]+|https?://[^[:space:]]+/commit/)?[0-9a-f]{7,}"
    r"|regression[[:space:]]+(in|from|since|introduced)[[:space:]]+"
    r"(commit[[:space:]]+|https?://[^[:space:]]+/commit/)?[0-9a-f]{7,}"
)


def run_git(git_dir: Path, args: List[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", f"--git-dir={git_dir}", "-c", "core.quotePath=false", *args],
        text=True,
        encoding="utf-8",
        errors="replace",
        capture_output=True,
        check=check,
    )


def looks_like_commit_sha(token: str) -> bool:
    lower = token.lower()
    if len(lower) >= 10:
        return True
    has_digit = any(ch.isdigit() for ch in lower)
    has_alpha = any("a" <= ch <= "f" for ch in lower)
    return has_digit and has_alpha


def is_primary_target_path(rel_path: str, extensions: List[str]) -> bool:
    parts = Path(rel_path).parts
    if any(part.lower() in GENERATED_DIRS for part in parts[:-1]):
        return False
    lower = rel_path.lower()
    return any(lower.endswith(ext) for ext in extensions)


def resolve_commits(git_dir: Path, tokens: List[str]) -> Dict[str, str]:
    """Resolves every distinct token via batched `git cat-file --batch-check`."""
    unique = sorted(set(tokens))
    if not unique:
        return {}
    payload = "".join(f"{token}^{{commit}}\n" for token in unique)
    proc = subprocess.run(
        ["git", f"--git-dir={git_dir}", "cat-file", "--batch-check"],
        input=payload,
        text=True,
        encoding="utf-8",
        errors="replace",
        capture_output=True,
        check=False,
    )
    resolved: Dict[str, str] = {}
    if proc.returncode == 0:
        for token, line in zip(unique, proc.stdout.splitlines()):
            parts = line.split()
            if len(parts) >= 2 and parts[1] == "commit" and len(parts[0]) == 40:
                resolved[token] = parts[0].lower()
    return resolved


def is_ancestor(git_dir: Path, anc: str, desc: str) -> bool:
    proc = run_git(git_dir, ["merge-base", "--is-ancestor", anc, desc], check=False)
    return proc.returncode == 0


def touched_target_source(git_dir: Path, parent: str, commit: str, extensions: List[str]) -> bool:
    proc = run_git(
        git_dir,
        ["diff-tree", "--no-commit-id", "--name-only", "-r", "-M", parent, commit],
        check=False,
    )
    if proc.returncode != 0:
        return False
    return any(
        is_primary_target_path(line.strip(), extensions)
        for line in proc.stdout.splitlines()
        if line.strip()
    )


def mine_repo(
    git_dir: Path,
    slug: str,
    url: str,
    language: str,
    extensions: List[str],
    max_per_repo: int,
    scan_limit: int,
    security_only: bool,
) -> Tuple[Dict[str, object], List[Dict[str, object]]]:
    head_sha = run_git(git_dir, ["rev-parse", "HEAD"]).stdout.strip()
    fmt = "%x1e%H%x00%P%x00%s%x00%b"
    proc = run_git(
        git_dir,
        [
            "log",
            "--no-merges",
            "-n",
            str(scan_limit),
            "-E",
            "--regexp-ignore-case",
            f"--grep={GREP_ERE}",
            f"--format={fmt}",
        ],
    )

    records: List[Tuple[str, str, str, str]] = []
    tokens: List[str] = []
    for raw_record in proc.stdout.split(RECORD_SEP):
        cleaned = raw_record.rstrip("\n")
        if not cleaned.strip():
            continue
        fields = cleaned.split(FIELD_SEP, 3)
        if len(fields) < 4:
            continue
        fix_sha, parents_raw, subject, body = fields
        fix_sha = fix_sha.strip().lower()
        parents = [p.strip().lower() for p in parents_raw.split() if p.strip()]
        if len(parents) != 1:
            continue
        full_msg = f"{subject}\n{body}"
        if subject.strip().lower().startswith('revert "'):
            continue
        if "this reverts commit" in full_msg.lower():
            continue
        if security_only and not (CVE_RE.search(full_msg) or SECURITY_RE.search(full_msg)):
            continue
        records.append((fix_sha, parents[0], subject, body))
        for _, pat in PATTERNS:
            for match in pat.finditer(full_msg):
                token = match.group(1).lower()
                if looks_like_commit_sha(token):
                    tokens.append(token)

    resolved = resolve_commits(git_dir, tokens)

    cases: List[Dict[str, object]] = []
    for fix_sha, first_parent, subject, body in records:
        if len(cases) >= max_per_repo:
            break
        full_msg = f"{subject}\n{body}"
        expected_causes: List[str] = []
        matched_category: Optional[str] = None
        for cat, pat in PATTERNS:
            for match in pat.finditer(full_msg):
                token = match.group(1).lower()
                if not looks_like_commit_sha(token):
                    continue
                sha = resolved.get(token)
                if sha is None or sha == fix_sha or sha in expected_causes:
                    continue
                if not is_ancestor(git_dir, sha, first_parent):
                    continue
                expected_causes.append(sha)
                if matched_category is None:
                    matched_category = cat
        if not expected_causes:
            continue
        if not touched_target_source(git_dir, first_parent, fix_sha, extensions):
            continue
        cves = sorted({m.upper() for m in CVE_RE.findall(full_msg)})
        cases.append(
            {
                "id": f"{slug}-{fix_sha[:12]}",
                "fix_commit": fix_sha,
                "expected_causes": expected_causes,
                "category": matched_category or "causal_sha",
                "description": subject.strip(),
                "security_label": "cve" if cves else "security_keyword",
                "source": "developer_sha",
                "cves": cves,
            }
        )

    meta: Dict[str, object] = {
        "slug": slug,
        "url": url,
        "language": language,
        "extensions": extensions,
        "head": head_sha,
        "cases": len(cases),
    }
    return meta, cases


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", required=True, help="Directory containing <slug>.git bare repos")
    parser.add_argument(
        "--out-dir",
        default=str(Path(__file__).resolve().parent / "security_manifests"),
        help="Output directory for JSON manifests and index.json",
    )
    parser.add_argument("--max-per-repo", type=int, default=60, help="Max cases mined per repo")
    parser.add_argument("--scan-limit", type=int, default=6000, help="Max matching commits inspected per repo")
    parser.add_argument("--repos", nargs="*", help="Optional subset of repo slugs to mine")
    parser.add_argument(
        "--all-causal",
        action="store_true",
        help="Keep every developer-labeled causal case instead of security-labeled ones only",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    work_dir = Path(args.work_dir)
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    specs = list(DEFAULT_REPOS)
    if args.repos:
        wanted = set(args.repos)
        specs = [s for s in specs if s["slug"] in wanted]

    index_path = out_dir / "index.json"
    existing_by_slug: Dict[str, Dict[str, object]] = {}
    if args.repos and index_path.exists():
        for entry in json.loads(index_path.read_text(encoding="utf-8")):
            if isinstance(entry, dict) and "slug" in entry:
                existing_by_slug[str(entry["slug"])] = entry

    index: List[Dict[str, object]] = []
    for spec in specs:
        slug = str(spec["slug"])
        git_dir = work_dir / f"{slug}.git"
        if not git_dir.is_dir():
            print(f"[skip] {slug}: missing bare repo {git_dir}", file=sys.stderr)
            continue
        meta, cases = mine_repo(
            git_dir=git_dir,
            slug=slug,
            url=str(spec["url"]),
            language=str(spec["language"]),
            extensions=[str(e) for e in spec["extensions"]],  # type: ignore[union-attr]
            max_per_repo=args.max_per_repo,
            scan_limit=args.scan_limit,
            security_only=not args.all_causal,
        )
        manifest_path = out_dir / f"{slug}.json"
        if cases:
            manifest_path.write_text(json.dumps(cases, indent=2) + "\n", encoding="utf-8")
        elif manifest_path.exists():
            manifest_path.unlink()
        index.append(meta)
        cve_cases = sum(1 for c in cases if c.get("security_label") == "cve")
        print(
            f"[mined] {slug:10s} head={str(meta['head'])[:12]} cases={len(cases):3d} cve={cve_cases:3d}"
        )

    if args.repos and existing_by_slug:
        for meta in index:
            existing_by_slug[str(meta["slug"])] = meta
        ordered_slugs = [str(s["slug"]) for s in DEFAULT_REPOS if str(s["slug"]) in existing_by_slug]
        index = [existing_by_slug[s] for s in ordered_slugs]

    index_path.write_text(json.dumps(index, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
