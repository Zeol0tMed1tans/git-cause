# Public OSS Causal Benchmarks

Uncherry-picked deterministic Stage 1 benchmarks (no LLM adjudication, no repro execution, zero fix-message leakage) comparing `git-cause` against plain `git blame --porcelain` across **359 real developer-labeled OSS cases** spanning **8 language families and 15 repositories**, plus zero-leakage **Stage 3 LLM adjudication lift** measurements on stratified and contested subsets.

## Reproducibility

```sh
# 1. C Fixes: corpus (liburing + libbpf)
./benchmarks/run_public_bench.sh /tmp/git-cause-oss-bench 100

# 2. Full liburing corpus (209 cases) + multi-language OSS suite (145 non-C cases)
./benchmarks/run_multilang_bench.sh /tmp/git-cause-oss-bench 25
```

- [`benchmarks/mine_multilang_oss.py`](mine_multilang_oss.py) deterministically mines up to 25 newest non-merge, non-revert developer-labeled cases per repository citing commit SHAs (`Fixes: <sha>`, `introduced/broken/regressed/caused in/by <sha>`, `regression in/from <sha>`), verified to resolve as ancestors of `<fix>^1` and touch non-generated source files matching the target language extension.
- Pinned repository snapshots and case counts are recorded in [`benchmarks/manifests/index.json`](manifests/index.json), with per-repo manifests under [`benchmarks/manifests/`](manifests/) and raw per-case JSON reports under [`benchmarks/results/`](results/).

## Aggregate Summary (359 Real OSS Cases, Stage 1 Only)

| Slice | Cases | `git-cause` Top-1 | Plain Blame Top-1 | `git-cause` Top-3 | Plain Blame Top-3 | `git-cause` Top-5 | Plain Blame Top-5 | `git-cause` MRR | Plain Blame MRR | Pure-Add Top-1 | H2H (W / L / TH / TM) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **All languages** | **359** | **251 (69.9%)** | 229 (63.8%) | **295 (82.2%)** | 246 (68.5%) | **301 (83.8%)** | 250 (69.6%) | **0.764** | 0.663 | **24/40 (60.0%)** vs 1/40 | 37 / 15 / 214 / 93 |
| **Non-C subtotal** (7 languages) | **145** | **85 (58.6%)** | 79 (54.5%) | **107 (73.8%)** | 90 (62.1%) | **111 (76.6%)** | 94 (64.8%) | **0.669** | 0.587 | **8/12 (66.7%)** vs 0/12 | 16 / 10 / 69 / 50 |
| **Full `liburing` (C)** | **209** | **162 (77.5%)** | 146 (69.9%) | **183 (87.6%)** | 152 (72.7%) | **185 (88.5%)** | 152 (72.7%) | **0.827** | 0.713 | **16/28 (57.1%)** vs 1/28 | 21 / 5 / 141 / 42 |

Delta across all 359 cases: **+6.1 pts Top-1**, **+13.6 pts Top-3**, **+14.2 pts Top-5**, **+0.101 MRR**, **+57.5 pts pure-addition Top-1**, and **2 abstentions vs. 40** (both `no_substantive_diff`, zero `no_candidates` abstentions). Stage 5 AST memoization, single-subprocess `cat-file blob`, `diff.renameLimit=64`, and bounded container/pickaxe queries cut total Stage 1 runtime across all 359 cases from **807.5 s → 539.3 s (−33.2%)** (83.0 s for `liburing`, 455.0 s for the 145 non-C cases, 1.4 s for `libbpf`; `fmt` dropped 56.7 s → 24.9 s and `gitextensions` dropped 205.5 s → 127.5 s).

Compared against the pre-Stage-5 baseline (`ce2203a`, 358 cases): Top-1 rose **244/358 (68.2%) → 251/359 (69.9%)**, Top-3 rose **286 → 295**, Top-5 rose **298 → 301**, MRR rose **0.748 → 0.764**, abstentions fell **6 → 2**, and plain-blame losses dropped **23 → 15**.

## Full `axboe/liburing` Corpus (209 Real `Fixes:` Cases)

Pinned `HEAD`: `eda5038da6ac58b02ec10307aa4edd8592de0b90` (`benchmarks/results/liburing_fixes_all.json`).

| Metric | `git-cause` (Stage 1 only) | Plain `git blame` | Delta |
|---|---:|---:|---:|
| **Top-1** | **162/209 (77.5%)** | 146/209 (69.9%) | +7.7 pts |
| **Top-3** | **183/209 (87.6%)** | 152/209 (72.7%) | +14.8 pts |
| **Top-5** | **185/209 (88.5%)** | 152/209 (72.7%) | +15.8 pts |
| **MRR** | **0.827** | 0.713 | +0.114 |
| **Pure-addition Top-1** (28 cases) | **16/28 (57.1%)** | 1/28 (3.6%) | +53.6 pts |
| **Abstentions** | 1 (`no_substantive_diff`: 1) | 28 | −27 |
| **Selective Top-1 precision** | 77.9% | 80.7% | −2.8 pts |
| **Avg candidates** | 8.22 | 1.09 | — |
| **Runtime** | 83.0s total (397 ms/case) | — | — |

The earlier 100-case `liburing` snapshot (`benchmarks/results/liburing_fixes_100.json`) is retained for regression continuity (**80/100 Top-1, 88/100 Top-3, 89/100 Top-5, MRR 0.843, pure-add 9/16, 9W/1L, 48.0s** vs. plain blame **72/100, 74/100, 74/100, MRR 0.730, pure-add 0/16**). On `libbpf/libbpf` (`HEAD`: `1b5fe836003adb2e5dc649ba600f70523c551d42`, `benchmarks/results/libbpf_fixes_100.json`), most `Fixes:` trailers cite upstream Linux kernel `bpf-next` SHAs absent from the mirror; the updated `FIXES_SHA_GREP` miner recovers **5** locally resolvable cases (**4/5 Top-1, 5/5 Top-3, MRR 0.900** vs. plain blame **4/5 Top-1, 4/5 Top-3, MRR 0.800**).

## Per-Language Breakdown

`git-cause` now leads or ties plain `git blame` on Top-1 across **all 8 of 8 language families** (including Rust **12/28 vs. 11/28** and C# **14/25 vs. 13/25**).

| Language | Cases | Repos | `git-cause` Top-1 / Top-3 / Top-5 | Plain Blame Top-1 / Top-3 / Top-5 | `git-cause` MRR | Plain Blame MRR | Pure-Add Top-1 | Abstain (cause / blame) | H2H (W / L / TH / TM) |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| **C (`liburing`)** | 209 | `axboe/liburing` | **162 / 183 / 185** (77.5% / 87.6% / 88.5%) | 146 / 152 / 152 (69.9% / 72.7% / 72.7%) | **0.827** | 0.713 | **16/28** vs 1/28 | 1 / 28 | 21 / 5 / 141 / 42 |
| **C (`libbpf`)** | 5 | `libbpf/libbpf` | 4 / **5 / 5** (80.0% / 100.0% / 100.0%) | 4 / 4 / 4 (80.0% / 80.0% / 80.0%) | **0.900** | 0.800 | 0/0 | 0 / 0 | 0 / 0 / 4 / 1 |
| **Rust** | 28 | `fish_shell` (25), `aya` (3) | **12 / 17 / 17** (42.9% / 60.7% / 60.7%) | 11 / 14 / 15 (39.3% / 50.0% / 53.6%) | **0.524** | 0.448 | **1/1** vs 0/1 | 0 / 1 | 2 / 1 / 10 / 15 |
| **Python** | 13 | `pytest` (13) | 6 / **11 / 11** (46.2% / 84.6% / 84.6%) | 6 / 6 / 6 (46.2% / 46.2% / 46.2%) | **0.615** | 0.462 | **1/2** vs 0/2 | 0 / 1 | 2 / 2 / 4 / 5 |
| **JavaScript** | 17 | `codemirror5` (14), `express` (2), `eslint` (1) | **9 / 13 / 15** (52.9% / 76.5% / 88.2%) | 8 / 10 / 10 (47.1% / 58.8% / 58.8%) | **0.657** | 0.520 | 0/0 | 0 / 0 | 2 / 1 / 7 / 7 |
| **Go** | 6 | `ebpf` (3), `fzf` (3) | 5 / 5 / 5 (83.3%) | 5 / **6 / 6** (83.3% / 100.0% / 100.0%) | 0.861 | **0.917** | 0/0 | 0 / 0 | 0 / 0 / 5 / 1 |
| **C++** | 30 | `fish_shell_cpp` (25), `fmt` (3), `nlohmann_json` (2) | **22 / 26 / 26** (73.3% / 86.7% / 86.7%) | 20 / 22 / 23 (66.7% / 73.3% / 76.7%) | **0.796** | 0.708 | **2/3** vs 0/3 | 0 / 3 | 4 / 2 / 18 / 6 |
| **Java** | 26 | `jgit` (25), `junit5` (1) | **17 / 20 / 22** (65.4% / 76.9% / 84.6%) | 16 / 18 / 18 (61.5% / 69.2% / 69.2%) | **0.731** | 0.654 | **3/3** vs 0/3 | 1 / 4 | 4 / 3 / 13 / 6 |
| **C#** | 25 | `gitextensions` (25) | **14 / 15** / 15 (56.0% / 60.0% / 60.0%) | 13 / 14 / **16** (52.0% / 56.0% / 64.0%) | **0.604** | 0.558 | **1/3** vs 0/3 | 0 / 3 | 2 / 1 / 12 / 10 |

## Per-Repository Breakdown (Non-C)

| Repo | Language | Cases | `git-cause` T1 / T3 / T5 | Plain Blame T1 / T3 / T5 | `git-cause` MRR | Plain Blame MRR | Pure-Add | Time |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `aya-rs/aya` | Rust | 3 | 2 / 2 / 2 | 0 / 0 / 1 | 0.667 | 0.067 | 1/1 vs 0/1 | 3.2s |
| `fish-shell/fish-shell` | Rust | 25 | 10 / 15 / 15 | 11 / 14 / 14 | 0.507 | 0.493 | 0/0 | 106.9s |
| `pytest-dev/pytest` | Python | 13 | 6 / 11 / 11 | 6 / 6 / 6 | 0.615 | 0.462 | 1/2 vs 0/2 | 33.4s |
| `codemirror/codemirror5` | JavaScript | 14 | 8 / 10 / 12 | 7 / 9 / 9 | 0.679 | 0.560 | 0/0 | 29.3s |
| `expressjs/express` | JavaScript | 2 | 1 / 2 / 2 | 1 / 1 / 1 | 0.667 | 0.500 | 0/0 | 1.6s |
| `eslint/eslint` | JavaScript | 1 | 0 / 1 / 1 | 0 / 0 / 0 | 0.333 | 0.000 | 0/0 | 1.8s |
| `cilium/ebpf` | Go | 3 | 3 / 3 / 3 | 3 / 3 / 3 | 1.000 | 1.000 | 0/0 | 2.8s |
| `junegunn/fzf` | Go | 3 | 2 / 2 / 2 | 2 / 3 / 3 | 0.722 | 0.833 | 0/0 | 8.0s |
| `fish-shell/fish-shell` (C++ era) | C++ | 25 | 20 / 22 / 22 | 18 / 19 / 19 | 0.840 | 0.740 | 2/3 vs 0/3 | 63.8s |
| `fmtlib/fmt` | C++ | 3 | 1 / 2 / 2 | 1 / 1 / 2 | 0.460 | 0.417 | 0/0 | 24.9s |
| `nlohmann/json` | C++ | 2 | 1 / 2 / 2 | 1 / 2 / 2 | 0.750 | 0.750 | 0/0 | 6.7s |
| `eclipse-jgit/jgit` | Java | 25 | 16 / 19 / 21 | 15 / 17 / 17 | 0.720 | 0.640 | 3/3 vs 0/3 | 44.5s |
| `junit-team/junit5` | Java | 1 | 1 / 1 / 1 | 1 / 1 / 1 | 1.000 | 1.000 | 0/0 | 0.4s |
| `gitextensions/gitextensions` | C# | 25 | 14 / 15 / 15 | 13 / 14 / 16 | 0.604 | 0.558 | 1/3 vs 0/3 | 127.5s |

## Stage 3 LLM Adjudication Lift (Zero-Leakage, `--adjudicate-top 5`)

Measured with Gemini Flash acting as a stateless, diff-only adjudicator over exact `AdjudicationPacket` payloads produced by `git-cause bench --adjudicate --provider claude-cli --adjudicate-top 5` (`fix_commit` redacted to all zeros, zero repository/file/search tools available, responses replayed verbatim through `git-cause`'s Rust citation/hallucination guardrails and `apply_adjudication` scorer). Two **label-blind** subsets were selected without reading `expected_causes`:

1. **Stratified all-language sample (`n=30`)** — first 2 cases from every one of the 16 repo slices (1 case where a repo only has 1 case), raw artifact [`benchmarks/results/stage3_stratified_30.json`](results/stage3_stratified_30.json).
2. **Contested multi-candidate sample (`n=25`)** — first 25 cases (max 4 per repo) where Stage 1 returned `confidence` `low`/`medium` and `candidates[0].score - candidates[1].score <= 0.35`, raw artifact [`benchmarks/results/stage3_contested_25.json`](results/stage3_contested_25.json).

| Subset | Method | Top-1 | Top-3 | Top-5 | MRR | Pure-Add Top-1 | H2H vs Blame (W / L / TH / TM) | Flipped → #1 / Regressed | Guardrail Warnings |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **Stratified (`n=30`)** | Plain `git blame` | 20 (66.7%) | 22 (73.3%) | 24 (80.0%) | 0.715 | 0/1 | — | — | — |
| **Stratified (`n=30`)** | `git-cause` Stage 1 | 22 (73.3%) | **27 (90.0%)** | **27 (90.0%)** | 0.796 | **1/1** | 3 / 1 / 19 / 7 | — | — |
| **Stratified (`n=30`)** | `git-cause` Stage 1 + 3 | **25 (83.3%)** | 26 (86.7%) | 26 (86.7%) | **0.852** | **1/1** | **5 / 0 / 20 / 5** | **4 / 1** | 0 |
| **Contested (`n=25`)** | Plain `git blame` | 7 (28.0%) | 10 (40.0%) | 11 (44.0%) | 0.343 | 0/4 | — | — | — |
| **Contested (`n=25`)** | `git-cause` Stage 1 | 7 (28.0%) | 14 (56.0%) | 15 (60.0%) | 0.417 | 2/4 | 5 / 5 / 2 / 13 | — | — |
| **Contested (`n=25`)** | `git-cause` Stage 1 + 3 | **14 (56.0%)** | **16 (64.0%)** | **16 (64.0%)** | **0.601** | **3/4** | **9 / 2 / 5 / 9** | **7 / 0** | 0 |

Key takeaways:
- On the **unfiltered stratified sample**, Stage 3 added **+10.0 pts Top-1** (**+16.7 pts over plain blame**) and **+0.056 MRR** (**+0.137 over plain blame**), eliminating every single Stage 1 loss against plain `git blame` (**5W / 0L**).
- On the **contested multi-candidate sample**, Stage 3 **doubled Top-1 accuracy** (**7/25 → 14/25**, +28.0 pts over both Stage 1 and plain blame) and jumped MRR **+0.184** (**0.417 → 0.601**), promoting 7 cases to `#1` (including former Stage 1 `blame_wins` `gitextensions 3948354070b9`, `pytest 60173b59fd26`, and `jgit a7338dd1e517`) with **0 regressions** and abstaining (`cannot_tell`) on 8/25 ambiguous packets.

## Honest Caveats

- **Selection bias toward SHA-citing repositories**: Most GitHub repositories squash-merge PRs and link `#PR` numbers rather than commit SHAs (`tokio`, `vite`, `rollup`, `prettier`, `gson`, `checkstyle`, `Newtonsoft.Json`, and `Polly` yielded 0 developer-labeled SHA-citing fixes under our deterministic miner). Results measure repos with git-native linear commit-SHA citations, not squash-only histories.
- **Per-repo outliers (`fish_shell` Rust and Go `n=6`)**: Rust overall now beats plain `git blame` on both Top-1 (**12/28 vs. 11/28**) and MRR (**0.524 vs. 0.448**), though `fish_shell` (Rust, n=25) alone still trails plain blame Top-1 by 1 case (**10/25 vs. 11/25**, 0W/1L) while leading MRR (**0.507 vs. 0.493**) and Top-3/Top-5 (**15/15 vs. 14/14**). On Go (`n=6`), Top-1 tied at 5/6 while plain `git blame` reached 6/6 at Top-3 (MRR 0.917 vs. 0.861).
- **TypeScript organic coverage**: Major TypeScript repositories we probed (`vite`, `rollup`, `prettier`) primarily cite `#PR` numbers rather than commit SHAs. TypeScript/TSX shares the JS/TS tree-sitter engine with JavaScript (`codemirror5`, `express`, `eslint`) and is covered in the synthetic integration suite (`scenario_09`).
- **Selective precision vs. abstention**: Plain `git blame` shows higher selective precision on `liburing` (80.7% vs. 77.9%) because it abstains on 27 of 28 pure-addition fixes. `git-cause` recovers **24/40 (60.0%)** pure-addition fixes at Top-1 overall and places the true cause in Top-3 **82.2%** of the time (Top-5 **83.8%**) — the candidate window handed to Stage 2 worktree verification and Stage 3 LLM adjudication.
- **Stage 3 model note**: Because no local `claude` login or external API key was configured on the benchmark host, Stage 3 adjudication was executed via Gemini Flash over exact `git-cause`-emitted `AdjudicationPacket`s (redacted `fix_commit`, zero repo/file tools) and replayed through `git-cause bench --adjudicate --provider claude-cli --adjudicate-top 5`. Live `--provider claude-cli` / Anthropic / OpenAI / Gemini models may vary slightly in absolute lift.
- Raw per-case outputs are committed under [`benchmarks/results/`](results/).
