#!/usr/bin/env python3
"""Deterministically mine developer-labeled causal commit cases from public OSS git repos.

Matches explicit developer citations of bug-introducing commits (e.g. `Fixes: <sha>`,
`introduced in <sha>`, `regressed by <sha>`, `regression from <sha>`) without human
cherry-picking, skipping merge commits, reverts, and generated-only changes.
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
]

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
}

DEFAULT_REPOS: List[Dict[str, object]] = [
    {
        "slug": "fish_shell",
        "url": "https://github.com/fish-shell/fish-shell.git",
        "language": "rust",
        "extensions": [".rs"],
    },
    {
        "slug": "aya",
        "url": "https://github.com/aya-rs/aya.git",
        "language": "rust",
        "extensions": [".rs"],
    },
    {
        "slug": "pytest",
        "url": "https://github.com/pytest-dev/pytest.git",
        "language": "python",
        "extensions": [".py"],
    },
    {
        "slug": "codemirror5",
        "url": "https://github.com/codemirror/codemirror5.git",
        "language": "javascript",
        "extensions": [".ts", ".tsx", ".js", ".mjs", ".cjs", ".jsx"],
    },
    {
        "slug": "express",
        "url": "https://github.com/expressjs/express.git",
        "language": "javascript",
        "extensions": [".ts", ".tsx", ".js", ".mjs", ".cjs", ".jsx"],
    },
    {
        "slug": "eslint",
        "url": "https://github.com/eslint/eslint.git",
        "language": "javascript",
        "extensions": [".ts", ".tsx", ".js", ".mjs", ".cjs", ".jsx"],
    },
    {
        "slug": "ebpf",
        "url": "https://github.com/cilium/ebpf.git",
        "language": "go",
        "extensions": [".go"],
    },
    {
        "slug": "fzf",
        "url": "https://github.com/junegunn/fzf.git",
        "language": "go",
        "extensions": [".go"],
    },
    {
        "slug": "fish_shell_cpp",
        "url": "https://github.com/fish-shell/fish-shell.git",
        "language": "cpp",
        "extensions": [".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx", ".ipp", ".h"],
    },
    {
        "slug": "fmt",
        "url": "https://github.com/fmtlib/fmt.git",
        "language": "cpp",
        "extensions": [".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx", ".ipp", ".h"],
    },
    {
        "slug": "nlohmann_json",
        "url": "https://github.com/nlohmann/json.git",
        "language": "cpp",
        "extensions": [".cpp", ".cc", ".cxx", ".hpp", ".hh", ".hxx", ".ipp", ".h"],
    },
    {
        "slug": "jgit",
        "url": "https://github.com/eclipse-jgit/jgit.git",
        "language": "java",
        "extensions": [".java"],
    },
    {
        "slug": "junit5",
        "url": "https://github.com/junit-team/junit5.git",
        "language": "java",
        "extensions": [".java"],
    },
    {
        "slug": "gitextensions",
        "url": "https://github.com/gitextensions/gitextensions.git",
        "language": "csharp",
        "extensions": [".cs"],
    },
]

GREP_ERE = (
    r"Fixes:[[:space:]]*[^[:space:]#0-9a-f]*(commit[[:space:]]+|https?://[^[:space:]]+/commit/)?[0-9a-f]{7,}"
    r"|(introduced|broken|regressed|caused)[[:space:]]+(in|by)[[:space:]]+(commit[[:space:]]+|https?://[^[:space:]]+/commit/)?[0-9a-f]{7,}"
    r"|regression[[:space:]]+(in|from)[[:space:]]+(commit[[:space:]]+|https?://[^[:space:]]+/commit/)?[0-9a-f]{7,}"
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


def resolve_commit(git_dir: Path, rev: str) -> Optional[str]:
    proc = run_git(git_dir, ["rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}"], check=False)
    if proc.returncode != 0:
        return None
    sha = proc.stdout.strip().lower()
    return sha if len(sha) == 40 else None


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

    cases: List[Dict[str, object]] = []
    for raw_record in proc.stdout.split(RECORD_SEP):
        if len(cases) >= max_per_repo:
            break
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
        first_parent = parents[0]
        full_msg = f"{subject}\n{body}"
        if subject.strip().lower().startswith('revert "'):
            continue
        if "this reverts commit" in full_msg.lower():
            continue

        expected_causes: List[str] = []
        matched_category: Optional[str] = None
        for cat, pat in PATTERNS:
            for match in pat.finditer(full_msg):
                token = match.group(1).lower()
                if not looks_like_commit_sha(token):
                    continue
                resolved = resolve_commit(git_dir, token)
                if resolved is None or resolved == fix_sha:
                    continue
                if resolved in expected_causes:
                    continue
                if not is_ancestor(git_dir, resolved, first_parent):
                    continue
                expected_causes.append(resolved)
                if matched_category is None:
                    matched_category = cat

        if not expected_causes:
            continue
        if not touched_target_source(git_dir, first_parent, fix_sha, extensions):
            continue

        cases.append(
            {
                "id": f"{slug}-{fix_sha[:12]}",
                "fix_commit": fix_sha,
                "expected_causes": expected_causes,
                "category": matched_category or "causal_sha",
                "description": subject.strip(),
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
        default=str(Path(__file__).resolve().parent / "manifests"),
        help="Output directory for JSON manifests and index.json",
    )
    parser.add_argument("--max-per-repo", type=int, default=25, help="Max cases mined per repo")
    parser.add_argument("--scan-limit", type=int, default=1500, help="Max matching commits inspected per repo")
    parser.add_argument(
        "--repos",
        nargs="*",
        help="Optional subset of repo slugs to mine",
    )
    parser.add_argument(
        "--extra",
        action="append",
        default=[],
        help="Additional repo spec as slug|url|language|ext1,ext2",
    )
    return parser.parse_args()


def load_repo_specs(args: argparse.Namespace) -> List[Dict[str, object]]:
    specs: List[Dict[str, object]] = list(DEFAULT_REPOS)
    for item in args.extra:
        parts = item.split("|", 3)
        if len(parts) != 4:
            raise ValueError(f"invalid --extra spec {item!r}, expected slug|url|language|ext1,ext2")
        slug, url, language, exts = parts
        ext_list = [e if e.startswith(".") else f".{e}" for e in exts.split(",") if e]
        specs.append({"slug": slug, "url": url, "language": language, "extensions": ext_list})
    if args.repos:
        wanted = set(args.repos)
        specs = [s for s in specs if s["slug"] in wanted]
    return specs


def main() -> int:
    args = parse_args()
    work_dir = Path(args.work_dir)
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    index_path = out_dir / "index.json"
    existing_index: Dict[str, Dict[str, object]] = {}
    if index_path.exists():
        loaded = json.loads(index_path.read_text(encoding="utf-8"))
        for entry in loaded:
            if isinstance(entry, dict) and isinstance(entry.get("slug"), str):
                existing_index[entry["slug"]] = entry

    specs = load_repo_specs(args)
    for spec in specs:
        slug = str(spec["slug"])
        url = str(spec["url"])
        language = str(spec["language"])
        extensions = [str(e) for e in spec["extensions"]]  # type: ignore[union-attr]
        git_dir = work_dir / f"{slug}.git"
        if not git_dir.is_dir():
            print(f"[skip] {slug}: missing bare repo {git_dir}", file=sys.stderr)
            continue
        meta, cases = mine_repo(
            git_dir=git_dir,
            slug=slug,
            url=url,
            language=language,
            extensions=extensions,
            max_per_repo=args.max_per_repo,
            scan_limit=args.scan_limit,
        )
        manifest_path = out_dir / f"{slug}.json"
        if cases:
            manifest_path.write_text(json.dumps(cases, indent=2) + "\n", encoding="utf-8")
        elif manifest_path.exists():
            manifest_path.unlink()
        existing_index[slug] = meta
        print(f"[mined] {slug:16s} lang={language:10s} head={str(meta['head'])[:12]} cases={len(cases)}")

    ordered = sorted(existing_index.values(), key=lambda e: (str(e["language"]), str(e["slug"])))
    index_path.write_text(json.dumps(ordered, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
