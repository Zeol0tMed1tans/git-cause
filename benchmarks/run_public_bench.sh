#!/usr/bin/env bash
set -euo pipefail

# Reproduces the public OSS `Fixes:` benchmark for git-cause vs. plain git blame.
# Usage: ./benchmarks/run_public_bench.sh [work_dir] [max_cases]

WORK_DIR="${1:-$(mktemp -d)}"
MAX_CASES="${2:-100}"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN="$REPO_ROOT/target/release/git-cause"
OUT_DIR="$SCRIPT_DIR/results"

mkdir -p "$WORK_DIR" "$OUT_DIR"

if [[ ! -x "$BIN" ]]; then
  echo "Building release binary..."
  cargo build --release --manifest-path "$REPO_ROOT/Cargo.toml"
fi

clone_or_update() {
  local name="$1"
  local url="$2"
  local dest="$WORK_DIR/$name.git"
  if [[ ! -d "$dest" ]]; then
    git clone --bare --single-branch "$url" "$dest"
  fi
  echo "$name HEAD: $(git --git-dir="$dest" rev-parse HEAD)"
}

clone_or_update liburing https://github.com/axboe/liburing.git
clone_or_update libbpf https://github.com/libbpf/libbpf.git

"$BIN" bench --repo "$WORK_DIR/liburing.git" --fixes-only --max-cases "$MAX_CASES" --json \
  > "$OUT_DIR/liburing_fixes_${MAX_CASES}.json"
"$BIN" bench --repo "$WORK_DIR/libbpf.git" --fixes-only --max-cases "$MAX_CASES" --json \
  > "$OUT_DIR/libbpf_fixes_${MAX_CASES}.json"

echo "Saved raw reports to $OUT_DIR"
