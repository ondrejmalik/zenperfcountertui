# Contributing to zen2top

Read [AGENTS.md](AGENTS.md) for contributor operations, [GOALS.md](GOALS.md) for milestone scope, and the [architecture reference](docs/ARCHITECTURE_RULES.md) for engineering requirements.

## Local setup

```sh
git config core.hooksPath .githooks
python scripts/ci.py all
python scripts/pr_ready.py --base origin/main
```

Use Rust from `rust-toolchain.toml`, Python 3.10 or newer, and Windows for native lint, tests, and headless checks. Claim queue items through GitHub CLI or a connected GitHub tool with write access. One fresh contributor session can work on an item without a shared runtime. Use a separate checkout when reviewing or fixing another branch.

## Scope and maintainability

Architect issues describe one coherent observable outcome, exact Touch Scope, merged dependencies, an independent test oracle, and out-of-scope work. Split only where architectural responsibilities and independently verifiable behavior justify it. No mandatory implementation size or test-count target applies.

Diff statistics and lexical warnings help reviewers locate areas for inspection; they never require a waiver or determine acceptance. Review all files, including tests, and their downstream consumers. Prefer named domain fields and ordinary functions to positional metadata, unnecessary macros, or artificial file boundaries. Test observable behavior, invalid inputs and integration failures. An independent reviewer may reject a green PR when its implementation or tests violate the engineering objective.

Local `pr-ready` records exact head and merge base and actual execution status. Hosted checks independently execute verification against the exact PR head and merge integration; neither pasted PASS values nor a test count establish correctness. Required hardware-dependent checks remain explicitly pending until exercised.

The current evidence format is `pr-ready v3`. After this governance migration, update any older branch whose merge base predates changes to the validation policy, then regenerate the evidence on the new clean head. Legacy evidence does not satisfy the current gate. Intentional changes to validation scripts, workflows, safety baselines or other protected inputs can be tested on an updated branch, but require maintainer review; a green result from a changed oracle is not an independent approval of that oracle.

For new B A A B evidence use `baab v3`: select one explicit measurement mode and unit for both arms (`--mode stdout --unit ns` for a probe emitting final JSON with numeric `value` and matching `unit`, or `--mode wall --unit ms` for process elapsed time). Never mix measurement sources or silently substitute wall time. The gate recomputes the verdict from the tagged block medians under the unchanged thresholds. A bounded negligible interval supports equivalence; an inconclusive interval does not establish it and fails the automatic gate even with a slower-result override. Obtain further representative evidence or explicit reviewed disposition, retaining the original observations. See the [historical reproduction record](docs/benchmarks/foundation-reproduction.md) for the immutable v2 archive and compatibility procedure; v2 evidence is not eligible for new acceptance.

## Review and integration

The [Architect prompt](docs/ARCHITECT_PROMPT.md) owns live reconciliation, merges, and stage review. The Architect checks peer evidence against the exact head; labels alone never authorize a merge. Human review applies to CODEOWNERS and governance paths, dependency or breaking schema changes, performance overrides, and stage promotion. The repository’s process treats owner comments or completed closures designated for stage approval as human actions. Agents must leave those actions to the owner, even when using the same GitHub account.

`scripts/batch_integrate.py --goal-label <goal:label> --dry-run` optionally tests combined PRs in a disposable checkout. The script has no GitHub write path.
