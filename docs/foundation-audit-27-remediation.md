# Foundation audit #27 — remediation record

Audited revision: `07d86e6`. Remediation branch: `fix/foundation-audit-27`.
This is a local software remediation, not a stage-promotion decision, release
approval, or attestation of live counter measurements.

## Finding-to-change mapping

| Audited delivery | Finding and remediation | Regression evidence |
| --- | --- | --- |
| #13 — PMU coordinator | Propagate resume failures, retain simultaneous operation and recovery errors, expose unwind recovery failure and check backend state. Preserve explicit contention and no automatic eviction safeguards. | `pmu_coordinator_tests`: lifecycle, error, panic, failed resume, critical process and contention cases. |
| #14 — configuration and packs | Replace positional/compressed definitions with named domain metadata; validate configuration and evidence floors; resolve explicit packs before explicit preset before configured defaults. | `packs_config_tests`: precedence, invalid fields, canonical presets, event and slot invariants across all 4095 nonempty subsets. |
| #15 — cumulative baseline | Distinguish absent counters from observed zeros; require measured samples, matching observed CPU IDs and affinity, compatible cycle source and common metric constituents; zero denominator yields unavailable relative delta. Legacy snapshots lacking provenance remain readable but cannot establish a comparison. | `baseline_tests`: weighted totals, legacy input, scope mismatch, shared constituents, impossible ratios and undefined deltas. |
| #16 — diagnostic engine | Enforce evidence floors independently of configuration; require valid observations and complete exclusion evidence for ILP; keep verdict anchors and Amdahl claims grounded. | `diagnostics_core_tests`: idle/insufficient activity, floor overrides, unavailable CPU coverage, non-orphan findings and ILP exclusion. |
| #17 — CSV parser | Reject malformed rows, duplicate IDs, ambiguous aliases, wrong explicit event identity/namespace and invalid count values; retain counter presence, reject impossible percentages and incomplete CPU coverage at capture boundary. | `csv_parser_tests` and `headless_pipeline_tests`: strict identity, exact count parsing, invalid values, missing versus zero, topology/scope and aligned windows. |
| #18 — CPI/Retiring/history/SMT | Gate modeled tiers on observed counters and selected packs; preserve exclusive clamps without normalizing partial stacks; distinguish exact from estimated Retiring; preserve history gaps and use explicit sibling/CCX identities. | `metrics_tests`: invalid/overflowed values, missing tier inputs, Retiring provenance, history, sibling identity, CCX joins. |
| #19 — OS/ETW Advisor | Require observed metrics and matching timestamp windows, join DPC/IRQ to actual CPU identity; do not certify missing QoS, RAM or scheduling data as healthy or invent causal correlations. | `diagnostics_win32_tests` and headless integration: missing and invalid observations, per-core intersection, CPU count, unaligned evidence and no-PMU verdict. |
| #20 — PMU/uarch Advisor | Remove rule compression and positional metadata; gate findings and gain estimates on available pack constituents and topology. Preserve observed zero OpCache, avoid unsupported cross-CCX/uncore conclusions and incomplete exclusion. | `diagnostics_pmu_tests` and headless integration: pack boundaries, zero versus absent, calibrated latency, SMT identities, uncore coverage and MUX warnings. |
| #21 — size cap change | Remove mandatory LOC targets, size-cap acceptance/waiver and test-count floor rather than moving numerical thresholds. Keep diff accounting and lexical review prompts informational. Define tasks and reviews around architectural responsibility and observable behavior. | PR gate tests accept coherent large changes without waiver and reject invalid evidence regardless of size; templates, contributor and architect guidance updated. |
| #22 — platform seams | Verify allocator imports rather than merely loaded CRT DLL; require observed RAM budget; preserve enclosing symbol ranges and stable module/RVA attribution without invented source lines; bound headless capture to valid nonoverlapping intervals and observed CPU scope; attribute wakers by total blocked time. | Allocator, symbol, PMU and headless integration suites exercise failures, overlapping ranges, absent inputs, coverage and timing. |
| #23 — headless CLI | Respect configuration/preset precedence, actual requested capture duration and warmup separation. Attach with identity from retained Windows process handle; preflight output aliases including input files/hardlinks. Refuse to save unmeasured no-PMU baselines and keep wall time separate from measured samples. | CLI unit and Windows executable end-to-end harness: actual elapsed time, Unicode lookup, attach/launch, input/output aliases, JSON and exit codes. |
| #24 and #26 — queue/ClaimBot (#25 delivery) | Separate pending reservations from completed grants, revalidate live eligibility on retry/renewal, only release matching reservations, protect linked open PRs (native paginated links and explicit body links), deny grants while paused, recheck receipt and label before removal. Align workflow authorization and expiry triggers. | `test_claim_recovery.py` and ClaimQueue tests: interrupted writes, changed eligibility, token ownership, pagination/API failures, linked delivery, expiry/renewal and pause. |

The size-cap policy change and compression examples demonstrate concrete
metric pressure. Other correctness defects are remediation findings, not proof
that their authors intentionally optimized a proxy.

## Cross-cutting governance enforcement

- Current `pr-ready v3` only: exact full head and merge-base SHA, honest stage
  and flake execution statuses, clean tree before and after checks, exactly one
  well-formed evidence block, review scope and actual diff consistency.
- Hosted Windows exact-head check verifies the checkout, rejects a stale
  validation-policy base, runs evidence gates and benchmark self-tests. Merge
  integration still runs, including lint; required jobs must actually succeed.
  Native command errors cannot be masked by subsequent successful commands.
- Protected-path policy covers validation scripts, workflows, safety baseline,
  manifests and build configuration. Batch preview requires named completed
  successful checks. Intentional oracle changes require human review.
- Safety ceilings remain zero independently of the JSON baseline; baseline
  updates require a valid passing measurement and may only tighten permitted
  lint ceiling. Lexical scanning includes inner/conditional lint attributes,
  comment-separated unsafe constructs and genuine safety comments. This is a
  heuristic alongside compiler lint enforcement, not macro expansion.
- Mandatory CI components, Cargo metadata and regression suites fail closed if
  absent, malformed or empty. BAAB evidence rejects invalid revisions,
  insufficient/nonfinite observations, inconsistent verdicts and post-run
  revision mutation; a slower result still requires human approval.

## Local verification results

On the integrated Windows worktree, with ambient Rust compiler flags removed:

| Check | Observed result |
| --- | --- |
| `python scripts/ci.py all` | PASS, including hygiene and all 54 Python governance tests |
| Layer checker | Zero violations across two workspace edges; negative control passed |
| Rustfmt and workspace/all-targets Clippy | PASS, zero workspace warnings and errors |
| Workspace Rust tests | 107 passed: 70 core, 32 platform, 5 CLI; none failed or ignored |
| Workspace documentation test command | PASS; no doctests present |
| Windows headless executable harness | PASS, including real duration and target lifecycle |
| Safety ratchet | PASS; zero core/CLI unsafe blocks, undocumented platform unsafe and lint suppressions; negative control passed |
| BAAB statistical self-test | PASS; not a comparative product benchmark |
| `cargo build --release --locked` | PASS |
| Three additional consecutive `python scripts/ci.py test` runs | All PASS |
| `git diff --check` | PASS |

Independent governance and production reviews raised additional defects during
integration. Their actionable findings were incorporated before the final
combined software verification; no worker approval blocker was used to waive a
required check.

## Compatibility and verification boundaries

- The JSON report retains schema version 1 but has explicit validity/availability
  and CPU identity fields and nullable undefined comparisons. Consumers that
  assumed missing data was zero or assumed a numeric relative delta must adapt.
- No-PMU baseline saving is deliberately refused rather than writing a fictitious
  measured baseline. PMU capture requires explicit topology, and OS observations
  must declare their actual window before joining PMU evidence.
- Raw counter parsing currently supports the foundation row-per-CPU fixture
  contract and exact nonnegative integer values below 2^53. Fractional/scaled
  values are rejected, not rounded. Real AMDuProf version-specific report
  orientation, scaling and event format must be validated with captured
  hardware fixtures before claiming live producer compatibility.
- Windows executable lifecycle tests are real host tests; PMU, ETW and allocator
  measurements remain fixture/mock based. No live PMU/calibration/ETW verdict,
  comparative hot-path BAAB measurement, or actual hosted workflow result is
  established by these local tests.
- Exact-head policy ancestry is not a substitute for required CODEOWNERS review
  of changed policy. Hosted branch protection settings and native GraphQL
  behavior have not been verified live. GitHub concurrency can cancel a pending
  claim job; retry the same token and reconcile missing receipts. External edits
  can race the final label/receipt read because deletion is not an atomic
  receipt-conditioned operation. Filesystem alias validation is preflight rather
  than protection from concurrent external file mutation.
- The above results were obtained on the local integrated worktree. The
  published PR must contain fresh clean-revision evidence and independent
  verification of its actual head. Stage promotion remains a separate human
  decision. The existing audit's historical missing peer receipt on #23 is not
  retroactively repaired by verifying this remediation PR.
- At publication preparation the Roadmap #12 gate was awaiting human review.
  Direct maintainer-requested review of this remediation does not reopen the
  claim queue, confer a ClaimBot receipt, or approve stage promotion. The
  branch-protection API reported main not protected and the applicable rules
  endpoint returned an empty array. Protected-path review policy therefore
  requires maintainer enforcement; this PR does not modify repository settings.
