#!/usr/bin/env bash
set -euo pipefail

# Reproduces the security-labeled causal benchmark: developer-labeled bug-introducing
# commits for security fixes (CVE-tagged or memory-safety / injection / auth keyword)
# in six security-critical C projects, with a frozen 60/40 Tune/Holdout split.
#
# Usage: ./benchmarks/run_security_bench.sh [work_dir] [max_per_repo]

WORK_DIR="${1:-/tmp/git-cause-sec-bench}"
MAX_PER_REPO="${2:-80}"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN="$REPO_ROOT/target/release/git-cause"
OUT_DIR="${SECURITY_BENCH_OUT:-$SCRIPT_DIR/results/security}"

mkdir -p "$WORK_DIR" "$OUT_DIR"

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

clone_if_missing curl https://github.com/curl/curl.git
clone_if_missing openssl https://github.com/openssl/openssl.git
clone_if_missing libxml2 https://gitlab.gnome.org/GNOME/libxml2.git
clone_if_missing git https://github.com/git/git.git
clone_if_missing systemd https://github.com/systemd/systemd.git
clone_if_missing qemu https://github.com/qemu/qemu.git

echo "=== Mining security manifests ==="
python3 "$SCRIPT_DIR/mine_security_oss.py" \
  --work-dir "$WORK_DIR" \
  --max-per-repo "$MAX_PER_REPO"

echo "=== Running deterministic benchmark per repo ==="
for slug in curl openssl libxml2 git systemd qemu; do
  manifest="$SCRIPT_DIR/security_manifests/$slug.json"
  [[ -f "$manifest" ]] || continue
  "$BIN" bench --repo "$WORK_DIR/$slug.git" --manifest "$manifest" --json \
    > "$OUT_DIR/$slug.json"
done

echo "Results written to $OUT_DIR"
