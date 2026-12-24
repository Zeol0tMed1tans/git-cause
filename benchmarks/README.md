# Public OSS `Fixes:` Benchmark

Uncherry-picked deterministic Stage 1 benchmark (no LLM adjudication, no repro execution, zero fix-message leakage) comparing `git-cause bench --fixes-only` against plain `git blame --porcelain` on real developer-labeled `Fixes:` trailers.

## Reproducibility

```sh
./benchmarks/run_public_bench.sh /tmp/git-cause-oss-bench 100
```

Pinned repository snapshots:

- **`axboe/liburing`** (`HEAD`: `eda5038da6ac58b02ec10307aa4edd8592de0b90`) — 263 commits containing `Fixes:`; newest 100 valid non-merge ancestor-verified cases evaluated (`benchmarks/results/liburing_fixes_100.json`).
- **`libbpf/libbpf`** (`HEAD`: `1b5fe836003adb2e5dc649ba600f70523c551d42`) — 433 commits containing `Fixes:`, most referencing upstream Linux kernel `bpf-next` SHAs that do not exist inside the mirrored `libbpf` repo; all 4 locally resolvable cases evaluated (`benchmarks/results/libbpf_fixes_100.json`).

## Results

### `axboe/liburing` (100 real `Fixes:` cases)

| Metric | `git-cause` (Stage 1 only) | Plain `git blame` | Delta |
|---|---:|---:|---:|
| **Top-1** | **77/100 (77.0%)** | 72/100 (72.0%) | +5.0 pts |
| **Top-3** | **86/100 (86.0%)** | 74/100 (74.0%) | +12.0 pts |
| **Top-5** | **87/100 (87.0%)** | 74/100 (74.0%) | +13.0 pts |
| **MRR** | **0.819** | 0.730 | +0.089 |
| **Pure-addition Top-1** (16 cases) | **10/16 (62.5%)** | 0/16 (0.0%) | +62.5 pts |
| **Abstentions** | 1 (`no_candidates`) | 16 (all pure additions) | -15 |
| **Selective Top-1 precision** | 77.8% (77/99) | 85.7% (72/84) | -7.9 pts |
| **Avg candidates** | 9.96 | 1.01 | — |
| **Runtime** | 61.6s total (616 ms/case) | — | — |

Head-to-head Top-1: **10 `git-cause` wins, 5 `plain git blame` wins, 67 tie-hits, 18 tie-misses**.

### `libbpf/libbpf` (4 locally resolvable `Fixes:` cases)

| Metric | `git-cause` (Stage 1 only) | Plain `git blame` |
|---|---:|---:|
| **Top-1 / Top-3 / Top-5** | 4/4 (100.0%) | 4/4 (100.0%) |
| **MRR** | 1.000 | 1.000 |
| **Runtime** | 1.3s total (332 ms/case) | — |

## Honest Caveats

- Both repositories are C libraries, so this benchmark exercises `tree-sitter-c`, pure-addition recovery, and symbol lineage; it does not by itself measure Rust/Python/TS/Go/C++/Java/C# accuracy on public repos.
- Plain `git blame` shows higher selective precision on `liburing` (85.7% vs. 77.8%) because it abstains on 100% of pure-addition fixes (16/16). `git-cause` answers those 16 cases with 10/16 (62.5%) Top-1 accuracy and puts the true cause in the Top-3 86% of the time (the exact candidate window handed to Stage 2 verification / Stage 3 LLM adjudication).
- Raw per-case outputs are committed under [`benchmarks/results/`](results/).
