# Foundation performance reproduction record

## Immutable workload and prior evidence

The repository's `docs/benchmarks/foundation-paired-probe.rs` is byte-identical to the original `probe.rs`, SHA256 `b3f88aa634c7858fa0f99a5a889bf19062fb73ec65ca042cd2530cc53acc0002` (verified with Get-FileHash). Do not change the workload, iterations, warmup, checksum, evaluator thresholds or discard samples in a final rerun.

Prior source revisions: A = `07d86e678071c278984b52ee10af5f826c2a7653`; B = `1d878bab654066beb44bf0d6e4d04cdbdcaa0752`. The existing scratch directory `/t3/projects/zen2top-bench-07d86e6-1d878bab/` retains the exact archives, binaries, instrumented examples and unmodified evidence. Earlier e3ca10c results are in the separate `zen2top-bench-07d86e6-e3ca10c` directory; they are not final-head evidence.

Original workload: one 12-CPU × 27-counter core CSV parse (5,000 iterations); one 2-CCX × 4-counter L3 CSV parse (100,000); full metrics calculation with KitchenSink packs (400,000); PDB lookup over 4,096 ranges (300,000); pdata lookup over 20,000 ranges (300,000). Each workload has 5% in-process warmup; black_box prevents dead-code elimination; setup is untimed. Each process reports elapsed Instant time in ns per operation and a checksum.

## Historical reproduction (do not overwrite evidence)

Run only after the prime coordinates an exclusive timing window with all builders and reviewers. Original diagnostic command, from the existing scratch root:

```powershell
python -B run_profile.py | Tee-Object -FilePath profile-results.txt
```

This captures exact allocation/reallocation counts, requested allocation bytes (includes realloc request size, not peak memory) and frees for the original five workloads via a scratch-only GlobalAlloc wrapper around System. It then runs five alternating diagnostic component pairs (throughput, retiring, CPI stack, counter clone, clone+add_assign, full metrics). These are diagnostic observations, not final BAAB evidence. To reproduce without overwriting the historical results, copy the runner and probes into a **new** scratch root with equivalent revision directories and use that root instead.

Original final BAAB invocation (also use a fresh root if rerunning):

```powershell
python -B run_final_pairs.py | Tee-Object -FilePath paired-results.txt
exit $LASTEXITCODE
```

Raw artifacts from the completed run:
- `profile-results.json`, `profile-results.txt`: allocation counts and all five diagnostic component pairs.
- `alloc_probe.rs`, `component_probe.rs`, `run_profile.py`: diagnostic source and runner.
- `raw-pairs.json`: all nine BAAB raw pairs (each arm reports the batch mean ns/op for each workload, with iteration counts and checksums).
- `baab-v2.json`: exact source IDs, probe hash, affinity, per-workload evaluated statistics and blocks.
- `baab-v2.md`: fenced evidence rendered by the candidate commit's own formatter and evaluator.
- `paired-results.txt`, `probe.rs`, `run_final_pairs.py`: complete textual output and reproducible source.

## Reproduce a committed optimized head

Obtain the exact final full SHA from prime. Verify the real source repository HEAD is that commit, working tree clean, merge-base with A equals the audited A SHA, and archive the exact revisions with git archive; never benchmark a changing working tree. Use a new scratch directory beside the repository to preserve both previous evidence sets. The following PowerShell commands are a procedure, **not executed in this preparation turn**.

```powershell
# Run from the remediation repository root after explicit build clearance.
$base = '07d86e678071c278984b52ee10af5f826c2a7653'
$head = '<full committed optimized SHA supplied by prime>'
if ((git rev-parse HEAD) -ne $head) { throw 'Wrong HEAD' }
if (git status --porcelain) { throw 'Dirty tree' }
if ((git merge-base $base $head) -ne $base) { throw 'Wrong merge base' }
$prior = Join-Path (Split-Path (Get-Location) -Parent) 'zen2top-bench-07d86e6-1d878bab'
$scratch = Join-Path (Split-Path (Get-Location) -Parent) ("zen2top-bench-07d86e6-" + $head.Substring(0,8))
if (Test-Path $scratch) { throw 'Scratch already exists; choose a fresh directory' }
New-Item -ItemType Directory -Path $scratch | Out-Null
foreach ($arm in @(@{sha=$base;dir='07d86e6'},@{sha=$head;dir=$head.Substring(0,8)})) {
    $dir = Join-Path $scratch $arm.dir
    $tar = Join-Path $scratch ($arm.dir + '.tar')
    New-Item -ItemType Directory -Path $dir | Out-Null
    git archive --format=tar -o $tar $arm.sha
    if ($LASTEXITCODE) { throw 'Archive failed' }
    tar -xf $tar -C $dir
    if ($LASTEXITCODE) { throw 'Extract failed' }
    $example = Join-Path $dir 'crates/zen2top-platform/examples'
    New-Item -ItemType Directory -Path $example -Force | Out-Null
    Copy-Item -LiteralPath 'docs/benchmarks/foundation-paired-probe.rs' -Destination (Join-Path $example 'paired_probe.rs')
}
Copy-Item -LiteralPath 'docs/benchmarks/foundation-paired-probe.rs' -Destination (Join-Path $scratch 'probe.rs')
if ((Get-FileHash (Join-Path $scratch 'probe.rs')).Hash -ne 'B3F88AA634C7858FA0F99A5A889BF19062FB73EC65CA042CD2530CC53ACC0002') { throw 'Workload changed' }
# Copy original runner; update the full head SHA and B directory literal.
$runner = (Get-Content 'docs/benchmarks/foundation-paired-runner.py' -Raw).Replace('1d878bab654066beb44bf0d6e4d04cdbdcaa0752',$head).Replace('"B": "1d878bab"',('"B": "' + $head.Substring(0,8) + '"'))
# For the historical v2 protocol, use the evaluator at the final PR28 head.
# Keep it separate from both source archives; do not overwrite their scripts.
$evalDir = Join-Path $scratch 'historical-evaluator'
New-Item -ItemType Directory -Path $evalDir | Out-Null
$evalTar = Join-Path $scratch 'historical-evaluator.tar'
git archive --format=tar -o $evalTar 8720a7e27c2a1cde41ef08784404c7c30464c77c scripts/bench_baab.py
if ($LASTEXITCODE) { throw 'Historical evaluator archive failed' }
tar -xf $evalTar -C $evalDir
if ($LASTEXITCODE) { throw 'Historical evaluator extraction failed' }
$runner = $runner.Replace('sys.path.insert(0, str(root / versions["B"] / "scripts"))','sys.path.insert(0, str(root / "historical-evaluator" / "scripts"))')
[IO.File]::WriteAllText((Join-Path $scratch 'run_final_pairs.py'),$runner,[Text.UTF8Encoding]::new($false))
Remove-Item Env:RUSTFLAGS,Env:CARGO_ENCODED_RUSTFLAGS,Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
rustc -Vv
cargo -V
foreach ($rev in @('07d86e6',$head.Substring(0,8))) {
    Push-Location (Join-Path $scratch $rev)
    cargo build --locked --offline --release -p zen2top-platform --example paired_probe
    $rc = $LASTEXITCODE
    Pop-Location
    if ($rc) { throw "Build failed ($rc)" }
}
Get-FileHash (Join-Path $scratch 'probe.rs'),(Join-Path $scratch '07d86e6/crates/zen2top-platform/examples/paired_probe.rs'),(Join-Path $scratch ($head.Substring(0,8) + '/crates/zen2top-platform/examples/paired_probe.rs'))
# Stop here until prime grants exclusive timing clearance.
```

Run from new scratch root only after all compilation and competing profiling are finished:

```powershell
python -B run_final_pairs.py | Tee-Object -FilePath paired-results.txt
exit $LASTEXITCODE
```

Runner requires candidate source HEAD and cleanliness before and after timing; exact merge-base; byte-identical probe in both archives; pins parent affinity to 0x4 when available (otherwise first allowed logical CPU, record actual mask), inherited by child processes. Nine alternating pairs begin B,A then A,B. Each block is one process invocation producing five in-process batch measurements; no extra process-level warmups. Each name's iteration counts and checksums must match across all blocks. Historical evaluation uses unit ns, abs_floor=0, rel_floor=0.02 and the pinned v2 evaluator, and emits exit 1 if any slower. Never lower the evidence bar or use an override to declare performance green. Preserve raw pairs, all blocks, confidence intervals and first-block-outside-range flags. Source SHA and clean state need reconfirmation before publishing evidence. For exact reproduction of an earlier historical run use its original archived runner and evaluator, not a different historical revision.

## Current measurement evidence (v3)

The original five-workload probe, archived runner, raw pairs and v2 verdicts are historical evidence; do not modify them. In particular, the final PR28 metrics result (A 50.892 ns, B 94.098 ns, paired difference +44.026 ns, CI [+37.187,+53.175] ns) remains slower. See the [stage audit supplement](https://github.com/ondrejmalik/zenperfcountertui/issues/27#issuecomment-7262898387) for its current once-per-completed-report call-site context and limitations. That is not an exemption from a future representative comparison.

The generic runner now requires a common explicit `--mode stdout --unit ns` (or another declared cost unit) or `--mode wall --unit ms` for both arms. Stdout mode requires a final nonblank JSON object containing numeric `value` and matching `unit` for every warmup and measured sample; missing, malformed, ambiguous or mismatched output fails, never falls back to wall time. Wall mode ignores stdout and measures elapsed process time in milliseconds.

Current fenced evidence is `baab v3` (generic JSON report version 4); each block carries its arm, numeric value, mode and unit, and the gate validates consistency and recomputes the result. The paired estimator, raw block medians and tolerance caps are unchanged (0.05 ms absolute cap and 2% relative cap, both required for ms; other units use the relative cap). An interval entirely within the existing practical tolerance, or exactly zero, is negligible. An interval crossing or touching zero without that bound is inconclusive, not equivalence; it fails the automatic gate. Collect additional representative evidence or obtain an explicit reviewed disposition, never treat an inconclusive result or an existing slowdown override as a pass. Preserve inconclusive raw evidence separately when a follow-up is performed. Directional faster/slower results retain their original meaning.

The archived v2 runner imports its historical evaluator and asserts the v2 format. The reproduction procedure above pins that evaluator separately; this is a historical-protocol comparison only, not current PR acceptance evidence. V2 blocks cannot satisfy the v3 gate, and old verdicts are not recomputed under new semantics or silently relabeled. A new five-workload comparison for current acceptance must preserve the probe and raw observations, explicitly validate the per-workload ns measurements and checksums, and use a separately reviewed v3 adapter; do not merely rename a v2 fence or claim that the archived runner produces v3. The workload/build provenance and coverage follow-up is #46.

## Candidate-only diagnostic iteration

The scratch-only `run_candidate_profile.py` accepts a candidate archive directory containing release `alloc_probe.exe` and `component_probe.exe` (build only when prime allows; copy identical diagnostic Rust files from the preserved scratch). It runs each once, with inherited CPU affinity and compares iteration counts/checksums to the historical baseline JSON; it writes a new explicitly named JSON file and refuses to overwrite an existing one. This is preliminary diagnostic evidence only, not a paired benchmark.

```powershell
# From candidate archive, only after build authorization:
cargo build --locked --offline --release -p zen2top-platform --example alloc_probe --example component_probe
# After exclusive timing clearance, from historical scratch:
python -B run_candidate_profile.py '<candidate archive dir>' '<new diagnostic output.json>'
```

## Observed diagnostic measurements

A → B allocation counts per operation: core CSV 75 → 1,544 allocations, 43 → 163 reallocations, 23,796 → 63,453 requested bytes; L3 14 → 60 allocations, 3 → 5 reallocations, 1,282 → 2,945 bytes; full metrics zero allocations on both. Component medians ns/op: throughput 10.044 → 77.771; retiring 8.085 → 124.487; CPI stack 28.071 → 589.606; counter clone 5.661 → 1,668.303; clone+add 9.903 → 2,485.456; full metrics 51.002 → 843.053. All diagnostic checksums matched.

Code inspection of `1d878bab` supports the measured allocation/clone overhead: csv_parser.rs 412–447 owns each cell; 349–395 allocates decimal-normalization strings; 211–243 owns presence keys; 554–565 clones/intersects presence. Its metrics.rs 26–37, 113–128, 253–254 repeats BTreeSet membership, checked raw counts (including instruction count per tier), and throughput. These are plausible source-level explanations supported by component isolation, not exclusive statistical stack attribution.

Exact prior final BAAB medians ns/op: core CSV 21,676.980 → 202,102.960 (slower), L3 1,529.919 → 5,954.194 (slower), full metrics 50.516 → 872.754 (slower), PDB 764.846 → 672.617 (faster), pdata 1,098.011 → 1,021.924 (faster). Human performance review required. See raw JSON for full pair data and intervals.

## Limitations

Windows x86_64 Ryzen 5 3600X, rustc 1.100.0 (LLVM 23.1.5), release, no ambient custom Rust flags. Single logical CPU affinity 0x4 reduces migration, not SMT sibling interference or system scheduling; CPU thermal/frequency state and other background activity are not independently controlled. No live PMU/ETW or calibration. Workload synthetic and checksums cover only selected common numeric outputs, not all behavior or guarantees. Allocation wrapper perturbs execution, so its timings are not BAAB evidence. Independent component timings are not additive decomposition. One candidate-only pass is directional only. First block outside subsequent candidate range on prior core CSV and metrics; all nine pairs showed substantial regression. The final evaluator used 96.09% exact Wilcoxon coverage for nine pairs. No claims of final optimized-head performance until actual measurements complete.
