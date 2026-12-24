# Public OSS Causal Benchmarks

Uncherry-picked deterministic Stage 1 benchmarks (no LLM adjudication, no repro execution, zero fix-message leakage) comparing `git-cause` against plain `git blame --porcelain` across **358 real developer-labeled OSS cases** spanning **8 language families and 15 repositories**.

## Reproducibility

```sh
# 1. C Fixes: corpus (liburing + libbpf)
./benchmarks/run_public_bench.sh /tmp/git-cause-oss-bench 100

# 2. Full liburing corpus (209 cases) + multi-language OSS suite (145 non-C cases)
./benchmarks/run_multilang_bench.sh /tmp/git-cause-oss-bench 25
```

- [`benchmarks/mine_multilang_oss.py`](mine_multilang_oss.py) deterministically mines up to 25 newest non-merge, non-revert developer-labeled cases per repository citing commit SHAs (`Fixes: <sha>`, `introduced/broken/regressed/caused in/by <sha>`, `regression in/from <sha>`), verified to resolve as ancestors of `<fix>^1` and touch non-generated source files matching the target language extension.
- Pinned repository snapshots and case counts are recorded in [`benchmarks/manifests/index.json`](manifests/index.json), with per-repo manifests under [`benchmarks/manifests/`](manifests/) and raw per-case JSON reports under [`benchmarks/results/`](results/).

## Aggregate Summary (358 Real OSS Cases, Stage 1 Only)

| Slice | Cases | `git-cause` Top-1 | Plain Blame Top-1 | `git-cause` Top-3 | Plain Blame Top-3 | `git-cause` Top-5 | Plain Blame Top-5 | `git-cause` MRR | Plain Blame MRR | Pure-Add Top-1 | H2H (W / L / TH / TM) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **All languages** | **358** | **244 (68.2%)** | 229 (64.0%) | **286 (79.9%)** | 246 (68.7%) | **298 (83.2%)** | 250 (69.8%) | **0.748** | 0.665 | **24/40 (60.0%)** vs 1/40 | 38 / 23 / 206 / 91 |
| **Non-C subtotal** (7 languages) | **145** | **84 (57.9%)** | 79 (54.5%) | **104 (71.7%)** | 90 (62.1%) | **112 (77.2%)** | 94 (64.8%) | **0.658** | 0.587 | **7/12 (58.3%)** vs 0/12 | 17 / 12 / 67 / 49 |
| **Full `liburing` (C)** | **209** | **156 (74.6%)** | 146 (69.9%) | **178 (85.2%)** | 152 (72.7%) | **182 (87.1%)** | 152 (72.7%) | **0.805** | 0.713 | **17/28 (60.7%)** vs 1/28 | 21 / 11 / 135 / 42 |

Delta across all 358 cases: **+4.2 pts Top-1**, **+11.2 pts Top-3**, **+13.4 pts Top-5**, **+0.083 MRR**, **+57.5 pts pure-addition Top-1**, and **6 abstentions vs. 40** (`liburing`: 2 `no_candidates`, 1 `no_substantive_diff`; `jgit`: 2 `no_candidates`, 1 `no_substantive_diff`). Total Stage 1 runtime across all 358 cases: **807.5 s** (114.2 s for `liburing`, 692.0 s for the 145 non-C cases, 1.3 s for `libbpf`).

## Full `axboe/liburing` Corpus (209 Real `Fixes:` Cases)

Pinned `HEAD`: `eda5038da6ac58b02ec10307aa4edd8592de0b90` (`benchmarks/results/liburing_fixes_all.json`).

| Metric | `git-cause` (Stage 1 only) | Plain `git blame` | Delta |
|---|---:|---:|---:|
| **Top-1** | **156/209 (74.6%)** | 146/209 (69.9%) | +4.8 pts |
| **Top-3** | **178/209 (85.2%)** | 152/209 (72.7%) | +12.4 pts |
| **Top-5** | **182/209 (87.1%)** | 152/209 (72.7%) | +14.4 pts |
| **MRR** | **0.805** | 0.713 | +0.092 |
| **Pure-addition Top-1** (28 cases) | **17/28 (60.7%)** | 1/28 (3.6%) | +57.1 pts |
| **Abstentions** | 3 (`no_candidates`: 2, `no_substantive_diff`: 1) | 28 | -25 |
| **Selective Top-1 precision** | 75.7% | 80.7% | -5.0 pts |
| **Avg candidates** | 9.57 | 1.09 | — |
| **Runtime** | 114.2s total (546 ms/case) | — | — |

The earlier 100-case `liburing` snapshot (`benchmarks/results/liburing_fixes_100.json`) is retained for regression continuity (**77/100 Top-1, 86/100 Top-3, 87/100 Top-5, MRR 0.819, pure-add 10/16** vs. plain blame **72/100, 74/100, 74/100, MRR 0.730, pure-add 0/16**). On `libbpf/libbpf` (`HEAD`: `1b5fe836003adb2e5dc649ba600f70523c551d42`, `benchmarks/results/libbpf_fixes_100.json`), most `Fixes:` trailers cite upstream Linux kernel `bpf-next` SHAs absent from the mirror; all 4 locally resolvable cases hit **4/4 (100.0%)** for both methods.

## Per-Language Breakdown

| Language | Cases | Repos | `git-cause` Top-1 / Top-3 / Top-5 | Plain Blame Top-1 / Top-3 / Top-5 | `git-cause` MRR | Plain Blame MRR | Pure-Add Top-1 | Abstain (cause / blame) | H2H (W / L / TH / TM) |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| **C (`liburing`)** | 209 | `axboe/liburing` | **156 / 178 / 182** (74.6% / 85.2% / 87.1%) | 146 / 152 / 152 (69.9% / 72.7% / 72.7%) | **0.805** | 0.713 | **17/28** vs 1/28 | 3 / 28 | 21 / 11 / 135 / 42 |
| **C (`libbpf`)** | 4 | `libbpf/libbpf` | 4 / 4 / 4 (100.0%) | 4 / 4 / 4 (100.0%) | 1.000 | 1.000 | 0/0 | 0 / 0 | 0 / 0 / 4 / 0 |
| **Rust** | 28 | `fish_shell` (25), `aya` (3) | 10 / **16 / 17** (35.7% / 57.1% / 60.7%) | **11** / 14 / 15 (39.3% / 50.0% / 53.6%) | **0.477** | 0.448 | **1/1** vs 0/1 | 0 / 1 | 2 / 3 / 8 / 15 |
| **Python** | 13 | `pytest` (13) | **7 / 10 / 11** (53.8% / 76.9% / 84.6%) | 6 / 6 / 6 (46.2% / 46.2% / 46.2%) | **0.644** | 0.462 | **1/2** vs 0/2 | 0 / 1 | 2 / 1 / 5 / 5 |
| **JavaScript** | 17 | `codemirror5` (14), `express` (2), `eslint` (1) | **10 / 13 / 15** (58.8% / 76.5% / 88.2%) | 8 / 10 / 10 (47.1% / 58.8% / 58.8%) | **0.686** | 0.520 | 0/0 | 0 / 0 | 3 / 1 / 7 / 6 |
| **Go** | 6 | `ebpf` (3), `fzf` (3) | 5 / 5 / 5 (83.3%) | 5 / **6 / 6** (83.3% / 100.0% / 100.0%) | 0.857 | **0.917** | 0/0 | 0 / 0 | 0 / 0 / 5 / 1 |
| **C++** | 30 | `fish_shell_cpp` (25), `fmt` (3), `nlohmann_json` (2) | **22 / 26 / 27** (73.3% / 86.7% / 90.0%) | 20 / 22 / 23 (66.7% / 73.3% / 76.7%) | **0.796** | 0.708 | **1/3** vs 0/3 | 0 / 3 | 3 / 1 / 19 / 7 |
| **Java** | 26 | `jgit` (25), `junit5` (1) | **17 / 19 / 20** (65.4% / 73.1% / 76.9%) | 16 / 18 / 18 (61.5% / 69.2% / 69.2%) | **0.700** | 0.654 | **3/3** vs 0/3 | 3 / 4 | 5 / 4 / 12 / 5 |
| **C#** | 25 | `gitextensions` (25) | 13 / **15 / 17** (52.0% / 60.0% / 68.0%) | 13 / 14 / 16 (52.0% / 56.0% / 64.0%) | **0.595** | 0.558 | **1/3** vs 0/3 | 0 / 3 | 2 / 2 / 11 / 10 |

## Per-Repository Breakdown (Non-C)

| Repo | Language | Cases | `git-cause` T1 / T3 / T5 | Plain Blame T1 / T3 / T5 | `git-cause` MRR | Plain Blame MRR | Pure-Add | Time |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `aya-rs/aya` | Rust | 3 | 2 / 2 / 2 | 0 / 0 / 1 | 0.667 | 0.067 | 1/1 vs 0/1 | 6.4s |
| `fish-shell/fish-shell` | Rust | 25 | 8 / 14 / 15 | 11 / 14 / 14 | 0.454 | 0.493 | 0/0 | 145.5s |
| `pytest-dev/pytest` | Python | 13 | 7 / 10 / 11 | 6 / 6 / 6 | 0.644 | 0.462 | 1/2 vs 0/2 | 55.5s |
| `codemirror/codemirror5` | JavaScript | 14 | 9 / 10 / 12 | 7 / 9 / 9 | 0.714 | 0.560 | 0/0 | 40.0s |
| `expressjs/express` | JavaScript | 2 | 1 / 2 / 2 | 1 / 1 / 1 | 0.667 | 0.500 | 0/0 | 2.1s |
| `eslint/eslint` | JavaScript | 1 | 0 / 1 / 1 | 0 / 0 / 0 | 0.333 | 0.000 | 0/0 | 2.2s |
| `cilium/ebpf` | Go | 3 | 3 / 3 / 3 | 3 / 3 / 3 | 1.000 | 1.000 | 0/0 | 3.2s |
| `junegunn/fzf` | Go | 3 | 2 / 2 / 2 | 2 / 3 / 3 | 0.714 | 0.833 | 0/0 | 10.4s |
| `fish-shell/fish-shell` (C++ era) | C++ | 25 | 20 / 22 / 22 | 18 / 19 / 19 | 0.833 | 0.740 | 1/3 vs 0/3 | 94.0s |
| `fmtlib/fmt` | C++ | 3 | 1 / 2 / 3 | 1 / 1 / 2 | 0.511 | 0.417 | 0/0 | 56.7s |
| `nlohmann/json` | C++ | 2 | 1 / 2 / 2 | 1 / 2 / 2 | 0.750 | 0.750 | 0/0 | 10.5s |
| `eclipse-jgit/jgit` | Java | 25 | 16 / 18 / 19 | 15 / 17 / 17 | 0.688 | 0.640 | 3/3 vs 0/3 | 59.4s |
| `junit-team/junit5` | Java | 1 | 1 / 1 / 1 | 1 / 1 / 1 | 1.000 | 1.000 | 0/0 | 0.6s |
| `gitextensions/gitextensions` | C# | 25 | 13 / 15 / 17 | 13 / 14 / 16 | 0.595 | 0.558 | 1/3 vs 0/3 | 205.5s |

## Honest Caveats

- **Selection bias toward SHA-citing repositories**: Most GitHub repositories squash-merge PRs and link `#PR` numbers rather than commit SHAs (`tokio`, `vite`, `rollup`, `prettier`, `gson`, `checkstyle`, `Newtonsoft.Json`, and `Polly` yielded 0 developer-labeled SHA-citing fixes under our deterministic miner). Results measure repos with git-native linear commit-SHA citations, not squash-only histories.
- **Rust (`fish_shell`) and Go (`n=6`) regressions**: On `fish_shell` (Rust, n=25), plain `git blame` beat `git-cause` at Top-1 (**11/25 vs. 8/25**, MRR 0.493 vs. 0.454, 0 wins / 3 losses for `git-cause`), while `git-cause` led at Top-5 (15 vs. 14) and on overall Rust MRR (0.477 vs. 0.448) via `aya` (2/3 vs. 0/3). On Go (n=6), Top-1 tied at 5/6 while plain `git blame` reached 6/6 at Top-3 (MRR 0.917 vs. 0.857).
- **TypeScript organic coverage**: Major TypeScript repositories we probed (`vite`, `rollup`, `prettier`) primarily cite `#PR` numbers rather than commit SHAs. TypeScript/TSX shares the JS/TS tree-sitter engine with JavaScript (`codemirror5`, `express`, `eslint`) and is covered in the synthetic integration suite (`scenario_09`).
- **Selective precision vs. abstention**: Plain `git blame` shows higher selective precision on `liburing` (80.7% vs. 75.7%) because it abstains on 27 of 28 pure-addition fixes (the 1 hit, `b9cbcd50327b`, deleted lines in `test/helpers.h` while the production edit in `src/setup.c` was pure-addition; the 28th blame abstention, `ad45ed1d6783`, only added a new test script and both tools abstained). `git-cause` recovers **24/40 (60.0%)** pure-addition fixes at Top-1 overall and places the true cause in Top-3 **79.9%** of the time (Top-5 **83.2%**)—the candidate window handed to Stage 2 worktree verification and Stage 3 LLM adjudication.
- Raw per-case outputs are committed under [`benchmarks/results/`](results/).
