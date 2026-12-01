from __future__ import annotations

from datetime import datetime, timedelta, timezone
import hashlib
import re
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from scripts.gh_ci import claim_command
from scripts.governance import (
    auto_merge, claim_expiry, command_queue, github_api, pr_evidence, protected_path_review,
    repo_policy, roadmap_sync, stage_gate,
)

ROOT = Path(__file__).resolve().parents[1]
TICK = chr(96)
SHA_A = "a" * 40
SHA_B = "b" * 40
SHA_C = "c" * 40


def roadmap_body() -> str:
    return f"""# Roadmap: v0.1-foundation

**Stage Gate:** {TICK}active{TICK}
**Stage / Goal Label:** {TICK}goal:v0.1-foundation{TICK}
**Baseline Commit / Tag:** {TICK}abcdef0{TICK}
**Human Stage Review Issue:** none
**Last Architect Sync (UTC):** 2026-01-01T00:00Z

## 1. PRs Pending Peer Verification

| PR | Issue | Author / Branch | Touch Scope | CI | Verification |
| --- | --- | --- | --- | --- | --- |
| *(none)* | | | | | |

## 2. PRs Needing Fixes / Rebase

| PR | Issue | Blocker | Claim |
| --- | --- | --- | --- |
| *(none)* | | | |

## 3. Ready Implementation Queue

| Issue | Priority | Touch Scope | Depends On | Verification Oracle | Status |
| --- | --- | --- | --- | --- | --- |
| #123 | P1 | scripts/a.py | none | test oracle | ready |

## 4. Completed & Merged This Stage

| Issue | PR | Outcome |
| --- | --- | --- |
| #100 | #101 | Historical delivery |

## 5. Waiting / Blocked / Draft

| Item | Reason / Next Action |
| --- | --- |
| *(none)* |

Human decision and baseline evidence must survive queue synchronization.
"""


def marked_body() -> str:
    return roadmap_sync.bootstrap_markers(roadmap_body())


def review_comments(head: str = SHA_A, token: str = "review-token-123",
                    implementation: str = "impl-token-123") -> tuple[dict, list[dict], list[dict]]:
    pr = {
        "number": 7, "title": "PR title",
        "body": f"Closes #8\n\nImplementation session: {implementation}",
        "head": {"sha": head}, "labels": [],
    }
    comments = [
        {
            "id": 1, "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "user": {"login": "github-actions[bot]", "id": github_api.GITHUB_ACTIONS_BOT_ID},
            "body": f"🤖 Agent: ClaimBot | Claim granted\n<!-- agent-claim:review {token} reviewer -->",
        },
        {
            "id": 2, "created_at": "2026-01-01T00:00:10Z",
            "user": {"login": "reviewer"}, "author_association": "OWNER",
            "body": (
                "🤖 Agent: Peer Verifier | GPT-6.2 via ChatGPT Work: verified\n"
                "Verification: PASS\n"
                f"Head: {head}\nSession: {token}\n"
            ),
        },
        {
            "id": 3, "created_at": "2026-01-01T00:00:20Z",
            "user": {"login": "reviewer"}, "author_association": "OWNER",
            "body": f"🤖 Agent: /unclaim {token}",
        },
        {
            "id": 4, "created_at": "2026-01-01T00:00:24Z", "updated_at": "2026-01-01T00:00:24Z",
            "user": {"login": "github-actions[bot]", "id": 41898282},
            "body": (f"<!-- governance-command-started: source=3 digest="
                     f"{hashlib.sha256(f'🤖 Agent: /unclaim {token}'.encode()).hexdigest()} command=unclaim -->"),
        },
        {
            "id": 5, "created_at": "2026-01-01T00:00:25Z", "updated_at": "2026-01-01T00:00:25Z",
            "user": {"login": "github-actions[bot]", "id": 41898282},
            "body": ("ClaimBot command comment #3 processed.\n\n"
                     f"<!-- governance-command-processed: source=3 digest={hashlib.sha256(f'🤖 Agent: /unclaim {token}'.encode()).hexdigest()} -->"),
        },
    ]
    runs = [{
        "id": 44, "workflow_id": 4321, "run_attempt": 1, "event": "schedule", "conclusion": "success",
        "created_at": "2026-01-01T00:00:22Z", "run_started_at": "2026-01-01T00:00:23Z",
        "updated_at": "2026-01-01T00:00:29Z", "actor": {"login": "github-actions[bot]"},
        "repository": {"full_name": "owner/repo"}, "head_sha": SHA_B,
        "path": ".github/workflows/governance-status-publisher.yml",
        "head_branch": "main",
    }]
    return pr, comments, runs


class RoadmapMarkerTests(unittest.TestCase):
    def test_bootstrap_preserves_existing_rows_and_non_generated_prose(self):
        original = roadmap_body()
        migrated = roadmap_sync.bootstrap_markers(original)
        self.assertTrue(roadmap_sync.required_markers_present(migrated))
        self.assertIn("| #123 | P1 | scripts/a.py | none | test oracle | ready |", migrated)
        self.assertIn("Human decision and baseline evidence must survive queue synchronization.", migrated)
        self.assertEqual(roadmap_sync.bootstrap_markers(migrated), migrated)
        self.assertEqual(migrated.count(roadmap_sync.marker_pair("section-3")[0]), 1)

    def test_partial_or_duplicate_markers_fail_closed(self):
        body = roadmap_body() + "\n" + roadmap_sync.marker_pair("section-1")[0]
        with self.assertRaisesRegex(ValueError, "partial automation marker"):
            roadmap_sync.bootstrap_markers(body)
        body = marked_body() + "\n" + roadmap_sync.marker_pair("section-1")[0]
        with self.assertRaisesRegex(ValueError, "exactly one"):
            roadmap_sync.replace_region(body, "section-1", "safe")

    def test_replace_region_changes_only_its_interior(self):
        body = marked_body()
        start, end = roadmap_sync.marker_pair("section-2")
        before = body[:body.index(start) + len(start)]
        after = body[body.index(end):]
        updated = roadmap_sync.replace_region(body, "section-2", "| #9 | #10 | issue |")
        self.assertTrue(updated.startswith(before))
        self.assertTrue(updated.endswith(after))
        self.assertIn("| #9 | #10 | issue |", updated)

    def test_touch_scope_and_dependencies_are_parsed_from_explicit_sections(self):
        body = (
            "## Goal Alignment\nG-01\n"
            f"### Touch Scope\n- {TICK}scripts/a.py{TICK}\n- {TICK}docs/b.md{TICK}\n"
            "### Depends On\n- #12\n- #13\n"
            "### Verifiable Acceptance Criteria\n- [ ] Works correctly\n"
        )
        self.assertEqual(roadmap_sync.touch_scope(body), "scripts/a.py, docs/b.md")
        self.assertEqual(roadmap_sync.depends_on(body), "#12, #13")
        self.assertEqual(roadmap_sync.verification_oracle(body), "Works correctly")

    def test_retired_dependency_requires_human_depends_on_reconciliation(self):
        dependency = {"number": 12, "state": "closed"}
        dependent = {
            "number": 9,
            "state": "open",
            "labels": [{"name": "ready"}],
            "body": (
                "### Touch Scope\n- `scripts/example.py`\n\n"
                "### Depends On\n- #12\n\n"
                "### Verifiable Acceptance Criteria\n- It behaves correctly\n"
            ),
        }

        ready, reason = roadmap_sync._issue_is_ready(
            dependent, {12: dependency}, set(), set(), {12},
        )
        self.assertFalse(ready)
        self.assertIn("dependency #12 was retired", reason)
        self.assertIn("maintainer must remove or replace this Depends On reference", reason)

        # A maintainer can explicitly remove the obsolete dependency, or
        # replace it with a dependency that has a verified merged delivery.
        reconciled_bodies = (
            dependent["body"].replace("### Depends On\n- #12", "### Depends On\nnone"),
            dependent["body"].replace("### Depends On\n- #12", "### Depends On\n- #13"),
        )
        for body, dependencies, delivered in (
            (reconciled_bodies[0], {12: dependency}, set()),
            (reconciled_bodies[1], {12: dependency, 13: {"number": 13, "state": "closed"}}, {13}),
        ):
            with self.subTest(depends_on=roadmap_sync.field_section(body, "Depends On")):
                dependent["body"] = body
                ready, reason = roadmap_sync._issue_is_ready(
                    dependent, dependencies, set(), delivered, {12},
                )
                self.assertTrue(ready, reason)

    def test_sync_converges_and_second_run_is_a_noop(self):
        board = {
            "number": 12, "state": "open", "body": marked_body(),
            "labels": [{"name": "roadmap"}, {"name": "stage:active"}],
            "milestone": {"number": 3, "title": "v0.1-foundation", "state": "open"},
        }
        def pages(_repo, endpoint, **_kwargs):
            if endpoint.startswith("issues?state=open"):
                return [board]
            if endpoint.startswith("issues?state=all"):
                return [board]
            if endpoint.startswith("pulls?state=all"):
                return []
            raise AssertionError(endpoint)
        writes = []
        def gh(*args, **_kwargs):
            writes.append(args)
            return ""
        with patch.object(github_api, "pages", side_effect=pages), patch.object(github_api, "gh", side_effect=gh), \
             patch.object(roadmap_sync, "_main_sha", return_value=SHA_A), \
             patch.object(roadmap_sync, "_validate_baseline"):
            self.assertTrue(roadmap_sync.sync("owner/repo"))
            body_path = Path(writes[-1][-1])
            board["body"] = body_path.read_text(encoding="utf-8")
            self.assertIn("| *(none)* |", board["body"])
            self.assertIn("Last Governance Sync (UTC)", board["body"])
            writes.clear()
            self.assertFalse(roadmap_sync.sync("owner/repo"))
            self.assertEqual(writes, [])

    def test_stage_membership_rejects_goal_issues_and_prs_outside_the_milestone(self):
        milestone = {"number": 3, "title": "v0.1-foundation", "state": "open"}
        issue = {"number": 9, "state": "open", "labels": [{"name": "goal:v0.1-foundation"}]}
        with self.assertRaisesRegex(ValueError, "outside the active milestone"):
            roadmap_sync.validate_stage_membership("owner/repo", milestone, "goal:v0.1-foundation", [issue], [])
        pr = {
            "number": 10, "state": "open", "body": "Closes #9",
            "labels": [{"name": "goal:v0.1-foundation"}],
        }
        issue["milestone"] = {"number": 3}
        with self.assertRaisesRegex(ValueError, "outside the active stage milestone"):
            roadmap_sync.validate_stage_membership("owner/repo", milestone, "goal:v0.1-foundation", [issue], [pr])

    def test_merged_partial_delivery_is_not_requeued_or_marked_complete(self):
        issue = {
            "number": 9, "state": "open", "milestone": {"number": 3},
            "labels": [{"name": "goal:v0.1-foundation"}, {"name": "ready"}],
            "body": (
                "### Touch Scope\n- `scripts/example.py`\n\n"
                "### Verifiable Acceptance Criteria\n- It behaves correctly\n"
            ),
        }
        partial = {
            "number": 10, "state": "closed", "merged_at": "2026-01-01T00:00:00Z",
            "merge_commit_sha": SHA_C, "body": "Part of #9", "milestone": {"number": 3},
            "title": "First slice", "base": {"ref": "main"},
        }
        with patch.object(roadmap_sync, "_is_ancestor", return_value=True):
            rows = roadmap_sync.build_rows("owner/repo", 3, [issue], [partial],
                                           goal_label="goal:v0.1-foundation", main_sha=SHA_A)
        self.assertNotIn("#9", rows["section-3"])
        self.assertNotIn("#9", rows["section-4"])
        self.assertIn("Partial delivery merged in PR(s) #10", rows["waiting-snapshot"])

    def test_only_a_merged_closing_pr_completes_a_closed_issue(self):
        issue = {
            "number": 9, "state": "closed", "milestone": {"number": 3},
            "labels": [{"name": "goal:v0.1-foundation"}], "body": "",
        }
        delivery = {
            "number": 10, "state": "closed", "merged_at": "2026-01-01T00:00:00Z",
            "merge_commit_sha": SHA_C, "body": "Closes #9", "milestone": {"number": 3},
            "title": "Complete delivery", "base": {"ref": "main"},
        }
        with patch.object(roadmap_sync, "_is_ancestor", return_value=True):
            rows = roadmap_sync.build_rows("owner/repo", 3, [issue], [delivery],
                                           goal_label="goal:v0.1-foundation", main_sha=SHA_A)
        self.assertIn("| #9 | #10 |", rows["section-4"])
        with patch.object(roadmap_sync, "_is_ancestor", return_value=False):
            rows = roadmap_sync.build_rows("owner/repo", 3, [issue], [delivery],
                                           goal_label="goal:v0.1-foundation", main_sha=SHA_A)
        self.assertNotIn("#9", rows["section-4"])
        self.assertIn("Closed without a merged", rows["waiting-snapshot"])


class PeerEvidenceTests(unittest.TestCase):
    def setUp(self):
        timeline = [{
            "event": "unlabeled",
            "label": {"name": "review-in-progress"},
            "actor": {"login": "github-actions[bot]", "id": 41898282},
            "created_at": "2026-01-01T00:00:25Z",
        }]
        jobs = [{"id": 441, "run_id": 44, "run_attempt": 1, "head_sha": SHA_B,
                 "name": "reconcile", "status": "completed", "conclusion": "success",
                 "started_at": "2026-01-01T00:00:23Z", "completed_at": "2026-01-01T00:00:29Z",
                 "steps": [{"name": "Recover every durable ClaimBot command", "status": "completed",
                            "conclusion": "success", "started_at": "2026-01-01T00:00:23Z",
                            "completed_at": "2026-01-01T00:00:28Z"}]}]
        mock = patch.object(github_api, "pages", side_effect=lambda r, e, **kw: jobs if "/jobs?" in e else timeline)
        mock.start()
        self.addCleanup(mock.stop)

    def test_exact_head_pass_requires_matching_grant_release_and_successful_run(self):
        pr, comments, runs = review_comments()
        evidence = pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs)
        self.assertIsNotNone(evidence)
        self.assertEqual(evidence.head_sha, SHA_A)
        self.assertEqual(evidence.token, "review-token-123")
        self.assertEqual(evidence.release_run_id, 44)

    def test_durable_release_is_bound_to_source_not_coordinator_trigger_actor(self):
        for event in ("issue_comment", "workflow_run"):
            with self.subTest(event=event):
                pr, comments, runs = review_comments()
                runs[0].update(event=event, actor={"login": "another-maintainer"})
                evidence = pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs)
                self.assertIsNotNone(evidence)
                self.assertEqual(evidence.release_comment_id, 3)
                self.assertEqual(evidence.release_run_id, 44)
                comments[2]["user"] = {"login": "another-maintainer"}
                self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))

    def test_direct_review_events_and_off_main_dispatch_cannot_prove_durable_release(self):
        for event, branch in (("pull_request_review", "feature"),
                              ("pull_request_review_comment", "feature"),
                              ("workflow_dispatch", "feature"),
                              ("push", "feature")):
            with self.subTest(event=event):
                pr, comments, runs = review_comments()
                runs[0].update(event=event, head_branch=branch)
                self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))

    def test_legacy_direct_claimbot_release_still_requires_claimant_as_actor(self):
        pr, comments, runs = review_comments()
        del comments[3:]  # Legacy runs do not emit durable queue markers.
        runs[0].update(path=pr_evidence.LEGACY_CLAIM_WORKFLOW, event="issue_comment",
                       display_title=pr["title"], actor={"login": "reviewer"})
        self.assertIsNotNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))
        runs[0]["actor"] = {"login": "another-maintainer"}
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))

    def test_changed_head_or_same_implementation_token_is_rejected(self):
        pr, comments, runs = review_comments()
        pr["head"]["sha"] = SHA_B
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))
        pr, comments, runs = review_comments(token="impl-token-123", implementation="impl-token-123")
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))

    def test_pending_claim_missing_release_or_ambiguous_release_run_is_rejected(self):
        pr, comments, runs = review_comments()
        comments[0]["body"] = "Claim pending\n<!-- agent-claim-pending:review review-token-123 reviewer -->"
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))
        pr, comments, runs = review_comments()
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=[]))
        pr, comments, runs = review_comments()
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs * 2))

    def test_later_changes_requested_or_active_claim_invalidates_pass(self):
        pr, comments, runs = review_comments()
        comments.append({
            "id": 4, "created_at": "2026-01-01T00:00:30Z",
            "user": {"login": "reviewer"},
            "body": f"🤖 Agent: Peer Verifier\nVerification: CHANGES_REQUESTED\nHead: {SHA_A}\nSession: review-token-123",
        })
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))
        pr, comments, runs = review_comments()
        pr["labels"] = [{"name": "review-in-progress"}]
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))

    def test_same_timestamp_claim_receipts_and_untrusted_release_runs_fail_closed(self):
        pr, comments, runs = review_comments()
        comments.append({
            "id": 5, "created_at": comments[0]["created_at"],
            "user": {"login": "github-actions[bot]"},
            "body": "<!-- agent-claim:review another-token-123 reviewer -->",
        })
        self.assertEqual(pr_evidence.claim_status(comments, "review"), "malformed")
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))
        pr, comments, runs = review_comments()
        runs[0].pop("actor")
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))
        pr, comments, runs = review_comments()
        comments[1].pop("author_association")
        self.assertIsNone(pr_evidence.peer_verification("owner/repo", pr, comments=comments, claim_runs=runs))

    def test_claim_receipt_requires_canonical_bot_identity_immutable_comment_and_exact_marker(self):
        _, comments, _ = review_comments()
        comments[0]["user"]["id"] = 1
        self.assertEqual(pr_evidence.claim_status(comments, "review"), "malformed")
        _, comments, _ = review_comments()
        comments[0]["body"] += "\n<!-- agent-claim:review malformed-extra-marker -->"
        self.assertEqual(pr_evidence.claim_status(comments, "review"), "malformed")
        _, comments, _ = review_comments()
        comments[0].pop("updated_at")
        self.assertEqual(pr_evidence.claim_status(comments, "review"), "malformed")


class ProtectedPathTests(unittest.TestCase):
    def test_codeowners_patterns_match_exact_and_directory_paths(self):
        codeowners = "/scripts/ @owner\n/GOALS.md @owner\ncrates/*/Cargo.toml @owner\n"
        self.assertEqual(
            protected_path_review.protected_files(
                ["scripts/ratchet_gate.py", "GOALS.md", "crates/zen2top-core/Cargo.toml", "README.md"],
                codeowners,
            ),
            ["GOALS.md", "crates/zen2top-core/Cargo.toml", "scripts/ratchet_gate.py"],
        )

    def test_effective_codeowners_preserve_multiple_owners_and_last_rule_wins(self):
        codeowners = (
            "/scripts/ @owner @maintainer\n"
            "/scripts/experimental/ @security\n"
            "*.toml @build-team\n"
        )
        self.assertEqual(
            protected_path_review.owners_for_paths(
                ["scripts/main.py", "scripts/experimental/probe.py", "Cargo.toml", "README.md"],
                codeowners,
            ),
            {
                "scripts/main.py": ("@owner", "@maintainer"),
                "scripts/experimental/probe.py": ("@security",),
                "Cargo.toml": ("@build-team",),
                "README.md": (),
            },
        )

    def test_effective_codeowners_include_both_sides_of_a_rename(self):
        codeowners = "/scripts/ @owner\n/.github/ @workflow-owner\n"
        owners = protected_path_review.owners_for_paths(
            ["README.md", "scripts/critical.py", ".github/workflows/ci.yml"], codeowners,
        )
        self.assertEqual(owners["scripts/critical.py"], ("@owner",))
        self.assertEqual(owners[".github/workflows/ci.yml"], ("@workflow-owner",))

    def test_exact_head_owner_disposition_and_stale_head(self):
        comments = [{
            "id": 1,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "user": {"login": "owner"}, "author_association": "OWNER",
            "body": f"/approve-protected-path {SHA_A}",
        }]
        self.assertTrue(protected_path_review.has_exact_disposition("owner/repo", 1, SHA_A, comments))
        self.assertFalse(protected_path_review.has_exact_disposition("owner/repo", 1, SHA_B, comments))

    def test_unprotected_paths_need_no_disposition(self):
        pr = {"number": 1, "head": {"sha": SHA_A}}
        passed, paths, _ = protected_path_review.evaluate(
            "owner/repo", pr, codeowners_text="/scripts/ @owner",
            files=[{"filename": "README.md"}], comments=[],
        )
        self.assertTrue(passed)
        self.assertEqual(paths, [])

    def test_latest_owner_revocation_supersedes_exact_head_approval(self):
        comments = [
            {
                "id": 1,
                "created_at": "2026-01-01T00:00:00Z", "user": {"login": "owner"},
                "updated_at": "2026-01-01T00:00:00Z",
                "author_association": "OWNER", "body": f"/approve-protected-path {SHA_A}",
            },
            {
                "id": 2,
                "created_at": "2026-01-01T00:01:00Z", "user": {"login": "owner"},
                "updated_at": "2026-01-01T00:01:00Z",
                "author_association": "OWNER", "body": f"/revoke-protected-path {SHA_A}",
            },
        ]
        self.assertFalse(protected_path_review.has_exact_disposition("owner/repo", 1, SHA_A, comments))
        comments.append({
            "id": 3,
            "created_at": "2026-01-01T00:02:00Z", "user": {"login": "owner"},
            "updated_at": "2026-01-01T00:02:00Z",
            "author_association": "OWNER", "body": f"/approve-protected-path {SHA_A}",
        })
        self.assertTrue(protected_path_review.has_exact_disposition("owner/repo", 1, SHA_A, comments))

    def test_rename_checks_both_old_and_new_protected_paths(self):
        pr = {"number": 1, "head": {"sha": SHA_A}}
        files = [{"filename": "README.md", "previous_filename": "scripts/critical.py"}]
        passed, paths, _ = protected_path_review.evaluate(
            "owner/repo", pr, codeowners_text="/scripts/ @owner", files=files, comments=[],
        )
        self.assertFalse(passed)
        self.assertEqual(paths, ["scripts/critical.py"])
        comments = [{
            "id": 1,
            "created_at": "2026-01-01T00:00:00Z", "user": {"login": "owner"},
            "updated_at": "2026-01-01T00:00:00Z",
            "author_association": "OWNER", "body": f"/approve-protected-path {SHA_A}",
        }]
        passed, paths, _ = protected_path_review.evaluate(
            "owner/repo", pr, codeowners_text="/scripts/ @owner", files=files, comments=comments,
        )
        self.assertTrue(passed)
        self.assertEqual(paths, ["scripts/critical.py"])


class ClaimExpiryTests(unittest.TestCase):
    def setUp(self):
        self.now = datetime(2026, 1, 1, tzinfo=timezone.utc)

    def _item(self, label):
        return {"number": 9, "state": "open", "labels": [{"name": label}]}

    def _receipt(self, role, created):
        token = "expiry-token-123"
        match = claim_command.RECEIPT.search(f"<!-- agent-claim:{role} {token} worker -->")
        return {
            "id": 101,
            "created_at": created.isoformat(),
            "updated_at": created.isoformat(),
            "user": {"login": "github-actions[bot]", "id": github_api.GITHUB_ACTIONS_BOT_ID},
            "body": f"<!-- agent-claim:{role} {token} worker -->",
        }, match

    def test_implementation_expires_at_48_hours_only_without_open_pr(self):
        item = self._item("in-progress")
        comment, match = self._receipt("implement", self.now - timedelta(hours=48))
        with patch.object(claim_expiry, "_latest_receipt", return_value=(comment, match)), \
             patch.object(claim_command, "linked_open_pr", return_value=None):
            self.assertEqual(claim_expiry.eligible_expirations("owner/repo", [item], self.now),
                             [(9, "implement", "expiry-token-123")])
        with patch.object(claim_expiry, "_latest_receipt", return_value=(comment, match)), \
             patch.object(claim_command, "linked_open_pr", return_value=17):
            self.assertEqual(claim_expiry.eligible_expirations("owner/repo", [item], self.now), [])

    def test_pending_and_recent_claims_are_never_expired(self):
        item = self._item("review-in-progress")
        pending = claim_command.PENDING.search("<!-- agent-claim-pending:review expiry-token-123 worker -->")
        comment = {
            "created_at": (self.now - timedelta(days=2)).isoformat(),
            "user": {"login": "github-actions[bot]"},
            "body": "<!-- agent-claim-pending:review expiry-token-123 worker -->",
        }
        with patch.object(claim_expiry, "_latest_receipt", return_value=(comment, pending)):
            self.assertEqual(claim_expiry.eligible_expirations("owner/repo", [item], self.now), [])
        recent, match = self._receipt("review", self.now - timedelta(hours=2))
        with patch.object(claim_expiry, "_latest_receipt", return_value=(recent, match)):
            self.assertEqual(claim_expiry.eligible_expirations("owner/repo", [item], self.now), [])

    def test_review_and_fix_use_three_hour_lifetime(self):
        for role, label in (("review", "review-in-progress"), ("fix", "fix-in-progress")):
            item = self._item(label)
            comment, match = self._receipt(role, self.now - timedelta(hours=3))
            with patch.object(claim_expiry, "_latest_receipt", return_value=(comment, match)):
                self.assertEqual(claim_expiry.eligible_expirations("owner/repo", [item], self.now),
                                 [(9, role, "expiry-token-123")])

    def test_ambiguous_receipts_and_multiple_active_roles_are_not_expired(self):
        item = self._item("review-in-progress")
        created = (self.now - timedelta(hours=4)).isoformat()
        comments = [
            {
                "created_at": created, "user": {"login": "github-actions[bot]"},
                "body": "<!-- agent-claim:review expiry-token-123 worker -->",
            },
            {
                "created_at": created, "user": {"login": "github-actions[bot]"},
                "body": "<!-- agent-claim:review another-token-123 worker -->",
            },
        ]
        with patch.object(github_api, "comment_pages", return_value=comments):
            self.assertEqual(claim_expiry.eligible_expirations("owner/repo", [item], self.now), [])
        item = self._item("review-in-progress")
        receipt, _ = self._receipt("review", self.now - timedelta(hours=4))
        receipt["body"] += "\n<!-- agent-claim:review malformed-extra -->"
        with patch.object(github_api, "comment_pages", return_value=[receipt]):
            self.assertEqual(claim_expiry.eligible_expirations("owner/repo", [item], self.now), [])
        item["labels"].append({"name": "fix-in-progress"})
        self.assertEqual(claim_expiry.eligible_expirations("owner/repo", [item], self.now), [])

    def test_expiry_clock_must_be_timezone_aware(self):
        with self.assertRaisesRegex(ValueError, "timezone-aware"):
            claim_expiry.eligible_expirations("owner/repo", [], datetime(2026, 1, 1))

    def test_expiry_rechecks_receipt_before_invoking_claimbot(self):
        item = self._item("review-in-progress")
        original, original_match = self._receipt("review", self.now - timedelta(hours=4))
        replacement = {
            "created_at": self.now.isoformat(), "user": {"login": "github-actions[bot]"},
            "body": "<!-- agent-claim:review renewed-token-123 worker -->",
        }
        replacement_match = claim_command.RECEIPT.search(replacement["body"])
        with patch.object(github_api, "pages", return_value=[item]), \
             patch.object(command_queue, "pending_commands", return_value=[]), \
             patch.object(command_queue, "_current_run_start", return_value=self.now), \
             patch.object(claim_expiry, "_latest_receipt", side_effect=[(original, original_match),
                                                                          (replacement, replacement_match)]), \
             patch.object(claim_command, "main", return_value=0) as claim_main, \
             patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}):
            claim_expiry.expire("owner/repo")
        claim_main.assert_not_called()

    def test_pending_renewal_arriving_during_expiry_defers_to_command_queue(self):
        item = self._item("review-in-progress")
        original, original_match = self._receipt("review", self.now - timedelta(hours=4))
        source = {
            "id": 22, "created_at": self.now.isoformat(), "updated_at": self.now.isoformat(),
            "user": {"login": "worker"}, "author_association": "OWNER",
            "body": "/claim expiry-token-123",
        }
        command_match = claim_command.COMMAND.fullmatch(source["body"])
        pending = [(self.now, 22, 9, source, [source], command_match)]
        with patch.object(github_api, "pages", return_value=[item]), \
             patch.object(github_api, "api", return_value=item), \
             patch.object(command_queue, "pending_commands", side_effect=[[], pending]), \
             patch.object(command_queue, "_current_run_start", return_value=self.now), \
             patch.object(claim_expiry, "_latest_receipt", return_value=(original, original_match)), \
             patch.object(claim_command, "linked_open_pr", return_value=None), \
             patch.object(claim_command, "main", return_value=0) as claim_main, \
             patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}):
            self.assertEqual(claim_expiry.expire("owner/repo"), [])
        claim_main.assert_not_called()

    def test_expiry_requires_the_trusted_coordinator(self):
        item = self._item("review-in-progress")
        original, original_match = self._receipt("review", self.now - timedelta(hours=4))
        with patch.object(github_api, "pages", return_value=[item]), \
             patch.object(command_queue, "pending_commands", return_value=[]), \
             patch.object(claim_expiry, "_latest_receipt", return_value=(original, original_match)), \
             patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}):
            with self.assertRaisesRegex(github_api.GitHubError, "trusted governance coordinator"):
                claim_expiry.expire("owner/repo")

    def test_automatic_expiry_defers_without_a_trusted_system_principal_and_does_not_stop_reconciliation(self):
        item = self._item("review-in-progress")
        original, original_match = self._receipt("review", self.now - timedelta(hours=4))
        with patch.object(github_api, "pages", side_effect=[[item], []]), \
             patch.object(github_api, "api", return_value=item), \
             patch.object(github_api, "comment_pages", return_value=[original]), \
             patch.object(command_queue, "pending_commands", return_value=[]), \
             patch.object(command_queue, "_current_run_start", return_value=self.now), \
             patch.object(claim_expiry, "_latest_receipt", return_value=(original, original_match)), \
             patch.object(claim_command, "linked_open_pr", return_value=None), \
             patch.object(claim_command, "main", return_value=0) as claim_main, \
             patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}):
            self.assertEqual(claim_expiry.expire("owner/repo"), [])
        claim_main.assert_not_called()

    def test_manual_unlabel_cannot_be_misreported_as_automated_expiry(self):
        item = self._item("review-in-progress")
        original, original_match = self._receipt("review", self.now - timedelta(hours=4))
        with patch.object(github_api, "pages", side_effect=[[item], []]), \
             patch.object(github_api, "api", return_value=item), \
             patch.object(github_api, "comment_pages", return_value=[original]), \
             patch.object(command_queue, "pending_commands", return_value=[]), \
             patch.object(command_queue, "_current_run_start", return_value=self.now), \
             patch.object(claim_expiry, "_latest_receipt", return_value=(original, original_match)), \
             patch.object(claim_command, "linked_open_pr", return_value=None), \
             patch.object(claim_command, "main", return_value=0) as claim_main, \
             patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}):
            self.assertEqual(claim_expiry.expire("owner/repo"), [])
        claim_main.assert_not_called()


class StageGateTests(unittest.TestCase):
    def test_gate_and_review_fields_are_exact(self):
        body = marked_body()
        body = roadmap_sync.replace_region(body, "gate", f"**Stage Gate:** {TICK}awaiting-human-review{TICK}")
        self.assertEqual(stage_gate._gate(body), "awaiting-human-review")
        fields = (
            f"{stage_gate.REVIEW_META_START}\n"
            f"**Audit State:** {TICK}awaiting-approval{TICK}\n"
            f"**Audited Main SHA:** {TICK}{SHA_A}{TICK}\n"
            f"**Audit Range:** {TICK}{SHA_B}..{SHA_A}{TICK}\n"
            f"{stage_gate.REVIEW_META_END}"
        )
        self.assertEqual(stage_gate._review_fields(fields), ("awaiting-approval", SHA_A, f"{SHA_B}..{SHA_A}"))

    def test_candidate_manifest_requires_full_exact_hashes(self):
        body = (
            "<!-- zen2top-integration-candidate:start -->\n"
            f"**Integration Candidate SHA:** {TICK}{SHA_A}{TICK}\n"
            f"**Integration Candidate Base SHA:** {TICK}{SHA_B}{TICK}\n"
            f"**Integration Candidate Branch:** {TICK}candidate/stage-test{TICK}\n"
            "**Integration Candidate Workflow Run:** `12345`\n"
            f"- #49 {SHA_C}\n"
            "<!-- zen2top-integration-candidate:end -->"
        )
        self.assertEqual(stage_gate._candidate_manifest(body),
                         (SHA_A, SHA_B, "candidate/stage-test", 12345, {49: SHA_C}))
        with self.assertRaisesRegex(ValueError, "bounded integration-candidate manifest"):
            stage_gate._candidate_manifest("candidate: short")

    def test_candidate_workflow_requires_exact_run_identity_and_sha(self):
        branch = "candidate/stage-test"
        run = {
            "id": 12345, "name": "checks", "event": "workflow_dispatch",
            "status": "completed", "conclusion": "success", "head_sha": SHA_A,
            "head_branch": branch, "workflow_id": 432318237,
            "repository": {"full_name": "owner/repo"},
            "head_repository": {"full_name": "owner/repo"},
        }
        workflow = {"name": "checks", "path": ".github/workflows/ci.yml", "state": "active"}
        with patch.object(github_api, "workflow_run", return_value=(run, workflow)):
            self.assertTrue(stage_gate._candidate_run_passes("owner/repo", 12345, SHA_A, branch))
            self.assertFalse(stage_gate._candidate_run_passes("owner/repo", 12345, SHA_B, branch))
            self.assertFalse(stage_gate._candidate_run_passes("owner/repo", 12345, SHA_A, "candidate/other"))
            self.assertFalse(stage_gate._candidate_run_passes("owner/repo", 12346, SHA_A, branch))
            with patch.dict(workflow, {"path": ".github/workflows/impostor.yml"}):
                self.assertFalse(stage_gate._candidate_run_passes("owner/repo", 12345, SHA_A, branch))
        run["name"] = "other workflow"
        with patch.object(github_api, "workflow_run", return_value=(run, workflow)):
            self.assertFalse(stage_gate._candidate_run_passes("owner/repo", 12345, SHA_A, branch))

    def test_candidate_workflow_rejects_missing_or_foreign_repository_identity(self):
        branch = "candidate/stage-test"
        valid = {
            "id": 12345, "name": "checks", "event": "workflow_dispatch",
            "status": "completed", "conclusion": "success", "head_sha": SHA_A,
            "head_branch": branch, "workflow_id": 432318237,
            "repository": {"full_name": "owner/repo"},
            "head_repository": {"full_name": "owner/repo"},
        }
        workflow = {"name": "checks", "path": ".github/workflows/ci.yml", "state": "active"}
        for field in ("repository", "head_repository"):
            for identity in (None, {}, {"full_name": "fork-owner/repo"}):
                with self.subTest(field=field, identity=identity):
                    run = dict(valid)
                    if identity is None:
                        del run[field]
                    else:
                        run[field] = identity
                    with patch.object(github_api, "workflow_run", return_value=(run, workflow)):
                        self.assertFalse(stage_gate._candidate_run_passes("owner/repo", 12345, SHA_A, branch))

    def test_human_audit_requires_exactly_five_checks_and_three_real_dispositions(self):
        complete = (
            f"{stage_gate.REVIEW_CHECKLIST_START}\n" +
            "\n".join(f"- [x] {requirement}" for requirement in stage_gate.AUDIT_REQUIREMENTS) +
            f"\n{stage_gate.REVIEW_CHECKLIST_END}\n\n"
            "## Current audit findings and dispositions\nNo unresolved findings.\n\n"
            "## Current historical exception dispositions\nHistorical exceptions reviewed and accepted.\n\n"
            "## Performance and release dispositions\nBAAB and release evidence reconciled.\n"
        )
        self.assertTrue(stage_gate._audit_checklist_complete(complete))
        self.assertTrue(stage_gate._audit_sections_complete(complete))
        self.assertFalse(stage_gate._audit_checklist_complete(
            complete.replace("- [x] " + stage_gate.AUDIT_REQUIREMENTS[-1],
                             "- [ ] " + stage_gate.AUDIT_REQUIREMENTS[-1])))
        self.assertFalse(stage_gate._audit_sections_complete(complete.replace("No unresolved findings.", "Not yet recorded.")))

    def test_stage_approval_requires_owner_command_and_bot_record_for_exact_sha(self):
        body = f"{stage_gate.REVIEW_META_START}\n{stage_gate.REVIEW_META_END}\nAudit evidence"
        digest = stage_gate._audit_digest(body)
        ready = {"id": 0, "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
                 "user": {"login": "github-actions[bot]", "id": 41898282},
                 "body": f"<!-- stage-audit-ready: sha={SHA_A} audit={digest} generation=0 -->"}
        marker = f"<!-- stage-approval: {SHA_A} command=1 audit={digest} generation=0 -->"
        comments = [
            ready,
            {
                "id": 1, "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
                "user": {"login": "owner"}, "author_association": "OWNER", "body": f"/approve-stage {SHA_A}",
            },
            {"id": 2, "created_at": "2026-01-01T00:00:01Z", "updated_at": "2026-01-01T00:00:01Z",
             "user": {"login": "github-actions[bot]", "id": 41898282}, "body": marker},
        ]
        with patch.object(github_api, "comment_pages", return_value=comments):
            self.assertTrue(stage_gate._stage_approval_recorded("owner/repo", 27, SHA_A, body))
            self.assertFalse(stage_gate._stage_approval_recorded("owner/repo", 27, SHA_B, body))
        with patch.object(github_api, "comment_pages", return_value=comments[:1]):
            self.assertFalse(stage_gate._stage_approval_recorded("owner/repo", 27, SHA_A, body))

    def test_merged_partial_pr_is_not_a_completed_stage_delivery(self):
        roadmap = {
            "number": 12, "body": marked_body(),
            "labels": [{"name": "roadmap"}, {"name": "stage:active"}],
            "milestone": {"number": 3, "title": "v0.1-foundation", "state": "open"},
        }
        issue = {
            "number": 9, "state": "open", "labels": [{"name": "goal:v0.1-foundation"}],
            "milestone": {"number": 3},
        }
        partial = {
            "number": 10, "state": "closed", "merged_at": "2026-01-01T00:00:00Z",
            "merge_commit_sha": SHA_C, "head": {"sha": SHA_A}, "body": "Part of #9",
            "labels": [], "milestone": {"number": 3},
        }
        def pages(_repo, endpoint, **_kwargs):
            if endpoint.startswith("issues?"):
                return [roadmap, issue]
            if endpoint.startswith("pulls?"):
                return [partial]
            if endpoint.startswith("pulls/10/files"):
                return []
            raise AssertionError(endpoint)
        with patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "comment_pages", return_value=[]), \
             patch.object(stage_gate, "_main_sha", return_value=SHA_A), \
             patch.object(stage_gate, "_baseline_sha", return_value=SHA_B), \
             patch.object(stage_gate, "_is_ancestor", return_value=True), \
             patch.object(stage_gate, "_check_success", return_value=True), \
             patch.object(stage_gate, "peer_verification", return_value={"head": SHA_A, "verdict": "PASS"}), \
             patch.object(protected_path_review, "evaluate", return_value=(True, [], "no protected paths")):
            result = stage_gate.evaluate_stage("owner/repo", roadmap)
        self.assertFalse(result["eligible"])
        self.assertIn("open stage issue #9", result["blockers"])
        self.assertFalse(any("must link exactly one" in blocker for blocker in result["blockers"]))

    def test_open_issue_and_open_pr_block_stage_eligibility(self):
        roadmap = {
            "number": 12, "body": marked_body(),
            "labels": [{"name": "roadmap"}, {"name": "stage:active"}],
            "milestone": {"number": 3, "title": "v0.1-foundation", "state": "open"},
        }
        issue = {"number": 9, "state": "open", "labels": [{"name": "goal:v0.1-foundation"}],
                 "milestone": {"number": 3}}
        pr = {"number": 10, "state": "open", "body": "Closes #9", "labels": [], "milestone": {"number": 3}}
        def pages(_repo, endpoint, **_kwargs):
            if endpoint.startswith("issues?"):
                return [roadmap, issue]
            if endpoint.startswith("pulls?"):
                return [pr]
            if endpoint.startswith("pulls/10/files"):
                return []
            raise AssertionError(endpoint)
        with patch.object(github_api, "pages", side_effect=pages), \
             patch.object(stage_gate, "_main_sha", return_value=SHA_A), \
             patch.object(stage_gate, "_baseline_sha", return_value=SHA_B), \
             patch.object(stage_gate, "_is_ancestor", return_value=True), \
             patch.object(stage_gate, "_check_success", return_value=True):
            result = stage_gate.evaluate_stage("owner/repo", roadmap)
        self.assertFalse(result["eligible"])
        self.assertIn("open stage issue #9", result["blockers"])
        self.assertIn("open stage PR #10", result["blockers"])

    def test_fully_delivered_stage_is_only_eligible_for_human_review(self):
        roadmap = {
            "number": 12, "body": marked_body(),
            "labels": [{"name": "roadmap"}, {"name": "stage:active"}],
            "milestone": {"number": 3, "title": "v0.1-foundation", "state": "open"},
        }
        issue = {"number": 9, "state": "closed", "labels": [{"name": "goal:v0.1-foundation"}],
                 "milestone": {"number": 3}}
        pr = {"number": 10, "state": "closed", "merged_at": "2026-01-01T00:00:00Z",
              "merge_commit_sha": SHA_C, "head": {"sha": SHA_A}, "body": "Part of #9\nCloses #9",
              "labels": [], "milestone": {"number": 3}}
        def pages(_repo, endpoint, **_kwargs):
            if endpoint.startswith("issues?"):
                return [roadmap, issue]
            if endpoint.startswith("pulls?"):
                return [pr]
            if endpoint.startswith("pulls/10/files"):
                return []
            raise AssertionError(endpoint)
        with patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "comment_pages", return_value=[]), \
             patch.object(stage_gate, "_main_sha", return_value=SHA_A), \
             patch.object(stage_gate, "_baseline_sha", return_value=SHA_B), \
             patch.object(stage_gate, "_is_ancestor", return_value=True), \
             patch.object(stage_gate, "_check_success", return_value=True), \
             patch.object(stage_gate, "peer_verification", return_value={"head": SHA_A, "verdict": "PASS"}), \
             patch.object(protected_path_review, "evaluate", return_value=(True, [], "no protected paths")):
            result = stage_gate.evaluate_stage("owner/repo", roadmap)
        self.assertTrue(result["eligible"])
        self.assertEqual(stage_gate._gate(roadmap["body"]), "active")


class RepositoryPolicyTests(unittest.TestCase):
    def test_only_complete_branch_protection_matches(self):
        self.assertTrue(repo_policy._protection_match(repo_policy.BRANCH_PROTECTION))
        partial = dict(repo_policy.BRANCH_PROTECTION)
        partial["required_status_checks"] = {"strict": False, "contexts": ["verify"]}
        self.assertFalse(repo_policy._protection_match(partial))

    def test_native_auto_merge_is_not_enabled_by_partial_policy(self):
        settings = dict(repo_policy.REPOSITORY_SETTINGS)
        self.assertTrue(repo_policy._settings_match(settings))
        settings["allow_auto_merge"] = False
        self.assertFalse(repo_policy._settings_match(settings))

    def test_local_apply_requires_verified_repository_admin_from_gh_session(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": False,
                     "permissions": {"admin": False}}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
             patch.object(github_api, "api", return_value=repo_data) as api, \
             patch.object(repo_policy, "_get_protection", return_value=None), \
             patch.object(github_api, "pages", return_value=[]), \
             patch.object(repo_policy, "_check_contexts", return_value=(True, "checks observed")):
            with self.assertRaisesRegex(ValueError, "verified repository Administration permission"):
                repo_policy.configure("owner/repo", apply=True, verify_pr=1)
        self.assertEqual(api.call_count, 1)

    def test_active_rulesets_require_manual_reconciliation_before_apply(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": False,
                     "permissions": {"admin": True}}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
             patch.object(github_api, "api", return_value=repo_data) as api, \
             patch.object(repo_policy, "_get_protection", return_value=None), \
             patch.object(github_api, "pages", return_value=[{"id": 7, "target": "branch", "enforcement": "active"}]):
            with self.assertRaisesRegex(ValueError, "active repository rulesets"):
                repo_policy.configure("owner/repo", apply=True, verify_pr=1)
        self.assertFalse(any(call.kwargs.get("method") in {"PUT", "PATCH", "DELETE"}
                             for call in api.call_args_list))


class AutoMergeTests(unittest.TestCase):
    def _authorization_comments(self):
        digest = hashlib.sha256(f"49:{SHA_C}".encode()).hexdigest()
        marker = (
            f"<!-- zen2top-stage-batch: candidate={SHA_A} base={SHA_B} "
            f"branch=candidate/stage-test run=12345 manifest={digest} command=1 -->"
        )
        return [
            {
                "id": 1, "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
                "user": {"login": "owner"}, "author_association": "OWNER", "body": f"/authorize-batch {SHA_A}",
            },
            {
                "id": 2, "created_at": "2026-01-01T00:00:01Z", "user": {"login": "github-actions[bot]", "id": 41898282},
                "body": f"PR #49 `{SHA_C}`\n{marker}",
            },
        ]

    def test_batch_authorization_requires_owner_command_and_manifest_integrity(self):
        comments = self._authorization_comments()
        roadmap = {"number": 12}
        with patch.object(github_api, "comment_pages", return_value=comments):
            auth = auto_merge.load_authorization("owner/repo", roadmap)
        self.assertEqual(auth["candidate"], SHA_A)
        self.assertEqual(auth["base"], SHA_B)
        self.assertEqual(auth["manifest"], {49: SHA_C})
        comments.append({
            "id": 3, "created_at": "2026-01-01T00:00:02Z", "updated_at": "2026-01-01T00:00:02Z", "user": {"login": "owner"},
            "author_association": "OWNER", "body": f"/revoke-batch {SHA_A}",
        })
        with patch.object(github_api, "comment_pages", return_value=comments):
            self.assertIsNone(auto_merge.load_authorization("owner/repo", roadmap))
            self.assertEqual(auto_merge.load_authorization("owner/repo", roadmap, include_revoked=True)["candidate"], SHA_A)

    def test_batch_authorization_rejects_malformed_latest_bot_record(self):
        comments = self._authorization_comments()
        comments.append({
            "id": 3, "created_at": "2026-01-01T00:00:02Z", "user": {"login": "github-actions[bot]", "id": 41898282},
            "body": "<!-- zen2top-stage-batch: malformed -->",
        })
        with patch.object(github_api, "comment_pages", return_value=comments):
            with self.assertRaisesRegex(ValueError, "malformed or ambiguous"):
                auto_merge.load_authorization("owner/repo", {"number": 12})

    def test_revocation_disables_native_auto_merge_before_removing_label(self):
        active = {"number": 49, "state": "open", "auto_merge": {"enabled_at": "2026-01-01T00:00:00Z"},
                  "labels": [{"name": "stage-batch-authorized"}]}
        disabled = {"number": 49, "state": "open", "auto_merge": None,
                    "labels": [{"name": "stage-batch-authorized"}]}
        with patch.object(github_api, "api", side_effect=[active, disabled]), patch.object(github_api, "gh") as gh:
            auto_merge._remove_authorization("owner/repo", 49)
        self.assertEqual(gh.call_args_list[0].args, ("pr", "merge", "49", "--disable-auto", "-R", "owner/repo"))
        self.assertEqual(gh.call_args_list[1].args,
                         ("api", "--method", "DELETE", "repos/owner/repo/issues/49/labels/stage-batch-authorized"))
        with patch.object(github_api, "api", side_effect=[active, active]), \
             patch.object(github_api, "gh", side_effect=github_api.GitHubError("denied")) as gh:
            with self.assertRaises(github_api.GitHubError):
                auto_merge._remove_authorization("owner/repo", 49)
        self.assertEqual(gh.call_count, 1)

    def test_merged_partial_pr_may_reference_an_open_issue_but_cannot_close_it(self):
        pr = {
            "number": 10, "state": "closed", "merged_at": "2026-01-01T00:00:00Z",
            "merge_commit_sha": SHA_B, "head": {"sha": SHA_A}, "base": {"ref": "main"},
            "body": "Part of #9", "labels": [],
        }
        issue = {
            "number": 9, "state": "open", "milestone": {"number": 3},
            "labels": [{"name": "goal:v0.1-foundation"}],
        }
        auth = {"candidate": SHA_C}
        with patch.object(github_api, "api", return_value=issue), \
             patch.object(github_api, "comment_pages", return_value=[]), \
             patch.object(auto_merge, "_check_passes", return_value=(True, "checks pass")), \
             patch.object(auto_merge, "peer_verification", return_value=object()), \
             patch.object(auto_merge.protected_path_review, "evaluate", return_value=(True, [], "no protected paths")), \
             patch.object(auto_merge, "_contains", return_value=True):
            passed, detail = auto_merge._validate_pr(
                "owner/repo", pr, SHA_A, auth, SHA_C, [SHA_B],
                {"number": 3}, "goal:v0.1-foundation",
            )
        self.assertTrue(passed, detail)


class WorkflowContractTests(unittest.TestCase):
    def test_event_workflows_serialize_without_cancelling_active_reconciliation(self):
        source = (ROOT / ".github/workflows/governance-status-publisher.yml").read_text(encoding="utf-8")
        # Both mutually exclusive jobs share the same lock. Skipped event
        # jobs cannot replace a queued owner maintenance job.
        self.assertEqual(source.count("group: agent-queue-claims"), 2)
        self.assertEqual(source.count("cancel-in-progress: false"), 2)
        self.assertNotRegex(source, r"(?m)^concurrency:")
        self.assertIn("persist-credentials: false", source)
        self.assertIn('cron: "*/5 * * * *"', source)
        for module in ("command_queue", "claim_expiry", "stage_gate", "roadmap_sync",
                       "protected_path_review", "auto_merge"):
            self.assertIn(f"scripts.governance.{module}", source)
        self.assertIn("workflow_run:", source)
        self.assertIn("issue_comment:", source)
        bootstrap = source.index("if: inputs.bootstrap_current_stage == true")
        retirements = source.index("Complete pending stage retirements before ClaimBot commands")
        queue = source.index("Recover every durable ClaimBot command")
        expiry = source.index("Fail closed on stale claims without a trusted system-expiry principal")
        stage = source.index("Recover owner commands and reconcile stage eligibility")
        roadmap = source.index("Reconcile the live Roadmap")
        self.assertLess(bootstrap, retirements)
        self.assertLess(retirements, queue)
        self.assertLess(queue, expiry)
        self.assertLess(expiry, stage)
        self.assertLess(stage, roadmap)
        self.assertIn("run: python -m scripts.governance.roadmap_sync --bootstrap-current-stage", source)

    def test_auto_merge_and_protected_path_workflows_use_trusted_base_code(self):
        publisher = (ROOT / ".github/workflows/governance-status-publisher.yml").read_text(encoding="utf-8")
        self.assertIn("pull_request_target:", publisher)
        self.assertIn("ref: main", publisher)
        self.assertEqual(auto_merge.BATCH_STATUS, "stage-batch-authorization")
        self.assertRegex(publisher, r"(?m)^  contents: read$")
        self.assertNotRegex(publisher, r"(?m)^\s+contents: write$")
        self.assertNotRegex(publisher, r"(?m)^\s+statuses: write\s*$")
        self.assertIn("environment: governance-status-publisher", publisher)
        self.assertIn("GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY", publisher)
        self.assertIn("GOVERNANCE_STATUS_PUBLISHER_APP_ID", publisher)
        self.assertIn("GOVERNANCE_STATUS_PUBLISHER_BOT_LOGIN", publisher)
        self.assertIn("GOVERNANCE_STATUS_PUBLISHER_BOT_USER_ID", publisher)
        self.assertIn("python -m scripts.governance.auto_merge", publisher)
        fallback = publisher.split("Fail closed and clear pending native requests after publisher failure", 1)[1]
        self.assertIn("set +e", fallback)
        self.assertIn("GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY", fallback)
        self.assertIn("protected_path_status=$?", fallback)
        self.assertIn("auto_merge_status=$?", fallback)
        self.assertLess(fallback.index("protected_path_status=$?"), fallback.index("auto_merge_status=$?"))
        self.assertIn("python -m scripts.governance.protected_path_review --all-open --publish-status", fallback)
        self.assertIn("python -m scripts.governance.auto_merge --disable-batch", fallback)
        self.assertNotIn("python -m scripts.governance.auto_merge --refresh-batch", fallback)
        for workflow in (ROOT / ".github" / "workflows").glob("*.yml"):
            if workflow.name != "governance-status-publisher.yml":
                self.assertNotRegex(workflow.read_text(encoding="utf-8"), r"(?m)^\s+statuses: write\s*$")

    def test_write_enabled_pr_workflows_execute_only_trusted_main_code(self):
        workflows = ROOT / ".github" / "workflows"
        for name in ("overlap-note.yml", "pr-labels.yml"):
            source = (workflows / name).read_text(encoding="utf-8")
            self.assertIn("pull_request_target:", source, name)
            self.assertIn("branches: [main]", source, name)
            self.assertIn("ref: main", source, name)
            self.assertIn("persist-credentials: false", source, name)
            self.assertNotRegex(source, r"(?m)^\s*pull_request:\s*$", name)
        write_permission = re.compile(r"(?m)^\s+(?:contents|issues|pull-requests|checks|statuses|actions|administration):\s*write\s*$")
        for workflow in workflows.glob("*.yml"):
            source = workflow.read_text(encoding="utf-8")
            if re.search(r"(?m)^\s*pull_request(?:_review(?:_comment)?)?:\s*$", source) and write_permission.search(source):
                self.fail(f"{workflow.name} executes PR-controlled workflow YAML with a write permission")
            if re.search(r"(?m)^\s*pull_request_target:", source) and write_permission.search(source):
                self.assertIn("ref: main", source, workflow.name)
                self.assertIn("persist-credentials: false", source, workflow.name)

    def test_review_event_signal_only_wakes_main_coordinator(self):
        workflows = ROOT / ".github/workflows"
        signal = (workflows / "governance-review-signal.yml").read_text(encoding="utf-8")
        publisher = (workflows / "governance-status-publisher.yml").read_text(encoding="utf-8")
        self.assertIn("name: Governance review event signal", signal)
        self.assertIn("pull_request_review:\n    types: [submitted, edited, dismissed]", signal)
        self.assertIn("pull_request_review_comment:\n    types: [created, edited, deleted]", signal)
        self.assertRegex(signal, r"(?m)^permissions: \{\}$")
        self.assertEqual(re.findall(r"(?m)^\s*- run: (.+)$", signal), ['"true"'])
        self.assertNotRegex(signal, r"(?m)^\s*(?:-\s+)?(?:uses|environment|env|permissions|with|outputs):\s*[^\n]*\S(?<!\{\})$")
        self.assertNotIn("${{", signal)
        self.assertNotRegex(publisher, r"(?m)^\s*pull_request_review(?:_comment)?:\s*$")
        self.assertIn("workflows: [checks, pr-check, Governance review event signal]", publisher)
        self.assertIn("types: [completed]", publisher)
        self.assertIn("github.ref == 'refs/heads/main' &&", publisher)
        self.assertIn("github.workflow_ref == format('{0}/.github/workflows/governance-status-publisher.yml@refs/heads/main', github.repository) &&", publisher)
        self.assertIn("(github.event_name != 'workflow_dispatch' ||", publisher)
        self.assertIn("(github.actor == github.repository_owner && github.triggering_actor == github.repository_owner))", publisher)
        self.assertNotIn("github.event.workflow_run.", publisher)
        self.assertNotIn("download-artifact", publisher)

    def test_release_build_is_read_only_and_trusted_publisher_never_executes_artifacts(self):
        workflows = ROOT / ".github" / "workflows"
        build = (workflows / "release.yml").read_text(encoding="utf-8")
        publisher = (workflows / "release-publish.yml").read_text(encoding="utf-8")
        ci = (workflows / "ci.yml").read_text(encoding="utf-8")
        stale = (workflows / "stale.yml").read_text(encoding="utf-8")
        retired_claim = (workflows / "claim-command.yml").read_text(encoding="utf-8")

        self.assertRegex(ci, r"(?m)^\s+workflow_dispatch:\s*$")
        self.assertNotRegex(stale, r"(?m)^\s+workflow_dispatch:\s*$")
        self.assertNotRegex(retired_claim, r"(?m)^\s+workflow_dispatch:\s*$")
        self.assertRegex(retired_claim, r"(?m)^on:\n  workflow_call:\s*$")

        self.assertRegex(build, r"(?m)^on:\n  workflow_dispatch:")
        self.assertNotRegex(build, r"(?m)^  push:")
        self.assertIn("github.actor == github.repository_owner && github.triggering_actor == github.repository_owner", build)
        self.assertIn("environment: release-build", build)
        self.assertNotRegex(build, r"(?m)^\s+secrets:")
        self.assertNotRegex(build, r"\$\{\{\s*secrets\.")
        self.assertIn("required: true", build)
        self.assertIn("type: boolean", build)
        self.assertIn("contents: read", build)
        self.assertIn("issues: read", build)
        permission_block = re.search(r"(?ms)^permissions:\n((?:  [a-z-]+:\s*[a-z]+\s*\n)+)", build)
        self.assertIsNotNone(permission_block)
        self.assertEqual(
            dict(re.findall(r"(?m)^  ([a-z-]+):\s*([a-z]+)\s*$", permission_block.group(1))),
            {"contents": "read", "issues": "read"},
        )
        self.assertNotIn("gh release upload", build)
        self.assertNotIn("gh release create", build)
        self.assertIn("git merge-base --is-ancestor $tagSha $env:GITHUB_SHA", build)
        self.assertIn("tag_sha = $env:RELEASE_TAG_SHA", build)
        self.assertLess(build.index("git merge-base --is-ancestor $tagSha $env:GITHUB_SHA"),
                        build.index("cargo build --release"))

        self.assertIn("workflow_run:", publisher)
        self.assertIn("workflows: [release]", publisher)
        self.assertIn("ref: main", publisher)
        self.assertIn("persist-credentials: false", publisher)
        self.assertIn("contents: write", publisher)
        self.assertIn("actions: read", publisher)
        self.assertIn("github.event.workflow_run.conclusion == 'success'", publisher)
        self.assertIn("github.event.workflow_run.event == 'workflow_dispatch'", publisher)
        self.assertIn("github.event.workflow_run.head_branch == 'main'", publisher)
        self.assertIn("github.event.workflow_run.actor.login == github.repository_owner", publisher)
        self.assertIn("github.event.workflow_run.triggering_actor.login == github.repository_owner", publisher)
        self.assertIn("github.event.workflow_run.repository.full_name == github.repository", publisher)
        self.assertIn("github.event.workflow_run.head_repository.full_name == github.repository", publisher)
        self.assertIn("github.event.workflow_run.path == '.github/workflows/release.yml'", publisher)
        self.assertIn('run.get("path") != ".github/workflows/release.yml"', publisher)
        self.assertIn('workflow.get("id") != run.get("workflow_id")', publisher)
        self.assertIn('run.get("event") != "workflow_dispatch"', publisher)
        self.assertIn('run.get("head_branch") != "main"', publisher)
        self.assertIn('head_repository.get("full_name") != repo', publisher)
        self.assertIn('triggering_actor.get("login") != os.environ["REPOSITORY_OWNER"]', publisher)
        self.assertIn("repository-owner initiated source run and rerun", publisher)
        self.assertIn('metadata.get("event") != "workflow_dispatch"', publisher)
        self.assertIn("resolved_tag_sha != tag_sha", publisher)
        self.assertIn('["git", "merge-base", "--is-ancestor", tag_sha, target]', publisher)
        self.assertIn('["git", "merge-base", "--is-ancestor", tag_sha, "origin/main"]', publisher)
        self.assertIn('["git", "merge-base", "--is-ancestor", target, "origin/main"]', publisher)
        self.assertIn("SHA256SUMS", publisher)
        self.assertIn("if: env.RELEASE_DRY_RUN == 'false'", publisher)
        self.assertNotIn("cargo build", publisher)
        self.assertNotIn("scripts/ci.py", publisher)

    def test_owner_only_governance_bootstrap_rejects_non_owner_reruns(self):
        source = (ROOT / ".github" / "workflows" / "governance-status-publisher.yml").read_text(encoding="utf-8")
        self.assertIn("inputs.bootstrap_current_stage != true", source)
        self.assertIn("github.actor == github.repository_owner", source)
        self.assertIn("github.triggering_actor == github.repository_owner", source)

    def test_owner_maintenance_is_default_off_and_cannot_publish_or_authorize_merges(self):
        source = (ROOT / ".github/workflows/governance-status-publisher.yml").read_text(encoding="utf-8")
        normal, maintenance = source.split("\n  maintenance:\n", 1)
        self.assertIn("vars.GOVERNANCE_ROLLOUT_MODE == 'active'", normal)
        self.assertIn("inputs.maintenance_only != true && inputs.release_abandoned_closed_claims != true", normal)
        self.assertIn("vars.GOVERNANCE_ROLLOUT_MODE == 'maintenance'", maintenance)
        self.assertIn("github.event_name == 'workflow_dispatch' && inputs.maintenance_only == true", maintenance)
        self.assertIn("github.actor == github.repository_owner && github.triggering_actor == github.repository_owner", maintenance)
        self.assertNotIn("environment:", maintenance)
        self.assertNotIn("secrets.", maintenance)
        self.assertNotIn("scripts.governance.auto_merge", maintenance)
        self.assertNotIn("scripts.governance.protected_path_review", maintenance)
        self.assertNotIn("scripts.governance.stage_gate", maintenance)
        self.assertNotIn("actions: write", maintenance)
        self.assertIn("if: inputs.release_abandoned_closed_claims == true", maintenance)
        self.assertLess(maintenance.index("abandoned_claims --preflight"), maintenance.index("command_queue --recover"))

    def test_required_governance_suite_is_part_of_ci_hygiene(self):
        source = (ROOT / "scripts" / "ci.py").read_text(encoding="utf-8")
        self.assertIn('"test_governance_automation"', source)
        self.assertIn('"test_governance_stage"', source)
        self.assertIn('"test_governance_security"', source)
        self.assertIn('"test_governance_command_queue"', source)


if __name__ == "__main__":
    unittest.main()
