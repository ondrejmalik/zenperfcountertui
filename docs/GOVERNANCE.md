# Governance and maintainer procedure

The active stage is defined by [GOALS.md](../GOALS.md), exactly one open Roadmap
with labels `roadmap,stage:active`, and its matching open GitHub Milestone.
The Roadmap title, goal label and baseline must agree with the stage. Its
gate controls the [worker loop](../AGENTS.md). GitHub is the live source of
truth; [HANDOFF.md](../HANDOFF.md) is a historical snapshot.

## Responsibilities

| Responsibility | Authority |
| --- | --- |
| Reconcile Roadmap rows and PR routing, including review/fix transitions and waiting work | Roadmap synchronization |
| Grant, renew, release and expire claims | Consolidated publisher drains durable commands through the unchanged ClaimBot; scheduled expiry only detects stale claims and fails closed until #62 supplies a trusted system-expiry principal |
| Decide whether an exact PR head meets the issue's behavioral criteria | Independent peer verifier |
| Reconcile governance state and publish trusted governance statuses | Consolidated governance status publisher |
| Authorize protected-path changes, integration batches and final stage approval | Repository owner alone |
| Make architecture decisions, resolve repeated review disagreements, decompose goals and split incomplete work | Maintainer |
| Audit the entire stage, reconcile exceptions and decide release readiness | Maintainer, with recorded independent evidence |
| Prepare a Stage Review and a next-stage proposal | Stage Gate workflow |
| Approve and implement next-stage planning and activation | Maintainer |

Agents cannot authorize actions on the owner's behalf, even when they share the
owner's GitHub account. Do not direct-push to main, bypass branch protection,
create fake receipts or infer approval from a label or an issue closure.

## Privileged workflow isolation

Workflows with write-capable event tokens execute only trusted code from
`main`; pull-request heads, tags and downloaded release bundles are data,
never executable input to a privileged job:

- `overlap-note.yml` uses `pull_request_target` for PRs targeting `main`,
  checks out only `main`, and reads PR descriptions plus `gh pr diff`
  output only as text metadata. It does not check out or run the PR head.
- `pr-labels.yml` uses `pull_request_target` only for PRs targeting
  `main` and checks out `main`. It fetches the PR head SHA only as data
  and validates it against the PR's current head/base metadata; it does not
  check out or execute the fetched tree.
- `release.yml` is the read-only build path, with only
  `contents: read` and `issues: read`. It may check out and execute the
  tagged source to build and test it, but that execution has only the
  read-only workflow token. Its output is an artifact bundle, not trusted
  executable input to the publisher.

  Before the first hosted release run, the owner must pre-create the
  `release-build` environment and restrict its deployment branch policy to
  protected `main` only. It needs no secrets; the build job has a read-only
  token and must not receive publishing credentials. Do not rely on GitHub
  automatically creating this environment when the workflow first runs:
  that creates an unrestricted environment and does not satisfy the required
  deployment restriction.
- `release-publish.yml` is triggered by `workflow_run` and runs its
  default-branch workflow and checks out `main` with `contents: write`
  and `actions: read`. It downloads the build bundle as data; it never
  checks out or executes tag source or artifact contents. Before upload it
  verifies the exact successful source run and workflow, repository and run
  head, tag-to-head identity, that the target commit is an ancestor of
  `main`, and the exact bundle file set, build metadata and SHA-256
  manifest/content.

No privileged job executes PR-controlled or tag-controlled code. The only
workflow that executes tag source is the isolated read-only `release.yml`
build; the write-capable release publisher executes only its trusted
`main` workflow code.

## Roadmap and claims

The [Roadmap template](ROADMAP_TEMPLATE.md) defines the stable five sections
and uniquely bounded automation markers. The coordinator's Roadmap step fetches
live issues, PRs, checks, comments and milestone membership, derives queue
rows and reconciles review/fix labels. It does not own human notes, historical
exceptions, acceptance criteria, candidate manifests or manual reservations.
Keep those outside generated regions. Verified PRs wait for integration;
drafts, blocked work, pending evidence and claimed items are not claimable.
Do not edit generated rows or use stale snapshots to reserve work.

## Consolidated publisher and durable command log

`.github/workflows/governance-status-publisher.yml` is the sole mutable
governance coordinator and the only publisher of governance commit-status
contexts. It handles `issues` opened/edited/closed/reopened/labeled/unlabeled/
milestoned/demilestoned; `pull_request_target`
opened/edited/closed/reopened/synchronize/ready_for_review/converted_to_draft/
labeled/unlabeled; issue-comment created/edited/deleted; milestone created/
edited/closed/opened/deleted; pushes to `main`; completion of the `checks`,
`pr-check`, and `Governance review event signal` workflows; manual dispatch;
and the five-minute schedule `*/5 * * * *`.
Review submitted/edited/dismissed and review-comment created/edited/deleted
events run on PR merge refs. The separate `governance-review-signal.yml`
workflow has no permissions, checkout, secrets, or artifacts. Its completion
wakes the default-branch publisher through `workflow_run`. The publisher job
requires the exact main ref and main workflow definition, and never consumes
relay outputs or executes PR code. Every coordinator trigger enters the same
Actions concurrency group, `agent-queue-claims`, with
`cancel-in-progress: false`.

GitHub concurrency allows one running and one pending run; a later event may
replace the pending run. The event payload is therefore only a wake-up signal.
Every surviving run drains the durable command log from paginated comments on
open issues and PRs, in stable creation-time and numeric comment-ID order, and
then reconciles current live state. A command created after the current run
started is left for a later event or scheduled drain. The scheduled run repeats
this recovery every five minutes, including after a superseded or interrupted
run. Never assume that Actions events are delivered as a FIFO command queue.
For durable release evidence, bind the latest role label removal to the
exact immutable source's unambiguous bot start marker in a trusted coordinator
run. Bind the processed marker for that same source and digest to its own
trusted run. These can be different runs after an interruption; a later
coordinator-step failure cannot erase an already committed release. The
triggering actor may differ from the claimant. Missing or ambiguous start,
removal, processed or run evidence fails closed. Historical direct ClaimBot
runs retain their same-successful-run and actor-binding requirements.

Treat command comments as append-only records: post the recognized command as
the complete comment body and never edit or delete it. The recovery scan
accepts only unedited comments from an authorized OWNER, MEMBER or
COLLABORATOR association. A completion comment records the exact source
comment ID and SHA-256 digest of its body:

```text
<!-- governance-command-processed: source=123 digest=<64-character-sha256> -->
```

Only an unedited completion marker from the canonical GitHub Actions bot
identity counts. If a run stops before writing the marker, the next run
replays the command. For claim, review-claim and fix-claim commands, if
ClaimBot already wrote a terminal grant or denial reply before interruption,
recovery recognizes it and records completion without duplicating that reply.
Pending receipts and label transitions remain the existing ClaimBot state
machine. Claim and renewal replay re-reads current labels, Roadmap eligibility,
PR state and linked delivery PRs; release and expiry replay re-reads the live
item, current receipt and label, and rechecks expiry age and linked delivery
constraints before releasing. A malformed or incomplete API response fails
the drain so the next run can retry. Retirement and ClaimBot commands share
chronological ordering: retirement recovery defers an owner retirement until
earlier unprocessed ClaimBot commands on that item have replayed, and the queue
blocks claims posted after a pending owner retirement command while still
allowing release/expiry commands to clear the reservation. A partial durable
retirement receipt blocks the queue until the transition is completed. Before
any new claim invocation, the coordinator checks all role receipts and the live
label timeline: pending,
malformed, legacy or unreleased reservations block a different token even when
the claim label is absent. Only the exact same role/token/author may retry its
own pending or unreleased claim; only a canonical bot-authored unlabeled event
after the grant establishes release.

The coordinator invokes `scripts/gh_ci/claim_command.py` through the durable
queue. ClaimBot source files and their token, label, renewal, expiry,
pending-receipt and linked-open-PR contracts remain unchanged. The former
`.github/workflows/claim-command.yml` is retired and retained only as a
historical no-op; it no longer processes comments. The separate
`governance-setup.yml` workflow is owner-only, read-only policy diagnostics.
It does not coordinate governance transitions or publish statuses.

The publisher checks its exact runtime workflow identity:
`<owner>/<repo>/.github/workflows/governance-status-publisher.yml@refs/heads/main`,
with `GITHUB_REF=refs/heads/main` and the matching repository. It also checks
the live run ID and workflow path. The job checks out `main` with persisted
checkout credentials disabled and runs only the repository scripts from that
trusted ref. PR heads and event data are inspected through GitHub APIs; PR
code is never checked out or executed by the publisher. The environment itself
allows protected branches only, and the repository must have `main` as its
only protected branch; this prevents an unprotected `main` workflow edit from
receiving the App key before runtime checks execute.

On the one-time owner-only bootstrap dispatch, the Roadmap milestone and
generated regions are validated/created before any state transition. The
normal coordinator order is retirement-recovery preflight, durable ClaimBot
command recovery, the fail-closed ClaimBot expiry guard, full owner-command/stage-gate recovery,
Roadmap reconciliation, protected-path status reconciliation and batch
revalidation. If the dedicated publisher cannot authenticate, it attempts
failure-status publication and runs a revocation-only fallback that disables
pending native merge requests without evaluating or enabling a batch. If the
App credential, installation or trusted workflow identity is lost, the
fallback cannot revoke an old App-authored status. The repository owner must
immediately run `python -m scripts.governance.repo_policy --emergency-disable-merges`
using a locally authenticated repository-owner `gh` session. GitHub requires
at least one merge method, so the brake disables native Auto-Merge and locks
`main` read-only under the existing exact administrator-enforced App-bound
protection, preserving every status binding and other protection control.
It also verifies that open PRs have no pending native merge requests. If either
operation fails, it reports an incomplete brake; the owner must immediately
disable Auto-Merge and enable **Lock branch** in the existing main protection
rule without removing any other controls. An unprotected bootstrap branch
has only an operational merge freeze, not this verified brake.

Do not unlock main automatically. Restore the dedicated publisher first;
verify its exact identity, installation scope, active workflow, the revocation
of prior candidate authorizations, fresh App-authored blocking batch statuses
on every open main PR head, and no pending native requests. With Auto-Merge
still disabled, the owner may then remove only **Lock branch** from the exact
full protection, verify the unchanged remaining policy, and run the normal
owner policy dry-run/apply with an eligible verification PR. If any check or
readback fails, restore the lock; enable Auto-Merge only via final policy apply.
Disabling Auto-Merge alone is not an adequate outage response. A green label, an event
payload or a local preview cannot replace live reconciliation.

Claim expiry uses the existing
`🤖 Agent: /expire-claim <session-token>` contract. The TTL is 48 hours for
implementation and three hours for review/fix. An implementation with a linked
open PR remains reserved. Pending, legacy and malformed receipts require
maintainer reconciliation; never clear another session's label manually.
Expiry candidates use the 48-hour/3-hour TTL and are rechecked against the
latest receipt, live role label, linked open PR and durable command log. The
current ClaimBot implementation only authorizes `/expire-claim` from an
`OWNER` association; it has no distinct trusted coordinator principal. Until
the #62-owned ClaimBot contract exposes that principal, automatic expiry fails
closed when a stale candidate is found. The coordinator must never fabricate
`AUTHOR`/`ASSOCIATION`, impersonate the owner, or mutate claim labels directly.
The repository owner may still issue the existing `/expire-claim <token>`
command. Do not enable automatic expiry until the reserved ClaimBot contract
is safely extended and independently verified.

The maintainer resolves missing or conflicting milestone identities, malformed
markers, ambiguous reservations, inaccessible fork branches and repeated
review failures. After two distinct rejected reviewed heads without
convergence, examine the actual recurring findings, record the blocker and
route the item to `needs-human`. For `needs-split`, record the delivered slice
and create or reuse explicitly dependent issues covering the remaining
acceptance criteria. Keep the original issue open until delivery is complete.
Do not set `ready` before dependencies and Touch Scope are clear. Write issues
with Goal ID, explicit backtick-delimited Touch Scope paths, dependencies,
observable acceptance criteria and an independent behavioral oracle, exclusions
and downstream contracts. Split by architecture and observable behavior, not
line or file count. Record meaningful architecture and milestone changes
through a `handoff-sync` PR.

## Integration and protected paths

The maintainer checks the substantive acceptance criteria, actual Touch Scope,
independence and reproducibility of tests, downstream integration and
maintainability. Treat warnings as prompts to inspect the code, not as
automatic grounds for acceptance. Disposition breaking schema changes and
performance exceptions explicitly. For files protected by
[CODEOWNERS](../.github/CODEOWNERS), the owner posts
`/approve-protected-path <full-head-sha>` on the PR after review; use
`/revoke-protected-path <full-head-sha>` to revoke that disposition. A new
head needs its own review. The workflow publishes the exact-head disposition;
an approval label or unrelated approval does not substitute for it.

Prepare the integration candidate from the current main SHA in an isolated
checkout. Include the complete cohort of active-stage delivery PRs proposed
for this authorization, with no unexplained changes or unresolved
dependencies. Other stage work remains visible and unauthorized. Reconstruct
the candidate tree by integrating exactly the manifest heads in ascending PR
number order; ancestry alone does not prove that the candidate contains only
the authorized changes. Reject conflicts, an unequal tree or changes to the
trusted candidate workflow. Run the required checks and issue-specific
verification; dispatch the trusted `checks` workflow
(`.github/workflows/ci.yml`) on the `candidate/*` branch and retain the successful
run ID for its exact commit. Use this manifest format outside the generated
Roadmap regions (replace all placeholders with real values):

```markdown
<!-- zen2top-integration-candidate:start -->
**Integration Candidate SHA:** `<40-character SHA>`
**Integration Candidate Base SHA:** `<40-character main SHA>`
**Integration Candidate Branch:** `candidate/<name>`
**Integration Candidate Workflow Run:** <numeric run ID>
- #123 <40-character PR head SHA>
- #124 <40-character PR head SHA>
<!-- zen2top-integration-candidate:end -->
```

The owner may post `/authorize-batch <candidate-sha>` on the active Roadmap
only after reviewing the complete candidate and its evidence. Automation
validates the entire explicitly authorized cohort against live stage
membership, candidate ancestry and reconstructed tree, hosted candidate run,
exact PR heads and base, successful required checks, independent PASS,
matching ClaimBot grant and release, protected-path disposition, mergeability
and blockers. Only the selected PR (the lowest PR number in the validated
cohort) may receive successful `stage-batch-authorization` and a native
squash Auto-Merge request. All other PRs must remain blocked, even if they
have a derived `stage-batch-authorized` label. No authorization carries forward
after a squash changes main: confirm the resulting commit and green main CI,
rebuild and revalidate the remaining cohort against the new base, refresh
affected review/check evidence, and obtain a fresh owner authorization.
An earlier cohort approval is not permission to merge its remaining PRs.

If a prerequisite changes, reconciliation must invalidate the affected
authorization, publish a blocking status and disable Auto-Merge. The owner
can post `/revoke-batch <candidate-sha>` on the Roadmap; a revoked candidate
requires a new validated candidate. Native Auto-Merge is asynchronous:
GitHub does not offer a transaction that serializes a squash with edits to
owner commands, issue or PR metadata, approvals, or review evidence.
Workflow concurrency and a head guard do not eliminate this race. Revocation
cannot undo a merge that GitHub has already accepted. Before changing any
authorized inputs, the owner must stop Auto-Merge, observe the blocking
status and confirm whether the selected PR has already merged; reconcile
that outcome before further work. Keep Auto-Merge disabled if this operating
boundary cannot be enforced or an atomic revocation guarantee is required.
A local candidate preview is not hosted verification. Do not merge around
a failing or missing check.

## Whole-stage audit and promotion

Machine eligibility requires evidence from the baseline to current main:
all planned outcomes delivered or explicitly retired, all stage deliveries
merged, current main CI green, independent verification and claim lifecycle,
protected-path dispositions, no active reservations and no unresolved
blockers. An empty issue or PR queue is insufficient. The owner can explicitly
retire an open stage item by posting
`/retire-stage-item #<issue-number> <current-main-sha>` on that issue after
documenting why the outcome is no longer required and how dependencies will
be resolved. Never retire an item to conceal missing evidence.

The Stage Gate workflow prepares or updates one linked Stage Review and
pauses the worker queue for the current candidate audit. The maintainer must:

1. Review the baseline-to-final-main range and current implementation against
   every milestone goal, layer and API invariants, telemetry honesty,
   readability and macro use, failure paths, resource lifetimes, dead code,
   regression coverage, and benchmark and ratchet changes.
2. On that exact main SHA run `python scripts/ci.py all`,
   `python scripts/headless_e2e.py`, `python scripts/check_layers.py`,
   `python scripts/check_hygiene.py` and `python scripts/ratchet_gate.py`.
   Apply [TESTING.md](../TESTING.md) to hardware and release criteria. Preserve
   actual commands, results, findings and required evidence gaps.
3. Complete the linked review's five audit checklist items and the three
   current disposition sections (audit findings, historical exceptions,
   performance and release). Record the exact audited main SHA and range
   within its bounded metadata and set `Audit State` to `awaiting-approval`
   only after the substantive review is complete.
4. If remediation is necessary, record the finding, create scoped stage issues
   and invalidate the audit. Reconcile eligibility, repeat affected checks and
   audit the new final SHA. A changed main or changed prerequisites invalidate
   prior approval evidence.
5. After reviewing all evidence, the owner alone posts
   `/approve-stage <final-main-sha>` on the current Stage Review. Closing a
   review issue, marking a checklist, a bot comment or an approval for another
   SHA never grants stage approval.

The workflow records `approved-for-next-stage` and prepares a non-claimable
proposal; it does not edit GOALS.md, file delivery issues, activate the next
milestone or close the old Roadmap. The maintainer reviews the proposal,
decomposes goals, approves the promotion PR for GOALS.md and HANDOFF.md, and
defines the next stage's scoped issues, dependencies and independent oracles.
After the promotion is merged and the new Roadmap is populated with the
previous audited SHA as its baseline, the maintainer archives the old board
(`stage:completed`, unpin, close), closes the completed milestone, and
activates and pins the next Roadmap with its matching milestone. Check that
there is exactly one active board and matching stage identity. Recover an
interrupted promotion from the linked review, proposal and existing issues
before creating any new items. If there is no next stage, archive the completed
board and record completion.

## Hosted rollout and repository policy

The implementation PR itself cannot prove trusted-base workflows that only
exist after deployment to main. Local regression success does not establish
production readiness. Deploy in phases, with Native Auto-Merge disabled until
the owner has recorded evidence for every activation prerequisite below.

1. **Recover the initial deployment without granting merge authority.** PR #71
   was merged before the publisher App and protection existed. The maintainer
   explicitly abandoned all old worker requests and authorized the independently
   reviewed #72 recovery PR and single-maintainer policy. The immutable
   `scripts/governance/claim_cutover.json` binds the cutoff to the live #71 merge
   SHA and timestamp. Requests at or before that timestamp are canceled, not
   marked completed. Same-second requests must be resubmitted. Existing receipts
   and label history are never rewritten. Commands strictly after that boundary
   remain durable. Invalid deployment evidence stops all command processing.

   Recovery code must pass independent review and exact-head CI before the
   owner-authorized recovery squash; record the explicit one-time exception,
   including head, review, checks and merge SHA. It is not a normal ClaimBot
   PASS or a retroactive approval. Do not bypass an existing protection rule.
   No other PR may merge until the final publisher-bound policy is installed.

   After deploying the reviewed recovery code, keep Native Auto-Merge off and
   confirm no pending native merge requests. Use the local emergency merge
   brake before changing the rollout mode or disabling a previously active
   publisher. Set the **repository** variable `GOVERNANCE_ROLLOUT_MODE` to
   `maintenance`, enable the workflow, and explicitly dispatch it from `main`
   with `maintenance_only: true` as the owner. Both original and rerun actors
   must be the owner. Normal event jobs stay disabled in maintenance (and when
   the variable is missing). The maintenance job has the same claim lock but
   no publisher environment, secrets, status publication, stage/batch command
   recovery or native merge operation. Inspect pending commands before each
   dispatch and do not spawn ordinary agents yet.

   To clean the explicitly abandoned closed issues, request
   `release_abandoned_closed_claims: true` on that maintenance dispatch. It
   only removes the fixed, reviewed manifest's exact closed reservations,
   verifying current closure, label history, immutable canonical grant identity
   when present, an auditable abandonment marker, and the actual bot removal.
   Legacy labels have no grant evidence; cleanup does not create one. For open
   items, the owner-authorized same-account `/unclaim <exact-latest-token>`
   source comments go through the ordinary ClaimBot release path. Never post
   a release for a live worker or change source history. Check all releases,
   including canonical unlabeled events, before starting new claims. The closed
   manifest is one-time maintenance data, not a reusable worker release command.

2. **Prepare the verification PR and install temporary single-maintainer protection.**
   Use maintenance dispatches to route a real new governance issue, acquire a
   genuine implementation grant, release it after publishing the PR, and obtain
   a distinct independent review session's exact-head PASS and release. A
   reviewer must not have authored or fixed the head; sharing the owner GitHub
   account does not waive session independence. Keep all merges frozen. The
   owner records the exact-head protected-path decision when applicable.

   From a clean trusted local checkout with the owner GitHub CLI identity:

   ```powershell
   $env:REPO = "owner/repo"
   gh auth status
   python -m scripts.governance.repo_policy
   python -m scripts.governance.repo_policy --apply --verify-pr <exact-open-PR>
   ```

   The first invocation is read-only. The first apply on unprotected main
   verifies the current-base non-draft PR, exact successful Actions `verify`
   and `pr-check`, independent peer PASS/release and protected-path disposition.
   It refuses active rulesets, unexpected protection or protected branches,
   and requires main to be the default and sole protected branch after apply.
   Temporary protection requires PRs (review configuration present with zero
   required approving reviews), strict Actions-bound checks, enforced admins,
   conversation resolution, no force push/deletion and no bypass allowances.
   CODEOWNERS remains the trusted protected-path definition, not a mandatory
   native approval. GitHub does not permit an author to approve their own PR;
   the shared-account model instead uses independently validated ClaimBot
   sessions and the owner's explicit exact-head decisions. Auto-Merge remains
   disabled. The bootstrap policy alone is not a full merge gate; the owner
   must keep every merge frozen until the final dedicated-App contexts are
   installed and verified.

3. **Create and install the dedicated status App.** After PR #71 is merged
   to `main`, create a dedicated GitHub App and install it on this repository
   **only**. Grant exactly these repository permissions:
   `Administration: read`, `Actions: read`, `Environments: read` and
   `Commit statuses: write`. GitHub's implicit `Metadata: read` is the
   only additional permission. Do not grant `Administration: write` or
   any write permission other than `Commit statuses: write`; no
   repository-wide PAT is required or used. The App ID must differ from the
   shared GitHub Actions App ID. Record the App ID, its `<app-slug>[bot]`
   login, its numeric bot user ID and its private key. These are separate
   identities: the App ID is not the bot user's numeric ID. The installation
   must report the same App ID, selected-repository installation and exact
   permission set.

4. **Configure the publisher environment.** In repository Settings >
   Environments, create `governance-status-publisher`. Set deployment access
   to **Protected branches only** (protected-branches enabled; custom branch
   policies disabled). Ensure `main` is the repository's only protected
   branch before adding the secret; the runtime rejects any other protected
   branch. Add exactly one environment secret:
   `GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY`. Add exactly these three
   environment variables and no others:

   - `GOVERNANCE_STATUS_PUBLISHER_APP_ID`
   - `GOVERNANCE_STATUS_PUBLISHER_BOT_LOGIN`
   - `GOVERNANCE_STATUS_PUBLISHER_BOT_USER_ID`

   The environment API must show the protected-branches-only policy, exactly
   that secret name and exactly those variable names. The publisher
   validates the installation, App slug, bot login and numeric user ID. Its
   trusted path signs an App JWT with the injected private key and verifies
   the authenticated App and installation. It mints two separate,
   short-lived installation tokens. Both carry only their requested scopes
   plus implicit `Metadata: read`: the read token is narrowed to
   `Administration: read`, `Actions: read` and `Environments: read`;
   the separate status token is narrowed to `Commit statuses: write` only.
   The read token verifies main branch protection and active rulesets, the
   repository Actions workflow-token policy, the environment's protected
   branch policy, the exact protected-branch inventory, and its secret/variable
   metadata. The status token is scoped
   to this repository and can publish commit statuses only.

5. **Bootstrap and prove the publisher from the deployed orchestrator.** After
   the dedicated App is configured and the temporary protection verified, set
   the repository variable `GOVERNANCE_ROLLOUT_MODE` to `active`. Keep
   `statuses: write` out of the workflow's `GITHUB_TOKEN` permissions
   block; it deliberately does not grant that permission. The publisher
   uses `GITHUB_TOKEN` for repository reconciliation APIs, the dedicated
   App read token for protected-policy and environment inspection, and the
   separate status-only App token for commit statuses. If the current
   Roadmap still needs its one-time migration, first use the owner-only manual
   dispatch with `bootstrap_current_stage: true`; this bootstraps the Roadmap
   before retirement recovery and then continues through the normal publisher
   steps. Otherwise, dispatch the normal publisher from `main` as repository
   owner (or allow its scheduled run). Verify the live run succeeds through
   the trusted status-publishing steps. This proves the exact workflow ref,
   protected default branch, environment injection, private-key/App match
   and dedicated installation at runtime. The App ID identifies the
   installation; status records are checked against the configured bot
   login and numeric user ID. Do not confuse these identities. The job
   checks out `main` and never checks out or executes PR code. Before the
   bootstrap dispatch, confirm there is exactly one active Roadmap and that its
   stage identity matches `GOALS.md`. Before creating or attaching a milestone,
   bootstrap validates every existing stage issue/PR assignment and rejects
   conflicting or duplicate milestone identities. Review its milestone
   attachment and marker migration, preserving human notes, historical
   evidence, claims, reservations and existing queue state. This Roadmap
   bootstrap input is separate from the branch-protection bootstrap in step 1.
   Normal webhooks do not perform this explicit Roadmap migration.

6. **Validate the hosted coordinator before enabling Auto-Merge.** Exercise
   non-authorizing cases while Native Auto-Merge is still disabled. Confirm
   comment-command recovery and five-minute replay, the fail-closed claim-expiry
   boundary (automatic expiry remains disabled until #62 adds a distinct trusted
   coordinator principal),
   owner-command recovery, Roadmap synchronization, protected-path decisions
   and batch blocking. Confirm that only this workflow on `main` can publish
   the two governance status contexts. The shared Actions App identity alone
   cannot distinguish which workflow produced a status. Verify the exact-head
   `verify` and `pr-check` checks from trusted CI, plus
   `protected-path-review` and `stage-batch-authorization` from the
   dedicated publisher. The batch context must remain blocked without a real
   owner-authorized cohort. Also validate the one-selected-PR rule, complete
   cohort tree proof, stale-base invalidation and revalidation after each
   squash using non-authorizing cases. Do not manufacture a success, owner
   authorization or merge merely to complete setup.

7. **Upgrade the exact bootstrap policy and enable Auto-Merge last.** From
   the trusted local checkout, authenticate with the same local owner
   GitHub CLI session. Supply the publisher key locally as
   `GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY`, together with the three
   matching `GOVERNANCE_STATUS_PUBLISHER_APP_ID`,
   `GOVERNANCE_STATUS_PUBLISHER_BOT_LOGIN` and
   `GOVERNANCE_STATUS_PUBLISHER_BOT_USER_ID` values. These must match the
   live environment configuration. Keep the private key in a local secret
   store or process environment; do not commit it, put it in a repository
   file, or add an administrative secret to Actions. Then run:

   ```sh
   gh auth status
   python -m scripts.governance.repo_policy --apply --verify-pr <exact-current-open-PR>
   ```

   Replace the placeholder with the number of the exact current open,
   non-draft PR targeting this repository's `main`. The command verifies
   that PR's current head and base, successful `verify` and `pr-check`
   runs, successful trusted `protected-path-review` status and blocked
   trusted `stage-batch-authorization` status. It also calls the local-only
   `configured_producer_ready` check: the supplied key must authenticate
   the configured App, the three local identity variables must match, the
   installation must have exactly `Administration: read`, `Actions: read`,
   `Environments: read` and `Commit statuses: write` (+ implicit metadata),
   and the App's complete installation repository list must contain this
   repository alone. The read token is separately narrowed to the three read
   scopes and the status token to `Commit statuses: write` only. This is
   key-possession and installation-scope proof,
   not a status-publishing path; local setup cannot publish statuses.

   The apply accepts only the exact temporary bootstrap policy or the
   already-verified final policy. It upgrades the bootstrap's two
   Actions-bound checks to the full required context set: `verify` and
   `pr-check` remain bound to the Actions App, while
   `protected-path-review` and `stage-batch-authorization` are bound to
   the dedicated App. It preserves strict checks, admin enforcement,
   conversation resolution, no force pushes and no branch deletion. The
   final single-maintainer policy retains the required PR review configuration
   with zero native approvals and no CODEOWNER approval requirement. The
   dedicated App-bound batch gate independently validates the released
   exact-head peer PASS, implementation release, owner disposition, candidate
   and authorization; native self-approval is neither possible nor required. It verifies the complete branch
   protection and repository merge settings with Auto-Merge still disabled,
   rechecks the publisher key and exact PR evidence, and enables Native
   Auto-Merge as its **last policy write**. Any failed prerequisite leaves
   Auto-Merge disabled; unexpected existing protection is never overwritten.

   The local administrative API calls use the owner's existing authenticated
   GitHub CLI session. The setup verifies that this local CLI identity has
   repository Administration permission before applying settings. The private key is required for
   `configured_producer_ready`, not as a repository-wide administrative
   credential. Do not create, configure or store a repo-wide PAT or owner
   credential in Actions secrets. No repository-wide administrative PAT is required.
   Hosted policy apply is disabled. If the local owner session lacks
   Administration permission, stop and have the owner correct that local
   authentication or apply the same reviewed settings manually in GitHub
   Settings. Reconcile active rulesets or conflicting protection manually;
   the setup refuses to layer incompatible rules or overwrite an unexplained
   policy.

8. The final repository policy must verify strict required contexts,
   enforced admins, conversation resolution, no force pushes or branch
   deletion, squash-only merges and deletion of merged head branches. The
   local apply verifies these settings with Auto-Merge disabled before its
   final enablement write. Do not report production readiness from local
   tests, a successful workflow run alone, or the presence of branch
   protection.

9. Native Auto-Merge is asynchronous. GitHub does not provide a transaction
   that serializes an accepted squash with human edits or revocation of
   owner commands, PR metadata, approvals or review evidence. The coordinator
   lock serializes its own runs but cannot lock out human edits or cancel a
   merge GitHub has already accepted. Before changing an authorized input,
   the owner must stop Auto-Merge, observe the blocking status and determine
   whether the selected PR has already merged; reconcile that outcome before
   proceeding. Revocation cannot roll back an accepted merge. If this
   operating boundary cannot be enforced or accepted, keep Auto-Merge
   disabled and use the protected maintainer procedure.
10. Once all deterministic duties have migrated, the tests and hosted
   workflows have passed and the maintainer confirms the rollout, remove
   [ARCHITECT_PROMPT.md](ARCHITECT_PROMPT.md) in a separately reviewed
   governance change. Until then retain it for history and fallback context,
   using this guide and the explicit human gates above as authoritative.
   Its older closure-based approval, unguarded merge and manual routing
   instructions do not grant permission to bypass the new safeguards.

Useful read-only local commands from a trusted checkout:

```sh
python scripts/test_governance_automation.py
python -m scripts.governance.roadmap_sync --dry-run
python -m scripts.governance.auto_merge --check-only
python -m scripts.governance.repo_policy --verify-pr <pr-number>
```

For missing permissions or failed reconciliation, report the exact failure to
the maintainer and leave the affected item blocked. Do not treat successful
local tests as proof that hosted governance has been deployed or that v0.2
has been authorized.
