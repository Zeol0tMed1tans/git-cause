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

## Security-Fix Benchmark (470 Developer-SHA Cases + 206 Manual CVE Cases)

Developer-labeled bug-introducing commits for **security fixes** across **11 security-critical C projects** (`v2`), mined deterministically by [`benchmarks/mine_security_oss.py`](mine_security_oss.py): a case is kept when the fix commit (a) explicitly cites the introducing commit by SHA and (b) its message marks the fix as security-relevant (`CVE-YYYY-NNNN`, overflow, use-after-free, out-of-bounds, injection, bypass, ...). Labels come from the developer's citation only; merges, reverts, and changes touching only test or generated files are skipped. Frozen 60/40 split in [`benchmarks/splits/security_holdout_v2.json`](splits/security_holdout_v2.json) (`tune=283`, `holdout=187`; preserves every `v1` assignment in `security_holdout_v1.json`), manifests under [`benchmarks/security_manifests/`](security_manifests/), raw per-case outputs under [`benchmarks/results/security/`](results/security/). All slice tables report deterministic 2,000-resample bootstrap 95% CIs on Top-1 via [`benchmarks/report_security_slices.py`](report_security_slices.py).

| `v2` Split / Slice | Cases | `git-cause` Top-1 (95% CI) | Plain Blame Top-1 | `git-cause` Top-3 / Top-5 | Plain Blame MRR | `git-cause` MRR | H2H (W / L) | Absent |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **All (`v2`)** | **470** | **270 (57.4% [52.8, 62.1])** | 209 (44.5%) | **364 (77.4%) / 393 (83.6%)** | 0.491 | **0.690** | **80 / 19** | 31 |
| **Tune (`v2`)** | 283 | **165 (58.3% [52.7, 64.0])** | 122 (43.1%) | **224 (79.2%) / 240 (84.8%)** | 0.475 | **0.699** | **51 / 8** | 15 |
| **Holdout (`v2`)** | 187 | **105 (56.1% [49.2, 63.1])** | 87 (46.5%) | **140 (74.9%) / 153 (81.8%)** | 0.516 | **0.676** | **29 / 11** | 16 |
| `add_only` (pure addition) | 81 | **41 (50.6% [39.5, 61.7])** | 0 (0.0%) | **56 (69.1%) / 62 (76.5%)** | 0.000 | **0.621** | **41 / 0** | 7 |
| `mixed` (mod + del/add) | 383 | **225 (58.7% [53.5, 63.4])** | 205 (53.5%) | **302 (78.9%) / 325 (84.9%)** | 0.591 | **0.702** | **39 / 19** | 24 |
| `delete_only` | 6 | 4 (66.7% [33.3, 100.0]) | 4 (66.7%) | **6 (100.0%) / 6 (100.0%)** | 0.750 | **0.806** | 0 / 0 | 0 |
| `label:cve` | 81 | **42 (51.9% [40.7, 63.0])** | 32 (39.5%) | **55 (67.9%) / 59 (72.8%)** | 0.447 | **0.615** | **14 / 4** | 14 |
| `label:security_keyword` | 389 | **228 (58.6% [53.7, 63.5])** | 177 (45.5%) | **309 (79.4%) / 334 (85.9%)** | 0.500 | **0.705** | **66 / 15** | 17 |

Zero abstentions across all 470 cases. Per-repository (`v2`, 470 cases): `qemu` 50/80 Top-1 (MRR 0.734), `dpdk` 52/80 (0.764), `ovs` 51/80 (0.758), `openssl` 44/71 (0.731), `xen` 34/80 (0.535), `systemd` 17/31 (0.698), `git` 15/37 (0.535), `libxml2` 3/5 (0.650), `curl` 3/4 (0.750), `libarchive` 1/1 (1.000), `mbedtls` 0/1 (0.333).

### Pure-addition guard-removal, operand-birth, and rename-hop lineage

Pure-addition security fixes (0 deleted lines) often restore a guard, cleanup call, or state reset that an earlier refactor removed, or add a check on a field/operand introduced elsewhere (or before a `git mv` directory rename). When `has_pure_addition_only` is true, `git-cause` now extracts structured `AddedGuardSpec` entries (conditional guards with exit context, cleanup calls, and state-reset assignments), searches file history for unmoved deleted matches of the same statement kind (`GuardRemoved`) or operand introduction (`OperandIntroduced`), and follows up to 2 file-rename hops inside `git log -L` symbol history. Mixed commits keep their original token order and never emit `GuardRemoved`/`OperandIntroduced`.

| Corpus / Split | Baseline | With pure-add lineage | Delta |
|---|---:|---:|---:|
| **`v2` Tune** (`n=283`) | 163 T1 / 223 T3 / 0.694 MRR (49W/8L) | **165 T1 / 224 T3 / 0.699 MRR (51W/8L)** | +2 T1, +0.005 MRR |
| **`v2` Tune `add_only`** (`n=53`) | 25 T1 / 36 T3 / 0.601 MRR | **27 T1 / 37 T3 / 0.625 MRR** | +2 T1, +0.024 MRR |
| **`v2` Holdout** (`n=187`, unsealed once) | 105 T1 / 140 T3 / 0.676 MRR (29W/11L) | 105 T1 / 140 T3 / 0.676 MRR (29W/11L) | 0 (neutral; CVE MRR +0.005) |
| **`v2` All** (`n=470`) | 268 T1 / 363 T3 / 0.687 MRR (78W/19L) | **270 T1 / 364 T3 / 0.690 MRR (80W/19L)** | +2 T1, +0.003 MRR |
| **`v1` All** (`n=228`, preserved) | 131 T1 / 176 T3 / 0.691 MRR (`add_only` 25/43) | **132 T1 / 177 T3 / 0.694 MRR (`add_only` 26/43)** | +1 T1, +0.003 MRR |
| **External D-SZZ** (`n=206`) | 87 T1 / 144 T3 / 0.584 MRR (`add_only` 12/35) | **88 T1 / 144 T3 / 0.586 MRR (`add_only` 13/35)** | +1 T1, +0.002 MRR |

On the 359-case main benchmark, all Top-1/Top-3/MRR gates are preserved unchanged (`256/359` Top-1, `299` Top-3, `307` Top-5, MRR `0.778`, `liburing_fixes_100` `81/100` Top-1 / `0.854` MRR).

### External manually annotated CVE evaluation (`XSecLab-UTD/D-SZZ`, aggregate only)

To evaluate outside developer-written `Fixes:` trailers, [`benchmarks/eval_manual_dszz.py`](eval_manual_dszz.py) downloads `XSecLab-UTD/D-SZZ` into a scratch directory, resolves manually annotated CVE fix/introducing SHA pairs against upstream bare clones, and stores **only aggregate metrics** in [`benchmarks/results/security/manual_dszz_summary.json`](results/security/manual_dszz_summary.json) (no GPL-licensed dataset files or rows are committed). `openssl` yielded 0 resolvable pairs because its release-branch SHAs are absent from the default-branch clone; `tcpdump` (81 valid / 101 raw) and `vim` (125 valid / 125 raw) yield **206 independent manual CVE cases**:

| Repo / Slice | Cases | `git-cause` Top-1 | Plain Blame Top-1 | `git-cause` Top-3 / Top-5 | Plain Blame Top-3 | `git-cause` MRR | Plain Blame MRR | H2H (W / L) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **`tcpdump` + `vim` all** | **206** | **88 (42.7%)** | 71 (34.5%) | **144 (69.9%) / 163 (79.1%)** | 101 (49.0%) | **0.586** | 0.421 | **32 / 15** |
| `add_only` (pure addition) | 35 | **13 (37.1%)** | 0 (0.0%) | **29 (82.9%) / 31 (88.6%)** | 0 (0.0%) | **0.589** | 0.000 | **13 / 0** |
| `tcpdump` | 81 | 18 (22.2%) | **20 (24.7%)** | **44 (54.3%) / 55 (67.9%)** | 29 (35.8%) | **0.422** | 0.313 | 4 / 6 |
| `vim` | 125 | **70 (56.0%)** | 51 (40.8%) | **100 (80.0%) / 108 (86.4%)** | 72 (57.6%) | **0.692** | 0.492 | **28 / 9** |

Zero absent candidates and zero abstentions across all 206 D-SZZ cases.

### Identifier-rename peel-through

Security fixes in long-lived codebases are frequently blamed onto a repository-wide accessor rename that sits between the fix and the commit that actually introduced the flaw (e.g. OpenSSL's `EVP_MD_size` → `EVP_MD_get_size` sweep, blamed on 5 of the 43 Tune cases). Blame peels through such commits when a change is a **strict one-to-one identifier renaming**: identical canonical AST shape, every differing leaf an identifier (never a type, literal, operator, or string), a bijection that renames *all* occurrences of each renamed token, and no permutation cycles. Partial renames, merges, splits, type-name swaps (`off_t` → `__off64_t`), and any structural edit are rejected, and the comparison stays sound on files tree-sitter cannot parse cleanly. Rename sweeps get their own peel budget (12) separate from the formatting budget; lines reached through peelable commits stay context-anchor evidence when they are anchors.

| `v1` Split | Version | Top-1 | Top-3 | Top-5 | MRR | H2H (W / L) |
|---|---|---:|---:|---:|---:|---:|
| **Tune** | Prior release (`97e8491`) | 82 | 111 | 119 | 0.715 | 27 / 3 |
| **Tune** | rename peel (`83b88d2`) | 84 (+2) | 112 (+1) | 121 (+2) | 0.726 (+0.011) | 29 / 3 |
| **Tune** | **pure-add lineage** | **85** (+3) | **113** (+2) | **121** (+2) | **0.732** (+0.017) | **30 / 3** |
| **Holdout** | Prior release (`97e8491`) | 46 | 64 | 70 | 0.631 | 18 / 4 |
| **Holdout** | rename peel (`83b88d2`) | **47** (+1) | 64 | **71** (+1) | **0.638** (+0.007) | **18 / 3** |
| **Holdout** | pure-add lineage | **47** (+1) | 64 | **71** (+1) | 0.637 (+0.006) | **18 / 3** |
| **All (`v1`)** | Prior release (`97e8491`) | 128 | 175 | 189 | 0.682 | 45 / 7 |
| **All (`v1`)** | rename peel (`83b88d2`) | 131 (+3) | 176 (+1) | 192 (+3) | 0.691 (+0.009) | 47 / 6 |
| **All (`v1`)** | **pure-add lineage** | **132** (+4) | **177** (+2) | **192** (+3) | **0.694** (+0.012) | **48 / 6** |

The `v1` Holdout was unsealed once for rename peel (3 cases improved, 0 worsened) and the `v2` Holdout was unsealed once for pure-addition lineage with no tuning afterwards. On the 359-case main benchmark, rename peel left Top-1/Top-3 unchanged (`256` / `299`) and moved one `gitextensions` Tune case `5 → 6` (Top-5 `308 → 307`).

## Leakage Audit & Message-Visibility Ablation

To confirm causal accuracy comes from diff and symbol evidence rather than fix-commit metadata or prompt injection:

1. **Prompt-injection framing & packet-grounded citations**: `format_adjudication_user_prompt` wraps all untrusted repository text (`fix_diff`, `failure_summary`, candidate `subject`/`body`/`diff`/`pr_context`) in `<untrusted_repo_data>` tags (case-insensitively escaping `</untrusted_repo_data` to `<\/untrusted_repo_data`), and `parse_and_validate_adjudication_for_packet` verifies every `introduced` citation against that accused candidate's own packet (`scenario_s18`).
2. **Shadow-classifier leakage audit (Tune split only, [`benchmarks/results/leakage_audit_tune.json`](results/leakage_audit_tune.json))**: Leave-one-repo-out regularized pairwise logistic ranker (`L2=1.0`) across **158 contested Top-5 Tune cases** (556 pairs, 16 repos; Holdout sealed):

| Information Set | Top-1 | Pairwise AUC | Delta vs. Previous |
|---|---:|---:|---:|
| `metadata_side_channel` (timestamp, diff size, squash/PR) | 71/158 (44.9%) | 0.6924 | — |
| `message_blind_packet` (+ diff overlap + deterministic terms) | **123/158 (77.9%)** | **0.8993** | **+0.2069 AUC** |
| `sha_redacted_fix_message` (+ SHA/Fixes-stripped fix msg) | 121/158 (76.6%) | **0.9083** | +0.0090 AUC (−1.27% T1) |

3. **30-case controlled message-visibility ablation ([`benchmarks/results/stage3_message_ablation_30.json`](results/stage3_message_ablation_30.json))**: Paired stateless Gemini 2.5 Flash packet replay (`--adjudicate-top 5`, `fix_commit` zeroed) comparing message-blind packets against packets carrying the SHA-/`Fixes:`-stripped fix message in `failure_summary`, validated through the compiled Rust `parse_and_validate_adjudication_for_packet` + `apply_adjudication` pipeline:

| Condition (`n=30` stratified) | Top-1 | Top-3 / Top-5 | MRR | H2H vs Blame (W / L) | Abstain Verdicts | Guardrail Warnings | Grounding Downgrades |
|---|---:|---:|---:|---:|---:|---:|---:|
| Plain `git blame` | 20 (66.7%) | 22 / 24 | 0.715 | — | — | — | — |
| Deterministic only | 22 (73.3%) | 27 / 27 | 0.800 | 3 / 1 | — | — | — |
| `message_blind` adjudicated | **24 (80.0%)** | 27 / 28 | **0.847** | **4 / 0** | 6 | 0 | **0** |
| `sha_redacted_message` adjudicated | **26 (86.7%)** | 27 / 28 | **0.884** | **6 / 0** | 5 | 1 | **0** |

Zero false citation-grounding downgrades occurred across all 60 replayed packets; the single guardrail warning in the message-visible arm cleanly ignored an unrecognized candidate SHA. Paired flips: `message_blind` vs. deterministic `+3 / -1`; `sha_redacted_message` vs. `message_blind` `+2 / -0` (`fish_shell-1f18b9715f86` `3 → 1`, `aya-96f19734b282` `2 → 1`).

## Honest Caveats

- **Selection bias toward SHA-citing repositories**: Most GitHub repositories squash-merge PRs and link `#PR` numbers rather than commit SHAs (`tokio`, `vite`, `rollup`, `prettier`, `gson`, `checkstyle`, `Newtonsoft.Json`, and `Polly` yielded 0 developer-labeled SHA-citing fixes under our deterministic miner). Results measure repos with git-native linear commit-SHA citations, not squash-only histories.
- **Per-repo outliers (`fish_shell` Rust and Go `n=6`)**: Rust overall beats plain `git blame` on both Top-1 (**12/28 vs. 11/28**) and MRR (**0.521 vs. 0.448**), though `fish_shell` (Rust, n=25) alone still trails plain blame Top-1 by 1 case (**10/25 vs. 11/25**, 0W/1L) while leading MRR (**0.503 vs. 0.493**) and Top-5 (**15 vs. 14**). On Go (`n=6`), Top-1 tied at 5/6 while plain `git blame` reached 6/6 at Top-3 (MRR 0.917 vs. 0.861).
- **TypeScript organic coverage**: Major TypeScript repositories we probed (`vite`, `rollup`, `prettier`) primarily cite `#PR` numbers rather than commit SHAs. TypeScript/TSX shares the JS/TS tree-sitter engine with JavaScript (`codemirror5`, `express`, `eslint`) and is covered in the synthetic integration suite (`scenario_09`).
- **Selective precision vs. abstention**: Plain `git blame` shows higher selective precision on `liburing` (80.7% vs. 78.8%) because it abstains on 27 of 28 pure-addition fixes. `git-cause` recovers **26/40 (65.0%)** pure-addition fixes at Top-1 overall and places the true cause in Top-3 **83.3%** of the time (Top-5 **85.8%**) — the candidate window handed to worktree verification and LLM adjudication.
- **LLM benchmark model note**: Because no local `claude` login or external API key was configured on the benchmark host, LLM adjudication was executed via Gemini Flash over exact `git-cause`-emitted `AdjudicationPacket`s (redacted `fix_commit`, zero repo/file tools) and replayed through `git-cause bench --adjudicate --provider claude-cli --adjudicate-top 5`. Live `--provider claude-cli` / Anthropic / OpenAI / Gemini models may vary slightly in absolute lift.
- **Security-benchmark labels**: 389 of 470 developer-SHA `v2` cases are labeled by keyword (`overflow`, `bypass`, `crash`, ...) rather than a CVE id (81 cases), so some are hardening or robustness fixes rather than exploitable vulnerabilities. Every developer-SHA label is the developer's own claim, while the separate external `D-SZZ` set (`tcpdump` + `vim`, `n=206`) provides independent manual CVE labels without `Fixes:` selection bias (note `tcpdump` alone trails blame on Top-1 18 vs. 20 while leading Top-3 44 vs. 29 and MRR 0.422 vs. 0.313).
- **Security coverage is C-only and generic**: all 11 mined developer-SHA security projects are C (`rustls` yielded 0 SHA-citing security fixes under our miner), and the ranking uses generic history signals (no vulnerability-specific modelling). `v2` records 0 abstentions and 31 absent candidates (14 on CVE-tagged cases).
- Raw per-case outputs are committed under [`benchmarks/results/`](results/).
