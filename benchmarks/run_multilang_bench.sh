#!/usr/bin/env bash
set -euo pipefail

# Reproduces the multi-language public OSS developer-labeled causal benchmark
# across C, Rust, Python, JavaScript, Go, C++, Java, and C#.
# Usage: ./benchmarks/run_multilang_bench.sh [work_dir] [max_per_repo]

WORK_DIR="${1:-$(mktemp -d)}"
MAX_PER_REPO="${2:-25}"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN="$REPO_ROOT/target/release/git-cause"
MANIFEST_DIR="$SCRIPT_DIR/manifests"
OUT_DIR="$SCRIPT_DIR/results"

mkdir -p "$WORK_DIR" "$MANIFEST_DIR" "$OUT_DIR"

if [[ ! -x "$BIN" ]]; then
  echo "Building release binary..."
  cargo build --release --manifest-path "$REPO_ROOT/Cargo.toml"
fi

clone_if_missing() {
  local slug="$1"
  local url="$2"
  local dest="$WORK_DIR/$slug.git"
  if [[ ! -d "$dest" ]]; then
    git clone --bare --single-branch "$url" "$dest"
  fi
  echo "$slug HEAD: $(git --git-dir="$dest" rev-parse HEAD)"
}

clone_if_missing liburing https://github.com/axboe/liburing.git
clone_if_missing fish_shell https://github.com/fish-shell/fish-shell.git
clone_if_missing aya https://github.com/aya-rs/aya.git
clone_if_missing pytest https://github.com/pytest-dev/pytest.git
clone_if_missing codemirror5 https://github.com/codemirror/codemirror5.git
clone_if_missing express https://github.com/expressjs/express.git
clone_if_missing eslint https://github.com/eslint/eslint.git
clone_if_missing ebpf https://github.com/cilium/ebpf.git
clone_if_missing fzf https://github.com/junegunn/fzf.git
clone_if_missing fmt https://github.com/fmtlib/fmt.git
clone_if_missing nlohmann_json https://github.com/nlohmann/json.git
clone_if_missing jgit https://github.com/eclipse-jgit/jgit.git
clone_if_missing junit5 https://github.com/junit-team/junit5.git
clone_if_missing gitextensions https://github.com/gitextensions/gitextensions.git

ln -sfn "$WORK_DIR/fish_shell.git" "$WORK_DIR/fish_shell_cpp.git"

echo "=== Full liburing Fixes: corpus ==="
"$BIN" bench --repo "$WORK_DIR/liburing.git" --fixes-only --max-cases 300 --json \
  > "$OUT_DIR/liburing_fixes_all.json"

echo "=== Mining multi-language manifests ==="
python3 "$SCRIPT_DIR/mine_multilang_oss.py" \
  --work-dir "$WORK_DIR" \
  --out-dir "$MANIFEST_DIR" \
  --max-per-repo "$MAX_PER_REPO"

for slug in fish_shell aya pytest codemirror5 express eslint ebpf fzf fmt nlohmann_json jgit junit5 gitextensions fish_shell_cpp; do
  manifest="$MANIFEST_DIR/${slug}.json"
  if [[ -f "$manifest" ]]; then
    echo "=== Bench $slug ==="
    "$BIN" bench --repo "$WORK_DIR/${slug}.git" --manifest "$manifest" --json \
      > "$OUT_DIR/multilang_${slug}.json"
  fi
done

echo "Saved raw reports to $OUT_DIR"
