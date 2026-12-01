"""Regression coverage for Roadmap routing and real ClaimBot release evidence."""
from __future__ import annotations

from copy import deepcopy
from datetime import datetime, timedelta, timezone
import hashlib
from pathlib import Path
from subprocess import CompletedProcess
import sys
import unittest
from unittest.mock import patch

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from scripts.gh_ci import claim_command
from scripts.governance import claim_expiry, github_api, pr_evidence, roadmap_sync

HEAD = "a" * 40
BASE = "b" * 40
GOAL = "goal:v0.1-foundation"
REPO = "owner/repo"
BOT = {"login": github_api.GITHUB_ACTIONS_BOT_LOGIN, "id": github_api.GITHUB_ACTIONS_BOT_ID}
ACTOR = {"login": "owner"}
NOW = datetime(2026, 1, 1, tzinfo=timezone.utc)


def stamp(seconds):
    return (NOW + timedelta(seconds=seconds)).isoformat()


def comment(seconds, body, *, bot=False):
    return {"id": seconds, "created_at": stamp(seconds), "updated_at": stamp(seconds),
            "body": body, "user": BOT if bot else ACTOR,
            "author_association": "NONE" if bot else "OWNER"}


def grant(role, token, seconds):
    return comment(seconds, f"🤖 Agent: ClaimBot | Claim granted\n<!-- agent-claim:{role} {token} owner -->",
                   bot=True)


def release_run(seconds, run_id=41):
    return {"id": run_id, "workflow_id": 4321, "run_attempt": 1, "event": "schedule", "conclusion": "success",
            "path": ".github/workflows/governance-status-publisher.yml", "head_branch": "main",
            "repository": {"full_name": REPO}, "head_sha": HEAD, "actor": BOT,
            "created_at": stamp(seconds), "run_started_at": stamp(seconds + 1), "updated_at": stamp(seconds + 5)}


def command_job(run, *, name="reconcile", begin=None, end=None, conclusion="success", attempt=1):
    begin = begin or run["run_started_at"]
    end = end or run["updated_at"]
    return {"id": run["id"] * 10 + attempt, "run_id": run["id"], "run_attempt": attempt,
            "head_sha": run["head_sha"], "name": name, "status": "completed", "conclusion": conclusion,
            "started_at": begin, "completed_at": end,
            "steps": [{"name": ("Recover every durable ClaimBot command" if name == "reconcile"
                                else "Reconcile commands without authorizing any merge"),
                       "status": "completed", "conclusion": conclusion, "started_at": begin, "completed_at": end}]}


def processed(seconds, source):
    digest = hashlib.sha256(source["body"].encode("utf-8")).hexdigest()
    return comment(seconds, f"<!-- governance-command-processed: source={source['id']} digest={digest} -->", bot=True)


def started(seconds, source):
    digest = hashlib.sha256(source["body"].encode("utf-8")).hexdigest()
    command = claim_command.COMMAND.fullmatch(source["body"])[1]
    return comment(seconds, f"<!-- governance-command-started: source={source['id']} digest={digest} command={command} -->",
                   bot=True)


def removal(role, seconds, *, bot=True):
    return {"event": "unlabeled", "label": {"name": f"{role}-in-progress"},
            "actor": BOT if bot else ACTOR, "created_at": stamp(seconds)}


def issue():
    return {"number": 8, "state": "open", "milestone": {"number": 3},
            "labels": [{"name": GOAL}, {"name": "ready"}], "body": ""}


def pr(*labels):
    fence = chr(96) * 3
    return {"number": 7, "state": "open", "title": "Fix issue", "draft": False,
            "milestone": {"number": 3}, "head": {"sha": HEAD, "ref": "feat/fix"},
            "base": {"sha": BASE, "ref": "main"}, "user": ACTOR, "changed_files": 1,
            "labels": [{"name": name} for name in (GOAL, *labels)],
            "body": ("Closes #8\nImplementation session: implementation-123 (original).\n"
                     "Fix session: fix-session-123 (latest fix).\n\n## Self-check\n"
                     f"{fence}pr-ready\ncommit: {HEAD}\nbase: {BASE}\n"
                     f"dirty: false\noverall: PASS\n{fence}\n")}


def checks():
    return [{"name": name, "head_sha": HEAD, "app": {"id": github_api.GITHUB_ACTIONS_APP_ID},
             "status": "completed", "conclusion": "success", "id": index,
             "created_at": stamp(50)}
            for index, name in enumerate(("verify", "pr-check"), 1)]


def board(*, marked=True):
    body = (
        "# Roadmap: v0.1-foundation\n"
        "**Stage Gate:** `active`\n"
        "**Stage / Goal Label:** `goal:v0.1-foundation`\n"
        f"**Baseline Commit / Tag:** `{BASE}`\n"
        "**Human Stage Review Issue:** none\n"
        "**Last Architect Sync (UTC):** 2026-01-01\n"
        "\n## 1. Review\n\n| PR | Issue |\n| --- | --- |\n| #7 | #8 |\n"
        "\nHuman prose after queue.\n\n| Setting | Value |\n| --- | --- |\n| flag | true |\n"
        "\n## 2. Fix\n\n| PR | Issue |\n| --- | --- |\n"
        "\n## 3. Implement\n\n| Issue | Status |\n| --- | --- |\n"
        "\n## 4. Completed\n\n| Issue | PR | Outcome |\n| --- | --- | --- |\n"
        "\n## 5. Waiting\n\nHuman evidence.\n"
    )
    return roadmap_sync.bootstrap_markers(body) if marked else body


class RoutingRegressionTests(unittest.TestCase):
    def test_marker_bootstrap_preserves_nonqueue_table_and_rejects_stray_claim_rows(self):
        body = board()
        self.assertIn("Human prose after queue.\n\n| Setting | Value |\n| --- | --- |\n| flag | true |", body)
        self.assertIn("Section 1: | #7 | #8 |", body)
        self.assertFalse(claim_command.queue_contains(body, "review", "7"))
        start, end = roadmap_sync.marker_pair("section-1")
        stray = body.replace(end, end + "\n| #99 | stale claim |")
        with self.assertRaisesRegex(ValueError, "claimable rows outside"):
            roadmap_sync.required_markers_present(stray)
        nested = body.replace(start, start + "\n<!-- zen2top-roadmap:gate:start -->")
        with self.assertRaisesRegex(ValueError, "nested"):
            roadmap_sync.replace_region(nested, "section-1", "safe")

    def test_fix_release_moves_actual_roadmap_row_to_review_then_rejection_moves_to_fix(self):
        current = pr("changes-requested")
        comments = [
            grant("fix", "fix-session-123", 1),
            comment(2, f"🤖 Agent: Fix Worker\nFix session: fix-session-123\nHead: {HEAD}"),
            comment(3, "/unclaim fix-session-123"),
        ]
        comments.extend([started(5, comments[-1]), processed(7, comments[-1])])
        # A later comment from another maintainer wakes the durable queue.
        # Its release of the original fix command still restores review routing.
        runs = [{**release_run(4), "event": "issue_comment", "actor": {"login": "another-maintainer"}}]
        timeline = [removal("fix", 6)]

        def pages(_repo, endpoint, **_kwargs):
            if endpoint.endswith("/files?per_page=100"):
                return [{"filename": "src/a.rs"}]
            if endpoint.endswith("/timeline?per_page=100"):
                return timeline
            if endpoint.startswith("actions/workflows/governance-status-publisher.yml/runs"):
                return runs
            if endpoint.startswith("actions/workflows/claim-command.yml/runs"):
                return []
            if "/jobs?" in endpoint:
                run_id = int(endpoint.split("/")[2])
                return [command_job(run) for run in runs if run["id"] == run_id]
            raise AssertionError(endpoint)

        def reconcile():
            labels, _ = roadmap_sync.reconcile_pr_labels(REPO, current, apply=False)
            current["labels"] = [{"name": name} for name in labels]
            rows = roadmap_sync.build_rows(REPO, 3, [issue()], [current], goal_label=GOAL,
                                           main_sha=BASE, retired_issue_shas={})
            result = board()
            for key, value in rows.items():
                result = roadmap_sync.replace_region(result, key, value)
            return result

        with patch.object(github_api, "comment_pages", return_value=comments), \
             patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "check_runs", return_value=checks()):
            result = reconcile()
            self.assertTrue(claim_command.queue_contains(result, "review", "7"))
            self.assertFalse(claim_command.queue_contains(result, "fix", "7"))
            self.assertIn("needs-review", github_api.labels(current))
            self.assertEqual(reconcile(), result)
            comments.extend([
                grant("review", "review-session-123", 10),
                comment(11, f"🤖 Agent: Peer Verifier\nVerification: CHANGES_REQUESTED\nHead: {HEAD}\nSession: review-session-123"),
                comment(12, "/unclaim review-session-123"),
            ])
            comments.extend([started(14, comments[-1]), processed(16, comments[-1])])
            runs.append({**release_run(13, 42), "event": "workflow_run"})
            timeline.append(removal("review", 15))
            result = reconcile()
            self.assertFalse(claim_command.queue_contains(result, "review", "7"))
            self.assertTrue(claim_command.queue_contains(result, "fix", "7"))
            self.assertIn("changes-requested", github_api.labels(current))

    def test_peer_review_routing_does_not_wait_for_protected_path_disposition(self):
        for label, peer_pass in (("needs-review", None), ("agent-verified", object())):
            with self.subTest(label=label):
                current = pr(label)
                with patch.object(github_api, "comment_pages", return_value=[]), \
                     patch.object(github_api, "check_runs", return_value=checks()), \
                     patch.object(roadmap_sync, "_current_ready_evidence", return_value=True), \
                     patch.object(roadmap_sync.pr_evidence, "peer_verification", return_value=peer_pass), \
                     patch.object(roadmap_sync.pr_evidence, "peer_changes_requested", return_value=None), \
                     patch.object(roadmap_sync.pr_evidence, "fix_completion", return_value=None):
                    labels, _ = roadmap_sync.reconcile_pr_labels(REPO, current, apply=False)
                self.assertIn(label, labels)

                if label == "needs-review":
                    def pages(_repo, endpoint, **_kwargs):
                        if endpoint == "pulls/7/files?per_page=100":
                            return [{"filename": "scripts/governance.py"}]
                        raise AssertionError(endpoint)

                    with patch.object(github_api, "comment_pages", return_value=[]), \
                         patch.object(github_api, "pages", side_effect=pages), \
                         patch.object(github_api, "check_runs", return_value=checks()):
                        rows = roadmap_sync.build_rows(
                            REPO, 3, [issue()], [current], goal_label=GOAL,
                            main_sha=BASE, retired_issue_shas={},
                        )
                    body = roadmap_sync.replace_region(board(), "section-1", rows["section-1"])
                    self.assertTrue(claim_command.queue_contains(body, "review", "7"))

    def test_changes_requested_pr_is_fix_claimable_before_fix_reservation(self):
        current = pr("changes-requested")

        def pages(_repo, endpoint, **_kwargs):
            if endpoint == "pulls/7/files?per_page=100":
                return [{"filename": "scripts/governance.py"}]
            raise AssertionError(endpoint)

        with patch.object(github_api, "comment_pages", return_value=[]), \
             patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "check_runs", return_value=checks()):
            rows = roadmap_sync.build_rows(
                REPO, 3, [issue()], [current], goal_label=GOAL,
                main_sha=BASE, retired_issue_shas={},
            )

        body = roadmap_sync.replace_region(board(), "section-2", rows["section-2"])
        self.assertIn("awaiting fix claim", rows["section-2"])
        self.assertTrue(claim_command.queue_contains(body, "fix", "7"))

    def test_stale_head_check_cannot_route_review(self):
        stale = checks()
        stale[0]["head_sha"] = BASE
        with patch.object(github_api, "check_runs", return_value=stale):
            self.assertEqual(roadmap_sync._pr_checks_state(REPO, HEAD), "pending")
        self.assertTrue(roadmap_sync._current_ready_evidence(pr("needs-review"), BASE))
        self.assertFalse(roadmap_sync._current_ready_evidence(pr("needs-review"), HEAD))

    def test_baseline_requires_unique_resolvable_ancestor(self):
        body = board()
        with self.assertRaisesRegex(ValueError, "missing or ambiguous"):
            roadmap_sync._validate_baseline(body + f"\n**Baseline Commit / Tag:** {HEAD}\n", BASE)
        with patch.object(roadmap_sync.subprocess, "run",
                          return_value=CompletedProcess([], 0, stdout=HEAD + "\n")), \
             patch.object(roadmap_sync, "_is_ancestor", return_value=False):
            with self.assertRaisesRegex(ValueError, "known ancestor"):
                roadmap_sync._validate_baseline(body, BASE)

    def test_human_board_edit_during_reconciliation_prevents_body_write(self):
        original = {"number": 12, "state": "open", "body": board(),
                    "labels": [{"name": "roadmap"}, {"name": "stage:active"}],
                    "milestone": {"number": 3, "title": "v0.1-foundation", "state": "open"}}
        edited = {**original, "body": original["body"] + "\nConcurrent maintainer note."}
        board_reads = iter(([original], [edited]))

        def pages(_repo, endpoint, **_kwargs):
            if endpoint.startswith("issues?state=open"):
                return next(board_reads)
            if endpoint.startswith("issues?state=all"):
                return [original]
            if endpoint.startswith("pulls?state=all"):
                return []
            raise AssertionError(endpoint)

        with patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "gh") as gh, \
             patch.object(roadmap_sync, "_main_sha", return_value=BASE), \
             patch.object(roadmap_sync, "_validate_baseline"):
            with self.assertRaisesRegex(ValueError, "Roadmap body, active identity or milestone changed"):
                roadmap_sync.sync(REPO)
            gh.assert_not_called()

    def test_pending_receipt_without_claim_label_is_not_review_claimable(self):
        current = pr("needs-review")
        comments = [comment(1, "<!-- agent-claim-pending:review review-session-123 owner -->", bot=True)]
        with patch.object(github_api, "comment_pages", return_value=comments):
            rows = roadmap_sync.build_rows(REPO, 3, [issue()], [current], goal_label=GOAL,
                                           main_sha=BASE, retired_issue_shas={})
        self.assertNotIn("#7", rows["section-1"])
        self.assertNotIn("#7", rows["section-2"])
        self.assertIn("latest ClaimBot review receipt is pending", rows["waiting-snapshot"])


class MilestoneBootstrapTests(unittest.TestCase):
    def setUp(self):
        self.milestone = {"number": 3, "title": "v0.1-foundation", "state": "open"}
        self.milestones = []
        self.roadmap = self.item(12, "roadmap", "stage:active", "tracker",
                                 body=board().replace("**Human Stage Review Issue:** none",
                                                      "**Human Stage Review Issue:** #27 (Audit State: invalidated)"))
        self.review = self.item(27, "stage-gate", "human-review")
        self.delivery = self.item(75, GOAL, "ready")
        self.unrelated = self.item(90, "stage-gate", "tracker", GOAL)
        self.issues = [self.roadmap, self.review, self.delivery, self.unrelated,
                       self.item(8, GOAL, state="closed"), self.item(91)]
        self.prs = [
            self.item(24, body="Part of #12", state="closed"),
            {**self.item(68, body="Part of #27"), "draft": True},
            self.item(76, body="Closes #75"),
            self.item(92, body="Part of #90"),
            self.item(93, body="Part of #91"),
            self.item(94, GOAL),
        ]
        self.writes = []
        self.fail_edit = None

    @staticmethod
    def item(number, *labels, body="", state="open"):
        return {"number": number, "state": state, "body": body, "milestone": None,
                "labels": [{"name": label} for label in labels]}

    def bootstrap(self, roadmap=None):
        def pages(_repo, endpoint):
            return deepcopy({
                "milestones?state=all&per_page=100": self.milestones,
                "issues?state=all&per_page=100": self.issues,
                "pulls?state=all&per_page=100": self.prs,
            }[endpoint])

        def api(_repo, endpoint, **kwargs):
            if endpoint == "milestones":
                self.assertEqual(kwargs, {"method": "POST", "fields": {
                    "title": self.milestone["title"], "state": "open"}})
                self.writes.append(("milestones", "create"))
                self.milestones.append(deepcopy(self.milestone))
                return deepcopy(self.milestone)
            self.assertEqual(endpoint, "issues/12")
            return deepcopy(self.roadmap)

        def gh(kind, action, number, *args):
            self.assertEqual(action, "edit")
            self.assertEqual(args, ("-R", REPO, "--milestone", self.milestone["title"]))
            key = kind, int(number)
            if key == self.fail_edit:
                raise github_api.GitHubError("simulated network failure")
            self.writes.append(key)
            items = self.issues if kind == "issue" else self.prs
            next(item for item in items if item["number"] == int(number))["milestone"] = deepcopy(self.milestone)

        with patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "api", side_effect=api), \
             patch.object(github_api, "gh", side_effect=gh), \
             patch.object(roadmap_sync, "goals_stage_identity", return_value=(self.milestone["title"], GOAL)):
            return roadmap_sync.bootstrap_milestone(REPO, deepcopy(roadmap or self.roadmap))

    def assert_no_writes(self, pattern):
        with self.assertRaisesRegex(ValueError, pattern):
            self.bootstrap()
        self.assertEqual(self.writes, [])

    def test_explicit_metadata_and_linked_prs_share_stage_membership(self):
        # Live omission: merged #24 linked the active Roadmap #12 and draft
        # #68 linked Stage Review #27; neither metadata issue has the goal label.
        self.issues.append({**deepcopy(self.prs[1]), "pull_request": {}})
        self.assertEqual(self.bootstrap(), self.milestone)
        self.assertCountEqual(self.writes, [
            ("milestones", "create"), ("issue", 12), ("issue", 27),
            ("issue", 75), ("issue", 8), ("pr", 24), ("pr", 68),
            ("pr", 76), ("pr", 94),
        ])
        self.assertIsNone(self.unrelated["milestone"])
        self.assertIsNone(self.prs[3]["milestone"])
        self.assertIsNone(self.prs[4]["milestone"])
        roadmap_sync.validate_stage_membership(REPO, self.milestone, GOAL, self.issues, self.prs)
        self.writes.clear()
        self.assertEqual(self.bootstrap(), self.milestone)
        self.assertEqual(self.writes, [])
        for item in self.prs[:2]:
            with self.subTest(pr=item["number"]):
                item["milestone"] = None
                with self.assertRaisesRegex(ValueError, "outside the active stage milestone"):
                    roadmap_sync.validate_stage_membership(REPO, self.milestone, GOAL, self.issues, self.prs)
                item["milestone"] = deepcopy(self.milestone)

    def test_explicit_none_does_not_infer_review_from_unrelated_metadata(self):
        self.roadmap["body"] = self.roadmap["body"].replace("#27 (Audit State: invalidated)", "none")
        self.assertEqual(self.bootstrap(), self.milestone)
        self.assertIn(("issue", 12), self.writes)
        self.assertIn(("pr", 24), self.writes)
        self.assertNotIn(("issue", 27), self.writes)
        self.assertNotIn(("pr", 68), self.writes)
        roadmap_sync.validate_stage_membership(REPO, self.milestone, GOAL, self.issues, self.prs)

    def test_valid_review_fields_are_bounded(self):
        for field in ("#27", "#27 (Audit State: awaiting-audit)", "#27 (Audit State: awaiting-approval)",
                      "#27 (Audit State: invalidated)", "#27 (Audit State: approved)", "none"):
            with self.subTest(field=field):
                body = roadmap_sync.replace_region(board(), "stage-review", f"**Human Stage Review Issue:** {field}")
                body += "\nHuman prose:\n**Human Stage Review Issue:** #90 (Audit State: invalidated)"
                self.assertEqual(roadmap_sync._bootstrap_review_number(body), None if field == "none" else 27)

    def test_malformed_review_metadata_fails_before_milestone_creation(self):
        start, end = roadmap_sync.marker_pair("stage-review")
        original = self.roadmap["body"]
        field = "**Human Stage Review Issue:** #27 (Audit State: invalidated)"
        for replacement in ("", "**Human Stage Review Issue:** #0", "**Human Stage Review Issue:** #01",
                            "**Human Stage Review Issue:** #-1", "**Human Stage Review Issue:** #27 #90",
                            "**Human Stage Review Issue:** none (Audit State: approved)",
                            "**Human Stage Review Issue:** #27 (Audit State: unknown)",
                            "**Human Stage Review Issue:** #27\n**Human Stage Review Issue:** #27",
                            field + "\n<!-- zen2top-roadmap:gate:start -->"):
            with self.subTest(replacement=replacement):
                self.roadmap["body"] = original.replace(field, replacement)
                self.assert_no_writes("stage-review")
        reversed_markers = original.replace(start, "SWAP-MARKER").replace(end, start).replace("SWAP-MARKER", end)
        for malformed in (original.replace(start, ""), original.replace(end, ""),
                          original.replace(start, start + start), original.replace(end, end + end),
                          reversed_markers):
            with self.subTest(markers=malformed[:150]):
                self.roadmap["body"] = malformed
                self.assert_no_writes("stage-review")

    def test_missing_ambiguous_and_invalid_review_identity_fails_before_writes(self):
        original = list(self.issues)
        for replacement in ([], [self.review, deepcopy(self.review)],
                            [{**self.review, "state": "closed"}],
                            [{**self.review, "pull_request": {}}],
                            [{**self.review, "labels": [{"name": "tracker"}]}]):
            with self.subTest(replacement=replacement):
                self.issues = [item for item in original if item["number"] != 27] + replacement
                self.assert_no_writes("Stage Review identity")
        self.issues = original
        self.roadmap["body"] = self.roadmap["body"].replace("#27 (Audit State: invalidated)", "#12")
        self.assert_no_writes("Stage Review identity")

    def test_active_roadmap_identity_must_be_unique_in_inventory(self):
        original = list(self.issues)
        for replacement in ([], [self.roadmap, deepcopy(self.roadmap)],
                            [{**self.roadmap, "state": "closed"}],
                            [self.roadmap, {**self.roadmap, "number": 95}]):
            with self.subTest(replacement=replacement):
                self.issues = [item for item in original if item["number"] != 12] + replacement
                self.assert_no_writes("Active Roadmap identity")

    def test_inventory_review_link_change_fails_before_writes(self):
        snapshot = deepcopy(self.roadmap)
        self.roadmap["body"] = self.roadmap["body"].replace("#27 (Audit State: invalidated)", "none")
        with self.assertRaisesRegex(ValueError, "review link changed"):
            self.bootstrap(snapshot)
        self.assertEqual(self.writes, [])

    def test_legacy_marker_migration_preserves_exact_review_membership(self):
        self.roadmap["body"] = board(marked=False).replace("**Human Stage Review Issue:** none",
                                                          "**Human Stage Review Issue:** #27")
        prepared = {**self.roadmap, "body": roadmap_sync.bootstrap_markers(self.roadmap["body"])}
        self.assertEqual(self.bootstrap(prepared), self.milestone)
        self.assertIn(("issue", 27), self.writes)
        self.assertIn(("pr", 68), self.writes)
        roadmap_sync.validate_stage_membership(REPO, self.milestone, GOAL, self.issues, self.prs)

    def test_review_region_nested_inside_another_managed_region_fails_closed(self):
        _, gate_end = roadmap_sync.marker_pair("gate")
        _, review_end = roadmap_sync.marker_pair("stage-review")
        self.roadmap["body"] = self.roadmap["body"].replace(gate_end, "").replace(
            review_end, review_end + "\n" + gate_end)
        self.assert_no_writes("overlap or are nested")

    def test_conflicting_or_unexpected_assignments_fail_before_any_write(self):
        self.milestones.append(deepcopy(self.milestone))
        for item in (self.roadmap, self.review, self.delivery, *self.prs[:3]):
            with self.subTest(conflict=item["number"]):
                item["milestone"] = {"number": 4}
                self.assert_no_writes("conflicting milestone|another milestone")
                item["milestone"] = None
        for item in (self.unrelated, self.issues[-1], self.prs[3], self.prs[4]):
            with self.subTest(unexpected=item["number"]):
                item["milestone"] = deepcopy(self.milestone)
                self.assert_no_writes("unexpected member")
                item["milestone"] = None

    def test_partial_bootstrap_retry_assigns_only_remaining_members(self):
        self.fail_edit = ("pr", 68)
        with self.assertRaisesRegex(github_api.GitHubError, "network failure"):
            self.bootstrap()
        self.assertIn(("issue", 12), self.writes)
        self.assertIn(("pr", 24), self.writes)
        self.writes.clear()
        self.fail_edit = None
        self.assertEqual(self.bootstrap(), self.milestone)
        self.assertCountEqual(self.writes, [("pr", 68), ("pr", 76), ("pr", 94)])
        roadmap_sync.validate_stage_membership(REPO, self.milestone, GOAL, self.issues, self.prs)


class RetirementEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.issue = {
            "number": 8,
            "state": "closed",
            "labels": [{"name": "retired-by-maintainer"}],
        }
        self.command = comment(10, f"/retire-stage-item #8 {HEAD}")
        self.receipt = comment(
            11,
            f"Maintainer retirement recorded.\n\n<!-- stage-retirement: issue=8 sha={HEAD} command=10 -->",
            bot=True,
        )

    def scan(self, comments, *, ancestor=True, issue=None, fresh_issue=None, current_main=HEAD):
        initial_issue = issue or self.issue
        live_issue = fresh_issue or self.issue
        with patch.object(github_api, "comment_pages", return_value=comments), \
             patch.object(github_api, "api", return_value=live_issue), \
             patch.object(roadmap_sync, "_main_sha", return_value=current_main), \
             patch.object(roadmap_sync, "_is_ancestor", return_value=ancestor):
            return roadmap_sync._retired_issue_shas(REPO, [initial_issue], HEAD)

    def test_retirement_requires_exact_later_claimbot_receipt_and_main_ancestry(self):
        self.assertEqual(self.scan([self.command, self.receipt]), {8: HEAD})
        self.assertEqual(self.scan([self.command]), {})
        early_receipt = comment(
            9,
            f"<!-- stage-retirement: issue=8 sha={HEAD} command=10 -->",
            bot=True,
        )
        self.assertEqual(self.scan([self.command, early_receipt]), {})
        self.assertEqual(self.scan([self.command, self.receipt], ancestor=False), {})

    def test_retirement_receipt_must_match_issue_sha_command_and_trusted_bot(self):
        wrong_markers = (
            "<!-- stage-retirement: issue=9 sha=" + HEAD + " command=10 -->",
            "<!-- stage-retirement: issue=8 sha=" + BASE + " command=10 -->",
            "<!-- stage-retirement: issue=8 sha=" + HEAD + " command=9 -->",
        )
        for marker in wrong_markers:
            with self.subTest(marker=marker):
                receipt = {**self.receipt, "body": marker}
                self.assertEqual(self.scan([self.command, receipt]), {})

        for user in (
            {"login": "some-other-bot", "id": github_api.GITHUB_ACTIONS_BOT_ID},
            {"login": github_api.GITHUB_ACTIONS_BOT_LOGIN, "id": 1},
        ):
            with self.subTest(user=user):
                receipt = {**self.receipt, "user": user}
                self.assertEqual(self.scan([self.command, receipt]), {})

        edited_receipt = {**self.receipt, "updated_at": stamp(12)}
        self.assertEqual(self.scan([self.command, edited_receipt]), {})

    def test_retirement_command_must_be_original_owner_comment(self):
        edited = {**self.command, "updated_at": stamp(12)}
        wrong_login = {**self.command, "user": {"login": "someone-else"}}
        wrong_association = {**self.command, "author_association": "COLLABORATOR"}
        for command in (edited, wrong_login, wrong_association):
            with self.subTest(command=command):
                self.assertEqual(self.scan([command, self.receipt]), {})

    def test_latest_owner_command_wins_when_timestamps_match(self):
        newer = comment(11, f"/retire-stage-item #8 {BASE}")
        newer["created_at"] = self.command["created_at"]
        newer["updated_at"] = self.command["updated_at"]
        old_receipt = comment(
            12,
            f"<!-- stage-retirement: issue=8 sha={HEAD} command=10 -->",
            bot=True,
        )
        self.assertEqual(self.scan([self.command, newer, old_receipt]), {})
        new_receipt = comment(
            13,
            f"<!-- stage-retirement: issue=8 sha={BASE} command=11 -->",
            bot=True,
        )
        self.assertEqual(self.scan([self.command, newer, old_receipt, new_receipt]), {8: BASE})

    def test_naive_retirement_timestamp_fails_closed(self):
        naive = {**self.command, "created_at": "2026-01-01T00:00:10", "updated_at": "2026-01-01T00:00:10"}
        with self.assertRaisesRegex(ValueError, "naive timestamp"):
            self.scan([naive, self.receipt])

    def test_retirement_rechecks_live_issue_state_label_and_main_after_receipt(self):
        reopened = {**self.issue, "state": "open"}
        unlabelled = {**self.issue, "labels": []}
        self.assertEqual(self.scan([self.command, self.receipt], fresh_issue=reopened), {})
        self.assertEqual(self.scan([self.command, self.receipt], fresh_issue=unlabelled), {})
        with self.assertRaisesRegex(ValueError, "Main changed while validating"):
            self.scan([self.command, self.receipt], current_main=BASE)


class ReceiptRegressionTests(unittest.TestCase):
    def setUp(self):
        def pages(_repo, endpoint, **_kwargs):
            if "/jobs?" not in endpoint:
                raise AssertionError(endpoint)
            run_id = int(endpoint.split("/")[2])
            return [command_job(release_run(13 if run_id == 41 else 31, run_id))]
        mock = patch.object(github_api, "pages", side_effect=pages)
        mock.start()
        self.addCleanup(mock.stop)

    def test_overlapping_run_windows_only_actual_command_steps_prove_release(self):
        current = pr("needs-review")
        source = comment(12, "/unclaim review-session-123")
        comments = [grant("review", "review-session-123", 10),
                    comment(11, f"🤖 Agent: Peer Verifier\nVerification: PASS\nHead: {HEAD}\nSession: review-session-123"),
                    source, started(14, source), processed(16, source)]
        runs = [release_run(13), {**release_run(13, 42), "updated_at": stamp(40)},
                {**release_run(13, 99), "updated_at": stamp(40)}]
        jobs = {41: [command_job(runs[0], begin=stamp(14), end=stamp(17))],
                42: [command_job(runs[1], begin=stamp(30), end=stamp(35))],
                99: [command_job(runs[2], conclusion="skipped")]}
        def verify():
            with patch.object(github_api, "pages", side_effect=lambda r, e, **kw: jobs[int(e.split("/")[2])]):
                return pr_evidence.peer_verification(REPO, current, comments=comments, claim_runs=runs,
                                                     claim_timeline=[removal("review", 15)])
        self.assertEqual(verify().release_run_id, 41)
        jobs[42] = [command_job(runs[1], begin=stamp(14), end=stamp(17))]
        self.assertIsNone(verify())  # genuinely ambiguous executed jobs
        jobs[42] = [command_job(runs[1], begin=stamp(30), end=stamp(35))]
        jobs[41][0]["steps"][0]["conclusion"] = "skipped"
        self.assertIsNone(verify())
        jobs[41] = [command_job(runs[0], begin=stamp(14), end=stamp(17), name="maintenance")]
        self.assertIsNone(verify())  # maintenance cannot be a scheduled run
        runs[0].update(event="workflow_dispatch", actor={"login": "owner"}, triggering_actor={"login": "owner"})
        self.assertEqual(verify().release_run_id, 41)
        runs[0]["triggering_actor"] = {"login": "other"}
        self.assertIsNone(verify())

    def test_historical_attempt_and_mismatched_job_metadata(self):
        original = {**release_run(13), "event": "workflow_dispatch",
                    "actor": {"login": "owner"}, "triggering_actor": {"login": "owner"}}
        latest = {**original, "run_attempt": 2, "run_started_at": stamp(30),
                  "updated_at": stamp(40), "triggering_actor": {"login": "other"}}
        job = command_job(original, begin=stamp(14), end=stamp(17), name="maintenance")
        bounds = pr_evidence._publisher_run_bounds(REPO, latest)
        with patch.object(github_api, "pages", return_value=[job]), \
             patch.object(github_api, "api", return_value=original) as api:
            self.assertEqual(len(pr_evidence._publisher_job_intervals(REPO, latest, bounds)), 1)
            api.assert_called_once_with(REPO, f"actions/runs/{latest['id']}/attempts/1")
        for invalid in ({**job, "run_id": 0}, {**job, "head_sha": BASE},
                        {**job, "run_attempt": 3}):
            with self.subTest(job=invalid), patch.object(github_api, "pages", return_value=[invalid]):
                with self.assertRaises(github_api.GitHubError):
                    pr_evidence._publisher_job_intervals(REPO, latest, bounds)
        with patch.object(github_api, "pages", return_value=[job]), \
             patch.object(github_api, "api", return_value={**original, "head_sha": BASE}):
            with self.assertRaises(github_api.GitHubError):
                pr_evidence._publisher_job_intervals(REPO, latest, bounds)
        with patch.object(github_api, "pages", side_effect=github_api.GitHubError("unavailable")):
            with self.assertRaises(github_api.GitHubError):
                pr_evidence._publisher_job_intervals(REPO, latest, bounds)

    def test_successful_workflow_without_bot_label_removal_is_not_release(self):
        current = pr("needs-review")
        comments = [
            grant("review", "review-session-123", 10),
            comment(11, f"🤖 Agent: Peer Verifier\nVerification: PASS\nHead: {HEAD}\nSession: review-session-123"),
            comment(12, "/unclaim review-session-123"),
        ]
        comments.extend([started(14, comments[-1]), processed(16, comments[-1])])
        runs = [release_run(13)]
        for timeline in ([], [removal("review", 15, bot=False)], [removal("review", 30)]):
            self.assertIsNone(pr_evidence.peer_verification(
                REPO, current, comments=comments, claim_runs=runs, claim_timeline=timeline))
        timeline = [removal("review", 15)]
        self.assertIsNotNone(pr_evidence.peer_verification(
            REPO, current, comments=comments, claim_runs=runs, claim_timeline=timeline))
        self.assertEqual(pr_evidence.reservation_status(REPO, 7, comments, "review", timeline=[]), "unreleased")
        self.assertEqual(pr_evidence.reservation_status(REPO, 7, comments, "review", timeline=timeline), "released")

    def test_release_retry_recovers_and_new_fix_invalidates_old_pass(self):
        current = pr("needs-review")
        comments = [
            grant("review", "review-session-123", 10),
            comment(11, f"🤖 Agent: Peer Verifier\nVerification: PASS\nHead: {HEAD}\nSession: review-session-123"),
            comment(12, "/unclaim review-session-123"),
            comment(30, "/unclaim review-session-123"),
        ]
        comments.extend([started(14, comments[-2]), processed(16, comments[-2]),
                         started(32, comments[-1]), processed(35, comments[-1])])
        runs = [release_run(13), release_run(31, 42)]
        timeline = [removal("review", 33)]
        evidence = pr_evidence.peer_verification(REPO, current, comments=comments,
                                                  claim_runs=runs, claim_timeline=timeline)
        self.assertEqual(evidence.release_run_id, 42)
        comments.append(grant("fix", "fix-session-123", 40))
        self.assertIsNone(pr_evidence.peer_verification(
            REPO, current, comments=comments, claim_runs=runs, claim_timeline=timeline))

    def test_interrupted_release_recovers_across_runs_for_review_and_fix(self):
        for role in ("review", "fix"):
            with self.subTest(role=role):
                current = pr("needs-review")
                token = f"{role}-session-123"
                completion = (f"🤖 Agent: Peer Verifier\nVerification: PASS\nHead: {HEAD}\nSession: {token}"
                              if role == "review" else f"🤖 Agent: Fix Worker\nFix session: {token}\nHead: {HEAD}")
                source = comment(12, f"/unclaim {token}")
                original = [grant(role, token, 10), comment(11, completion), source, started(14, source)]
                verify = pr_evidence.peer_verification if role == "review" else pr_evidence.fix_completion
                failed = {**release_run(13), "conclusion": "failure"}
                recovery = release_run(31, 42)
                timeline = [removal(role, 15)]
                # The release occurred in a failed run; retry writes the receipt.
                comments = original + [started(32, source), processed(35, source)]
                evidence = verify(REPO, current, comments=comments, claim_runs=[failed, recovery], claim_timeline=timeline)
                self.assertIsNotNone(evidence)
                self.assertEqual(evidence.release_run_id, 42)
                # A subsequent unrelated coordinator failure cannot erase a committed receipt.
                comments = original + [processed(16, source)]
                evidence = verify(REPO, current, comments=comments, claim_runs=[failed], claim_timeline=timeline)
                self.assertIsNotNone(evidence)
                self.assertEqual(evidence.release_run_id, 41)
                # Recovery itself may also fail after the processed marker commits.
                comments = original + [started(32, source), processed(35, source)]
                self.assertIsNotNone(verify(REPO, current, comments=comments,
                    claim_runs=[failed, {**recovery, "conclusion": "cancelled"}], claim_timeline=timeline))

    def test_interrupted_release_requires_unambiguous_source_and_run_provenance(self):
        current = pr("needs-review")
        source = comment(12, "/unclaim review-session-123")
        original = [grant("review", "review-session-123", 10),
                    comment(11, f"🤖 Agent: Peer Verifier\nVerification: PASS\nHead: {HEAD}\nSession: review-session-123"),
                    source]
        start = started(14, source)
        receipt = processed(35, source)
        retry = started(32, source)
        failed = {**release_run(13), "conclusion": "failure"}
        recovery = release_run(31, 42)
        runs = [failed, recovery]
        timeline = [removal("review", 15)]
        competing = comment(13, "/unclaim another-token-123")
        bad_start = started(14, competing)
        for label, comments, history, events in (
            ("missing start", original + [retry, receipt], runs, timeline),
            ("missing receipt", original + [start, retry], runs, timeline),
            ("wrong digest", original + [started(14, {**source, "body": "/unclaim wrong-token-123"}), retry, receipt], runs, timeline),
            ("competing start", original + [start, bad_start, retry, receipt], runs, timeline),
            ("edited start", original + [{**start, "updated_at": stamp(16)}, retry, receipt], runs, timeline),
            ("foreign execution run", original + [start, retry, receipt], [{**failed, "repository": {"full_name": "other/repo"}}, recovery], timeline),
            ("direct review receipt run", original + [start, retry, receipt], [failed, {**recovery, "event": "pull_request_review"}], timeline),
            ("ambiguous receipt run", original + [start, retry, receipt], runs + [{**recovery, "id": 99}], timeline),
            ("manual removal", original + [start, retry, receipt], runs, [removal("review", 15, bot=False)]),
            ("later relabel", original + [start, retry, receipt], runs, timeline + [{**removal("review", 36), "event": "labeled"}]),
            ("removal after receipt", original + [start, retry, receipt], runs, [removal("review", 36)]),
        ):
            with self.subTest(label=label):
                self.assertIsNone(pr_evidence.peer_verification(REPO, current, comments=comments,
                    claim_runs=history, claim_timeline=events))

    def test_expiry_does_not_invoke_claimbot_if_same_token_receipt_changed(self):
        item = {"number": 7, "state": "open", "labels": [{"name": "review-in-progress"}]}
        token = "review-session-123"
        old = grant("review", token, 1)
        renewed = grant("review", token, 2)
        match = claim_command.RECEIPT.search(old["body"])
        with patch.object(github_api, "pages", return_value=[item]), \
             patch.object(claim_expiry.command_queue, "pending_commands", return_value=[]), \
             patch.object(claim_expiry, "_latest_receipt", side_effect=[(old, match), (renewed, match)]), \
             patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}), \
             patch.object(claim_expiry.command_queue, "_current_run_start", return_value=object()), \
             patch.object(claim_command, "main") as main:
            self.assertEqual(claim_expiry.expire(REPO), [])
            main.assert_not_called()


if __name__ == "__main__":
    unittest.main()
