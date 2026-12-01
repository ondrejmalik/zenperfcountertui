# zen2top Agent Operating Protocol

Repository `ondrejmalik/zenperfcountertui`. **“Work on this” runs the worker loop below.** A user-specified issue, PR, or task takes precedence. Use a fresh session and isolated checkout per item. [Governance](docs/GOVERNANCE.md) defines automated queue reconciliation, integration and stage gates, and the maintainer's exclusive approval authority. Until hosted rollout is verified, follow its rollout procedure; the retained Architect prompt does not authorize bypassing these gates.

- [GOALS.md](GOALS.md) defines the active milestone and product constraints.
- [Architecture rules](docs/ARCHITECTURE_RULES.md) hold the engineering spec. Read the sections relevant to your scope.
- [HANDOFF.md](HANDOFF.md) is a versioned snapshot. Put updates in PR handoff notes for the maintainer.
- [TESTING.md](TESTING.md) is for hardware-dependent verification and the release gate. Load it after the build, tests, and Clippy pass.

## 1. Default worker loop

1. Fetch the one open GitHub issue labeled `roadmap,stage:active`. Read its full body. Use the repository explicitly with `-R ondrejmalik/zenperfcountertui` when running GitHub commands outside the checkout.
   ```sh
   gh issue list -R ondrejmalik/zenperfcountertui --state open --label roadmap --label stage:active --json number,title,body
   ```
2. Stop if there is no unique Roadmap, its gate is anything other than `active`, or a linked Stage Review is marked `awaiting-approval`. Report what you found. The maintainer resolves ambiguous stage identity and bootstrap failures; do not repair the board yourself.
3. Pick the first eligible row in this order. Re-fetch the item, labels, checks, history, dependencies, and touched paths live.

   | Priority | Eligible work |
   | --- | --- |
   | 1. Verify a PR | Open, non-draft, `needs-review`, checks green or runnable locally, no review/fix claim. You did not author or fix this head. |
   | 2. Fix a PR | Open, non-draft, `changes-requested`, with actionable findings, a failing check, or a rebase request and no review/fix claim. |
   | 3. Implement an issue | Open and `ready`; each dependency has a merged delivery PR; it has an explicit Touch Scope clear of other implementation claims and all open PRs. |

   Skip blocked items, human gates, claimed work, and issues with an open delivery PR. If a dependency was intentionally retired, the maintainer resolves its remaining contract and dependency links. If nothing qualifies, report the reason and exit.
4. Claim exactly one item through ClaimBot. Post one of the following as the entire comment, with a fresh random session token (for example, a UUID) that stays constant for your item.
   ```text
   🤖 Agent: /claim <session-token>
   🤖 Agent: /claim-review <session-token>
   🤖 Agent: /claim-fix <session-token>
   ```
   Proceed only once the Actions bot grants your exact token and the live claim label and Roadmap gate still match. Neither a label nor a pending receipt grants ownership. All claim, renewal, expiry, retirement, stage, Roadmap and merge transitions are drained by the single `governance-status-publisher.yml` coordinator. GitHub may replace a pending run; the coordinator therefore scans the durable source-comment history in chronological order on every surviving run and on a five-minute recovery schedule, then writes a bot completion marker bound to the exact source comment. Do not repost a command to compensate for a missing event run. Wait for scheduled recovery and inspect the exact receipt and label; a denial, malformed receipt, or still-pending command grants no authorization and must be escalated to the maintainer. Keep your token and branch or head SHA in your handoff. Renew a long-running claim with the same command and token before three hours for PRs or 48 hours for implementation. Recheck ownership before publishing.
5. Use `🤖 Agent: /unclaim <session-token>` when done or unable to continue. Describe blockers on the item. Avoid clearing another session’s label. After an implementation PR opens, its issue remains unavailable while that PR is open. Use one claim and one item per session.

GitHub accounts may be shared by separate sessions. Use a unique session token, inspect author and fix history, and skip any PR where you cannot establish independence. GitHub native approvals require a separate eligible account and are not mandatory under the single-maintainer policy. Record the independent peer decision in a structured PR comment; the trusted publisher validates its ClaimBot lifecycle before authorizing a merge. Stop ordinary work while the rollout mode is not active. Owner-only maintenance dispatches are for recovery and controlled rollout validation, not permission to bypass normal claims or publish merge authority.

## 2. Peer verification

- Check out the exact live PR head in isolation. Read the linked issue and inspect the full diff, tests, error paths, and touched layers. Check every acceptance criterion and the exclusions in [GOALS.md](GOALS.md).
- Run `python scripts/ci.py all` and `python scripts/pr_ready.py --base origin/main` on a clean checkout. Check the PR’s evidence and rerun its issue-specific oracle. Record commands, results, and anything the host could not exercise. A required gate or evidence gap prevents a pass.
- Request changes for scope creep, unnecessary abstractions, compression macros, positional metadata, artificial module boundaries, warning suppressions, fake data, swallowed errors, or tests that fail to establish the intended behavior. Inspect the complete diff and its consumers. Line counts and lexical warnings are informational, never acceptance targets.
- Recheck the head SHA and your claim. Put your matching receipt token, exact head SHA, commands and outcomes, findings with file and line, and pending tests in a PR comment. Use the following first three lines so governance reconciliation can validate the result.

  ```text
  🤖 Agent: Peer Verifier | <model> via <tool>: <summary>
  Verification: PASS
  Head: <full head SHA>
  ```

  Include a `Session: <token>` line. Use `Verification: CHANGES_REQUESTED` and name required fixes when defective. Switch `needs-review` to `agent-verified` or `changes-requested` to match your decision, then release your claim. The workflow revalidates the verdict and matching ClaimBot lifecycle before routing it. An environment blocker belongs in a comment and leaves the PR awaiting review. Contributors never verify their own changes, authorize batches, approve protected paths, approve stages or merge PRs on behalf of the maintainer.

## 3. Implementation and fixes

- Branch new work from current `origin/main` as `feat/issue-<id>-<slug>`. For fixes, use the existing PR branch only if you have push access, read all review findings, and preserve the linked issue scope. Use no force push. A fork with no edit permission goes back to the maintainer.
- Keep idiomatic, rustfmt-formatted Rust. Prefer explicit domain types and ordinary functions. Abstractions must centralize an invariant, remove actual duplication, improve safety, or provide a measured performance benefit. Do not compress code or split modules to optimize a metric.
- Deliver coherent, independently reviewable behavior, with relevant failure, boundary and integration tests derived from the requirement. There is no mandatory LOC or test-count target. Split only along architectural responsibilities and dependencies; use `Part of #N` and `needs-split` when a real continuation remains. Explain tradeoffs to reviewers. Preserve missing and invalid observations; never substitute invented precision or successful verification for unavailable evidence.
- Run `python scripts/ci.py all`. Commit, then run `python scripts/pr_ready.py --base origin/main` on a clean tree and paste its evidence into the [PR template](.github/pull_request_template.md). Local evidence is a reproducibility record, not a substitute for hosted CI on the exact head and merge integration or independent review. Run the B A A B benchmark for hot paths; for a new path without a baseline, report representative absolute costs. Describe unexecuted checks and unavailable hardware honestly.
- Use `Closes #N` for full delivery. In the PR body add `Implementation session: <token>`. Open or update the PR with `needs-review` and its `goal:*` label. For a fix, also append a PR comment with `Fix session: <token>` and `Head: <full head SHA>`, post fresh evidence, and clear `changes-requested` and stale `agent-verified`. Keep the item in fixes until changes and evidence are ready.
- Start agent comments with `🤖 Agent:` and include role, model, and tool in reviews and PR bodies. Leave updates for [HANDOFF.md](HANDOFF.md) in PR notes. Changes to protected paths require an explicit owner disposition for the current full head SHA. Do not edit generated Roadmap regions or manufacture bot receipts.

## 4. Offline or read-only fallback

Inspect [HANDOFF.md](HANDOFF.md), `git status`, and recent history. If the user named a concrete task, do the authorized local work and return a copy-pasteable PR or review with its evidence and labels. If the user gave only “Work on this,” report that the live queue or ClaimBot is unreachable. An offline snapshot cannot reserve work for your session.
