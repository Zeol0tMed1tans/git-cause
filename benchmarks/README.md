# Public OSS Causal Benchmarks

Uncherry-picked deterministic benchmarks (no LLM adjudication, no repro execution, zero fix-message leakage) comparing `git-cause` against plain `git blame --porcelain` across **359 real developer-labeled OSS cases** spanning **8 language families and 15 repositories**, evaluated with a frozen **Tune / Holdout split** ([`benchmarks/splits/holdout_v1.json`](splits/holdout_v1.json)), plus zero-leakage **LLM adjudication lift** measurements on stratified and Holdout-contested subsets.

## Reproducibility

```sh
# 1. C Fixes: corpus (liburing + libbpf)
./benchmarks/run_public_bench.sh /tmp/git-cause-oss-bench 100

# 2. Full liburing corpus (209 cases) + multi-language OSS suite (145 non-C cases)
./benchmarks/run_multilang_bench.sh /tmp/git-cause-oss-bench 25
```

- [`benchmarks/mine_multilang_oss.py`](mine_multilang_oss.py) deterministically mines up to 25 newest non-merge, non-revert developer-labeled cases per repository citing commit SHAs (`Fixes: <sha>`, `introduced/broken/regressed/caused in/by <sha>`, `regression in/from <sha>`), verified to resolve as ancestors of `<fix>^1` and touch non-generated source files matching the target language extension.
- Pinned repository snapshots and case counts are recorded in [`benchmarks/manifests/index.json`](manifests/index.json), with per-repo manifests under [`benchmarks/manifests/`](manifests/), the frozen 60/40 stratified split in [`benchmarks/splits/holdout_v1.json`](splits/holdout_v1.json) (`tune=219`, `holdout=140`), and raw per-case JSON reports under [`benchmarks/results/`](results/).

## Aggregate Summary (359 Real OSS Cases, Deterministic Only)

| Slice | Cases | `git-cause` Top-1 | Plain Blame Top-1 | `git-cause` Top-3 | Plain Blame Top-3 | `git-cause` Top-5 | Plain Blame Top-5 | `git-cause` MRR | Plain Blame MRR | Pure-Add Top-1 | Absent | H2H (W / L / TH / TM) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **All languages** | **359** | **256 (71.3%)** | 229 (63.8%) | **299 (83.3%)** | 246 (68.5%) | **308 (85.8%)** | 250 (69.6%) | **0.778** | 0.663 | **26/40 (65.0%)** vs 1/40 | **34** | 39 / 12 / 217 / 91 |
| **Non-C subtotal** (7 languages) | **145** | **88 (60.7%)** | 79 (54.5%) | **108 (74.5%)** | 90 (62.1%) | **115 (79.3%)** | 94 (64.8%) | **0.686** | 0.587 | **8/12 (66.7%)** vs 0/12 | **18** | 16 / 7 / 72 / 50 |
| **Full `liburing` (C)** | **209** | **164 (78.5%)** | 146 (69.9%) | **186 (89.0%)** | 152 (72.7%) | **188 (90.0%)** | 152 (72.7%) | **0.839** | 0.713 | **18/28 (64.3%)** vs 1/28 | **16** | 23 / 5 / 141 / 40 |

Delta across all 359 cases vs. plain `git blame`: **+7.5 pts Top-1**, **+14.8 pts Top-3**, **+16.2 pts Top-5**, **+0.115 MRR**, **+62.5 pts pure-addition Top-1**, and **2 abstentions vs. 40** (both `no_substantive_diff`, zero `no_candidates` abstentions). Total deterministic runtime across all 359 cases is **573.8 s** (91.6 s for `liburing`, 480.8 s for the 145 non-C cases, 1.4 s for `libbpf`).

## Frozen Tune / Holdout Split

Recall and ranking changes (cross-file header/sibling pickaxe guarded to non-seed-file candidates, pure-addition vs. deleted-seed shadowing fix, compound-token specificity ordering, whitespace-only peel for unsupported languages, multiplicative structural disqualifiers, churn-aware focus tie-breaker, and newly-created-file corroboration exclusion) were validated on **Tune (`n=219`)** only before unsealing the **Holdout (`n=140`)** aggregate once:

| Split | Cases | Top-1 | Top-3 | Top-5 | MRR | Pure-Add Top-1 | Absent | H2H (W / L / TH / TM) | `Confidence::High` Precision |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **Tune** | 219 | **157 (71.7%)** | 179 (81.7%) | **187 (85.4%)** | **0.779** | **17/24** | **18** | **25 / 5 / 132 / 57** | 118/146 (80.8%) |
| **Holdout** | 140 | **99 (70.7%)** | **120 (85.7%)** | **121 (86.4%)** | **0.777** | 9/16 | **16** | 14 / 7 / 85 / 34 | 74/92 (80.4%) |
| **All** | 359 | **256 (71.3%)** | **299 (83.3%)** | **308 (85.8%)** | **0.778** | **26/40** | **34** | **39 / 12 / 217 / 91** | 192/238 (80.7%) |

Leave-one-repo-out (LORO) validation on Tune was strictly positive across all 16 repo drops (**+3 to +5 Top-1**, **+0.011 to +0.023 MRR**, **−2 to −3 absent**), and Holdout matched Tune's **+0.014 MRR** lift over the prior baseline while cutting absent candidates **20 → 16 (−20%)** with zero Top-1 regressions on any Holdout repo.

## Full `axboe/liburing` Corpus (209 Real `Fixes:` Cases)

Pinned `HEAD`: `eda5038da6ac58b02ec10307aa4edd8592de0b90` (`benchmarks/results/liburing_fixes_all.json`).

| Metric | `git-cause` (deterministic only) | Plain `git blame` | Delta |
|---|---:|---:|---:|
| **Top-1** | **164/209 (78.5%)** | 146/209 (69.9%) | +8.6 pts |
| **Top-3** | **186/209 (89.0%)** | 152/209 (72.7%) | +16.3 pts |
| **Top-5** | **188/209 (90.0%)** | 152/209 (72.7%) | +17.2 pts |
| **MRR** | **0.839** | 0.713 | +0.126 |
| **Pure-addition Top-1** (28 cases) | **18/28 (64.3%)** | 1/28 (3.6%) | +60.7 pts |
| **Abstentions** | 1 (`no_substantive_diff`: 1) | 28 | −27 |
| **Selective Top-1 precision** | 78.8% | 80.7% | −1.9 pts |
| **Avg candidates** | 8.93 | 1.09 | — |
| **Runtime** | 91.6s total (438 ms/case) | — | — |

The earlier 100-case `liburing` snapshot (`benchmarks/results/liburing_fixes_100.json`) is retained for regression continuity (**81/100 Top-1, 89/100 Top-3, 90/100 Top-5, MRR 0.854, pure-add 10/16, 10W/1L, 51.6s** vs. plain blame **72/100, 74/100, 74/100, MRR 0.730, pure-add 0/16**). On `libbpf/libbpf` (`HEAD`: `1b5fe836003adb2e5dc649ba600f70523c551d42`, `benchmarks/results/libbpf_fixes_100.json`), most `Fixes:` trailers cite upstream Linux kernel `bpf-next` SHAs absent from the mirror; the `FIXES_SHA_GREP` miner recovers **5** locally resolvable cases (**4/5 Top-1, 5/5 Top-3, MRR 0.900** vs. plain blame **4/5 Top-1, 4/5 Top-3, MRR 0.800**).

## Per-Language Breakdown

`git-cause` leads or ties plain `git blame` on Top-1 across **all 8 of 8 language families** (including Rust **12/28 vs. 11/28**, JavaScript **10/17 vs. 8/17**, C++ **23/30 vs. 20/30**, Java **18/26 vs. 16/26**, and C# **14/25 vs. 13/25**).

| Language | Cases | Repos | `git-cause` Top-1 / Top-3 / Top-5 | Plain Blame Top-1 / Top-3 / Top-5 | `git-cause` MRR | Plain Blame MRR | Pure-Add Top-1 | Abstain (cause / blame) | H2H (W / L / TH / TM) |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| **C (`liburing`)** | 209 | `axboe/liburing` | **164 / 186 / 188** (78.5% / 89.0% / 90.0%) | 146 / 152 / 152 (69.9% / 72.7% / 72.7%) | **0.839** | 0.713 | **18/28** vs 1/28 | 1 / 28 | 23 / 5 / 141 / 40 |
| **C (`libbpf`)** | 5 | `libbpf/libbpf` | 4 / **5 / 5** (80.0% / 100.0% / 100.0%) | 4 / 4 / 4 (80.0% / 80.0% / 80.0%) | **0.900** | 0.800 | 0/0 | 0 / 0 | 0 / 0 / 4 / 1 |
| **Rust** | 28 | `fish_shell` (25), `aya` (3) | **12 / 16 / 17** (42.9% / 57.1% / 60.7%) | 11 / 14 / 15 (39.3% / 50.0% / 53.6%) | **0.521** | 0.448 | **1/1** vs 0/1 | 0 / 1 | 2 / 1 / 10 / 15 |
| **Python** | 13 | `pytest` (13) | 6 / **11 / 11** (46.2% / 84.6% / 84.6%) | 6 / 6 / 6 (46.2% / 46.2% / 46.2%) | **0.628** | 0.462 | **1/2** vs 0/2 | 0 / 1 | 2 / 2 / 4 / 5 |
| **JavaScript** | 17 | `codemirror5` (14), `express` (2), `eslint` (1) | **10 / 14 / 15** (58.8% / 82.4% / 88.2%) | 8 / 10 / 10 (47.1% / 58.8% / 58.8%) | **0.701** | 0.520 | 0/0 | 0 / 0 | 2 / 0 / 8 / 7 |
| **Go** | 6 | `ebpf` (3), `fzf` (3) | 5 / 5 / 5 (83.3%) | 5 / **6 / 6** (83.3% / 100.0% / 100.0%) | 0.861 | **0.917** | 0/0 | 0 / 0 | 0 / 0 / 5 / 1 |
| **C++** | 30 | `fish_shell_cpp` (25), `fmt` (3), `nlohmann_json` (2) | **23 / 26 / 26** (76.7% / 86.7% / 86.7%) | 20 / 22 / 23 (66.7% / 73.3% / 76.7%) | **0.817** | 0.708 | **2/3** vs 0/3 | 0 / 3 | 4 / 1 / 19 / 6 |
| **Java** | 26 | `jgit` (25), `junit5` (1) | **18 / 21 / 23** (69.2% / 80.8% / 88.5%) | 16 / 18 / 18 (61.5% / 69.2% / 69.2%) | **0.763** | 0.654 | **3/3** vs 0/3 | 1 / 4 | 4 / 2 / 14 / 6 |
| **C#** | 25 | `gitextensions` (25) | **14 / 15 / 18** (56.0% / 60.0% / 72.0%) | 13 / 14 / 16 (52.0% / 56.0% / 64.0%) | **0.609** | 0.558 | **1/3** vs 0/3 | 0 / 3 | 2 / 1 / 12 / 10 |

## Per-Repository Breakdown (Non-C)

| Repo | Language | Cases | `git-cause` T1 / T3 / T5 | Plain Blame T1 / T3 / T5 | `git-cause` MRR | Plain Blame MRR | Pure-Add | Time |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `aya-rs/aya` | Rust | 3 | 2 / 2 / 2 | 0 / 0 / 1 | 0.667 | 0.067 | 1/1 vs 0/1 | 4.1s |
| `fish-shell/fish-shell` | Rust | 25 | 10 / 14 / 15 | 11 / 14 / 14 | 0.503 | 0.493 | 0/0 | 116.2s |
| `pytest-dev/pytest` | Python | 13 | 6 / 11 / 11 | 6 / 6 / 6 | 0.628 | 0.462 | 1/2 vs 0/2 | 36.0s |
| `codemirror/codemirror5` | JavaScript | 14 | 9 / 11 / 12 | 7 / 9 / 9 | 0.732 | 0.560 | 0/0 | 29.4s |
| `expressjs/express` | JavaScript | 2 | 1 / 2 / 2 | 1 / 1 / 1 | 0.667 | 0.500 | 0/0 | 1.5s |
| `eslint/eslint` | JavaScript | 1 | 0 / 1 / 1 | 0 / 0 / 0 | 0.333 | 0.000 | 0/0 | 1.7s |
| `cilium/ebpf` | Go | 3 | 3 / 3 / 3 | 3 / 3 / 3 | 1.000 | 1.000 | 0/0 | 2.6s |
| `junegunn/fzf` | Go | 3 | 2 / 2 / 2 | 2 / 3 / 3 | 0.722 | 0.833 | 0/0 | 7.3s |
| `fish-shell/fish-shell` (C++ era) | C++ | 25 | 21 / 22 / 22 | 18 / 19 / 19 | 0.860 | 0.740 | 2/3 vs 0/3 | 67.7s |
| `fmtlib/fmt` | C++ | 3 | 1 / 2 / 2 | 1 / 1 / 2 | 0.500 | 0.417 | 0/0 | 24.3s |
| `nlohmann/json` | C++ | 2 | 1 / 2 / 2 | 1 / 2 / 2 | 0.750 | 0.750 | 0/0 | 7.7s |
| `eclipse-jgit/jgit` | Java | 25 | 17 / 20 / 22 | 15 / 17 / 17 | 0.753 | 0.640 | 3/3 vs 0/3 | 47.3s |
| `junit-team/junit5` | Java | 1 | 1 / 1 / 1 | 1 / 1 / 1 | 1.000 | 1.000 | 0/0 | 0.5s |
| `gitextensions/gitextensions` | C# | 25 | 14 / 15 / 18 | 13 / 14 / 16 | 0.609 | 0.558 | 1/3 vs 0/3 | 134.6s |

## LLM Adjudication Lift (Zero-Leakage, `--adjudicate-top 5`)

Measured with Gemini Flash acting as a stateless, diff-only adjudicator over prioritized `AdjudicationPacket` payloads (`prioritize_diff_for_paths`, seed files placed before truncation) produced by `git-cause bench --adjudicate --provider claude-cli --adjudicate-top 5` (`fix_commit` redacted to all zeros, zero repository/file/search tools available, responses replayed verbatim through `git-cause`'s Rust citation/hallucination guardrails and `apply_adjudication` scorer). Two **label-blind** subsets were selected without reading `expected_causes`:

1. **Stratified all-language sample (`n=30`)** — first 2 cases from every one of the 16 repo slices (1 case where a repo only has 1 case), raw artifact [`benchmarks/results/stage3_stratified_30.json`](results/stage3_stratified_30.json).
2. **Holdout contested multi-candidate sample (`n=22`)** — Holdout-only cases (max 5 per repo, cap 25) where deterministic analysis returned `confidence` `low`/`medium` and `candidates[0].score - candidates[1].score <= 0.35`, raw artifact [`benchmarks/results/stage3_holdout_contested.json`](results/stage3_holdout_contested.json).

| Subset | Method | Top-1 | Top-3 | Top-5 | MRR | Pure-Add Top-1 | H2H vs Blame (W / L / TH / TM) | Flipped → #1 / Regressed | Guardrail Warnings |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **Stratified (`n=30`)** | Plain `git blame` | 20 (66.7%) | 22 (73.3%) | 24 (80.0%) | 0.715 | 0/1 | — | — | — |
| **Stratified (`n=30`)** | `git-cause` Deterministic | 22 (73.3%) | **27 (90.0%)** | 27 (90.0%) | 0.800 | **1/1** | 3 / 1 / 19 / 7 | — | — |
| **Stratified (`n=30`)** | `git-cause` Deterministic + LLM | **25 (83.3%)** | **27 (90.0%)** | **28 (93.3%)** | **0.869** | **1/1** | **5 / 0 / 20 / 5** | **4 / 1** | 0 |
| **Holdout Contested (`n=22`)** | Plain `git blame` | 8 (36.4%) | 10 (45.5%) | 10 (45.5%) | 0.402 | 0/5 | — | — | — |
| **Holdout Contested (`n=22`)** | `git-cause` Deterministic | 10 (45.5%) | 16 (72.7%) | **17 (77.3%)** | 0.570 | 3/5 | 5 / 3 / 5 / 9 | — | — |
| **Holdout Contested (`n=22`)** | `git-cause` Deterministic + LLM | **14 (63.6%)** | **17 (77.3%)** | **17 (77.3%)** | **0.689** | **4/5** | **7 / 1 / 7 / 7** | **5 / 1** | 0 |

Key takeaways:
- On the **unfiltered stratified sample**, LLM adjudication added **+10.0 pts Top-1** (**+16.7 pts over plain blame**) and **+0.069 MRR** (**+0.154 over plain blame**), eliminating every single deterministic loss against plain `git blame` (**5W / 0L**), reaching **28/30 (93.3%) Top-5**, and abstaining (`cannot_tell`) on 3/30 ambiguous packets.
- On the **Holdout contested sample (`n=22`)**, LLM adjudication jumped Top-1 **10/22 (45.5%) → 14/22 (63.6%)** (**+18.2 pts over deterministic, +27.3 pts over plain blame**) and MRR **0.570 → 0.689** (**+0.120 over deterministic, +0.288 over plain blame**), lifting pure-addition Top-1 to **4/5 vs. 0/5**, flipping **5** cases to `#1` with **1** regression (**7W / 1L** vs. plain blame), and abstaining (`cannot_tell`) on 4/22 packets with **0 guardrail warnings**.

## Security-Fix Benchmark (228 Real Vulnerability-Fix Cases, C)

Developer-labeled bug-introducing commits for **security fixes** in six security-critical C projects, mined deterministically by [`benchmarks/mine_security_oss.py`](mine_security_oss.py): a case is kept when the fix commit (a) explicitly cites the introducing commit by SHA and (b) its message marks the fix as security-relevant (`CVE-YYYY-NNNN`, overflow, use-after-free, out-of-bounds, injection, bypass, ...). Labels come from the developer's citation only; merges, reverts, and changes touching only test or generated files are skipped. Frozen 60/40 split in [`benchmarks/splits/security_holdout_v1.json`](splits/security_holdout_v1.json) (`tune=137`, `holdout=91`), manifests under [`benchmarks/security_manifests/`](security_manifests/), raw per-case outputs under [`benchmarks/results/security/`](results/security/) (current run plus the prior-release baseline). Reproduce with `./benchmarks/run_security_bench.sh`.

| Slice | Cases | `git-cause` Top-1 | Plain Blame Top-1 | `git-cause` Top-3 / Top-5 | Plain Blame Top-3 | `git-cause` MRR | Plain Blame MRR | H2H (W / L) | Pure-Add Top-1 | Absent |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **All** | **228** | **131 (57.5%)** | 90 (39.5%) | **176 (77.2%) / 192 (84.2%)** | 111 (48.7%) | **0.691** | 0.439 | **47 / 6** | 25/43 | 9 |
| **Tune** | 137 | **84 (61.3%)** | 58 (42.3%) | **112 (81.8%) / 121 (88.3%)** | 68 (49.6%) | **0.726** | 0.456 | 29 / 3 | 15/28 | 3 |
| **Holdout** | 91 | **47 (51.6%)** | 32 (35.2%) | **64 (70.3%) / 71 (78.0%)** | 43 (47.3%) | **0.638** | 0.415 | 18 / 3 | 10/15 | 6 |
| **CVE-tagged** | 28 | **19 (67.9%)** | — | **24 (85.7%)** / — | — | — | — | — | — | — |

Per-repository (all 228 cases): `qemu` 49/80 Top-1 (MRR 0.725, plain blame 37, 0.505), `openssl` 44/71 (0.731, plain blame 25, 0.393), `git` 15/37 (0.535, plain blame 12, 0.390), `systemd` 17/31 (0.698, plain blame 12, 0.433), `libxml2` 3/5 (0.650, plain blame 3, 0.600), `curl` 3/4 (0.750, plain blame 1, 0.250).

### Identifier-rename peel-through

Security fixes in long-lived codebases are frequently blamed onto a repository-wide accessor rename that sits between the fix and the commit that actually introduced the flaw (e.g. OpenSSL's `EVP_MD_size` → `EVP_MD_get_size` sweep, blamed on 5 of the 43 Tune cases). Blame now peels through such commits when a change is a **strict one-to-one identifier renaming**: identical canonical AST shape, every differing leaf an identifier (never a type, literal, operator, or string), a bijection that renames *all* occurrences of each renamed token, and no permutation cycles. Partial renames, merges, splits, type-name swaps (`off_t` → `__off64_t`), and any structural edit are rejected, and the comparison stays sound on files tree-sitter cannot parse cleanly. Rename sweeps get their own peel budget (12) separate from the formatting budget; lines reached through peelable commits stay context-anchor evidence when they are anchors.

| Split | Version | Top-1 | Top-3 | Top-5 | MRR | H2H (W / L) |
|---|---|---:|---:|---:|---:|---:|
| **Tune** | Prior release (`97e8491`) | 82 | 111 | 119 | 0.715 | 27 / 3 |
| **Tune** | **rename peel** | **84** (+2) | **112** (+1) | **121** (+2) | **0.726** (+0.011) | **29 / 3** |
| **Holdout** | Prior release (`97e8491`) | 46 | 64 | 70 | 0.631 | 18 / 4 |
| **Holdout** | **rename peel** | **47** (+1) | 64 | **71** (+1) | **0.638** (+0.007) | **18 / 3** |
| **All** | Prior release (`97e8491`) | 128 | 175 | 189 | 0.682 | 45 / 7 |
| **All** | **rename peel** | **131** (+3) | **176** (+1) | **192** (+3) | **0.691** (+0.009) | **47 / 6** |

The Holdout was unsealed once for this change (3 cases improved, 0 worsened) and no tuning was done afterwards. The 28 CVE-tagged cases are unchanged (19 Top-1, 24 Top-3). On the 359-case main benchmark the change is neutral on Top-1 and Top-3 (256 / 299 on all cases, 157 Tune, 99 Holdout) and costs one Top-5 case (308 → 307, a `gitextensions` Tune case moving 5 → 6). Summed per-case time under 12-way parallel execution rose 1.9% on the main Tune split and 3.9% on the security Tune split.

## Honest Caveats

- **Selection bias toward SHA-citing repositories**: Most GitHub repositories squash-merge PRs and link `#PR` numbers rather than commit SHAs (`tokio`, `vite`, `rollup`, `prettier`, `gson`, `checkstyle`, `Newtonsoft.Json`, and `Polly` yielded 0 developer-labeled SHA-citing fixes under our deterministic miner). Results measure repos with git-native linear commit-SHA citations, not squash-only histories.
- **Per-repo outliers (`fish_shell` Rust and Go `n=6`)**: Rust overall beats plain `git blame` on both Top-1 (**12/28 vs. 11/28**) and MRR (**0.521 vs. 0.448**), though `fish_shell` (Rust, n=25) alone still trails plain blame Top-1 by 1 case (**10/25 vs. 11/25**, 0W/1L) while leading MRR (**0.503 vs. 0.493**) and Top-5 (**15 vs. 14**). On Go (`n=6`), Top-1 tied at 5/6 while plain `git blame` reached 6/6 at Top-3 (MRR 0.917 vs. 0.861).
- **TypeScript organic coverage**: Major TypeScript repositories we probed (`vite`, `rollup`, `prettier`) primarily cite `#PR` numbers rather than commit SHAs. TypeScript/TSX shares the JS/TS tree-sitter engine with JavaScript (`codemirror5`, `express`, `eslint`) and is covered in the synthetic integration suite (`scenario_09`).
- **Selective precision vs. abstention**: Plain `git blame` shows higher selective precision on `liburing` (80.7% vs. 78.8%) because it abstains on 27 of 28 pure-addition fixes. `git-cause` recovers **26/40 (65.0%)** pure-addition fixes at Top-1 overall and places the true cause in Top-3 **83.3%** of the time (Top-5 **85.8%**) — the candidate window handed to worktree verification and LLM adjudication.
- **LLM benchmark model note**: Because no local `claude` login or external API key was configured on the benchmark host, LLM adjudication was executed via Gemini Flash over exact `git-cause`-emitted `AdjudicationPacket`s (redacted `fix_commit`, zero repo/file tools) and replayed through `git-cause bench --adjudicate --provider claude-cli --adjudicate-top 5`. Live `--provider claude-cli` / Anthropic / OpenAI / Gemini models may vary slightly in absolute lift.
- **Security-benchmark labels**: 200 of 228 security cases are labeled by keyword (`overflow`, `bypass`, `crash`, ...) rather than a CVE id (28 cases), so some are hardening or robustness fixes rather than exploitable vulnerabilities. The security miner also accepts three citation phrasings the main miner does not (`introduced since/with/through`, `bug introduced in`, `regression since/introduced`); 3 of 228 cases come from those. Every label is the developer's own claim, not an independent audit.
- **Security coverage is C-only and generic**: the six security projects are all C, and the ranking uses the same signals as the main benchmark (no vulnerability-specific modelling). 9 of 228 cases abstain.
- Raw per-case outputs are committed under [`benchmarks/results/`](results/).
