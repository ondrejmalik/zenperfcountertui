"""Regression tests for generation-bound human approval and safe retirement."""
from __future__ import annotations

from datetime import datetime, timedelta, timezone
from contextlib import ExitStack
from pathlib import Path
import sys
import unittest
from unittest.mock import call, patch

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from scripts.governance import github_api, stage_gate
from scripts.governance import command_queue

REPO = "owner/repo"
SHA = "a" * 40
BASE = "b" * 40
BOT = {"login": github_api.GITHUB_ACTIONS_BOT_LOGIN, "id": github_api.GITHUB_ACTIONS_BOT_ID}
EPOCH = datetime(2026, 1, 1, tzinfo=timezone.utc)


def comment(number, body, *, owner=False):
    timestamp = (EPOCH + timedelta(seconds=number)).isoformat()
    return {"id": number, "created_at": timestamp, "updated_at": timestamp, "body": body,
            "user": {"login": "owner"} if owner else BOT,
            "author_association": "OWNER" if owner else "NONE"}


def review_body():
    return (
        f"{stage_gate.REVIEW_META_START}\n**Audit State:** awaiting-approval\n"
        f"**Audited Main SHA:** {SHA}\n**Audit Range:** {BASE}..{SHA}\n{stage_gate.REVIEW_META_END}\n\n"
        + stage_gate._audit_checklist().replace("- [ ]", "- [x]") + "\n\n"
        "## Current audit findings and dispositions\nNo unresolved findings.\n\n"
        "## Current historical exception dispositions\nHistorical exceptions reviewed and accepted.\n\n"
        "## Performance and release dispositions\nBAAB and release evidence reconciled.\n"
    )


def roadmap():
    start, end = stage_gate.marker_pair("gate")
    return {"number": 12, "milestone": {"number": 3, "state": "open"},
            "body": "# Roadmap: v0.1-foundation\n**Stage / Goal Label:** `goal:v0.1-foundation`\n"
                    f"**Baseline Commit / Tag:** `{BASE}`\n"
                    f"{start}\n**Stage Gate:** `active`\n{end}"}


class HumanAuditTests(unittest.TestCase):
    def test_only_named_pre_governance_prs_can_use_historical_evidence_dispositions(self):
        blockers = []
        warnings = []
        for number in (55, 57):
            stage_gate._record_evidence_gap(number, f"merged PR #{number} lacks exact evidence", blockers, warnings)
        stage_gate._record_evidence_gap(70, "merged PR #70 lacks exact evidence", blockers, warnings)
        self.assertEqual(warnings, [
            "merged PR #55 lacks exact evidence", "merged PR #57 lacks exact evidence",
        ])
        self.assertEqual(blockers, ["merged PR #70 lacks exact evidence"])

    def test_checklist_cannot_be_replaced_by_five_arbitrary_or_duplicate_items(self):
        body = review_body()
        self.assertTrue(stage_gate._audit_checklist_complete(body))
        fake = body.replace(stage_gate.AUDIT_REQUIREMENTS[0], "Reviewed something else")
        self.assertFalse(stage_gate._audit_checklist_complete(fake))
        duplicate = body.replace(stage_gate.AUDIT_REQUIREMENTS[0], stage_gate.AUDIT_REQUIREMENTS[1])
        self.assertFalse(stage_gate._audit_checklist_complete(duplicate))

    def test_disposition_placeholders_and_appended_metadata_cannot_satisfy_human_audit(self):
        body = review_body()
        self.assertTrue(stage_gate._audit_sections_complete(body))
        for placeholder in ("TBD", "<human disposition>", "Not yet recorded.", "N/A", "To be reviewed"):
            self.assertFalse(stage_gate._audit_sections_complete(
                body.replace("No unresolved findings.", placeholder)), placeholder)
        empty = body.replace("BAAB and release evidence reconciled.", "")
        self.assertFalse(stage_gate._audit_sections_complete(
            empty + "\n" + stage_gate._audit_checklist()))
        warning = "merged PR #10 lacks retained review evidence"
        for disposition in ("<human disposition>", "TBD", "pending review"):
            historical = body.replace("Historical exceptions reviewed and accepted.",
                                      f"- [x] {warning} — {disposition}")
            self.assertFalse(stage_gate._historical_dispositions_complete(historical, [warning]))
        historical = body.replace("Historical exceptions reviewed and accepted.",
                                  f"- [x] {warning} — Owner accepted after retrospective review.")
        self.assertTrue(stage_gate._historical_dispositions_complete(historical, [warning]))

    def test_repeated_same_sha_invalidation_cannot_recover_previous_owner_command(self):
        body = review_body()
        digest = stage_gate._audit_digest(body)

        def ready(number, generation):
            return comment(number, f"<!-- stage-audit-ready: sha={SHA} audit={digest} generation={generation} -->")

        def approval(number, command_id, generation):
            return comment(number, f"<!-- stage-approval: {SHA} command={command_id} audit={digest} generation={generation} -->")

        owner1 = comment(2, f"/approve-stage {SHA}", owner=True)
        comments = [ready(1, 0), owner1, approval(3, 2, 0)]
        with patch.object(github_api, "comment_pages", return_value=comments):
            self.assertTrue(stage_gate._stage_approval_recorded(REPO, 27, SHA, body))
            comments.append(comment(4, f"<!-- stage-audit-invalidated:{SHA} after=1 -->"))
            self.assertFalse(stage_gate._stage_approval_recorded(REPO, 27, SHA, body))
            comments.append(ready(5, 4))
            self.assertFalse(stage_gate._audit_ready_before_command(REPO, 27, SHA, digest, owner1))
            owner2 = comment(6, f"/approve-stage {SHA}", owner=True)
            comments.extend([owner2, approval(7, 6, 4)])
            self.assertTrue(stage_gate._stage_approval_recorded(REPO, 27, SHA, body))
            comments.extend([comment(8, f"<!-- stage-audit-invalidated:{SHA} after=5 -->"), ready(9, 8)])
            self.assertFalse(stage_gate._stage_approval_recorded(REPO, 27, SHA, body))
            self.assertFalse(stage_gate._audit_ready_before_command(REPO, 27, SHA, digest, owner2))

    def test_only_latest_owner_command_can_use_approval_receipt(self):
        body = review_body()
        digest = stage_gate._audit_digest(body)
        comments = [
            comment(1, f"<!-- stage-audit-ready: sha={SHA} audit={digest} generation=0 -->"),
            comment(2, f"/approve-stage {SHA}", owner=True),
            comment(3, f"<!-- stage-approval: {SHA} command=2 audit={digest} generation=0 -->"),
            comment(4, f"/approve-stage {SHA}", owner=True),
        ]
        with patch.object(github_api, "comment_pages", return_value=comments):
            self.assertFalse(stage_gate._stage_approval_recorded(REPO, 27, SHA, body))

    def test_approval_receipt_must_match_the_command_being_revalidated(self):
        body = review_body()
        digest = stage_gate._audit_digest(body)
        comments = [
            comment(1, f"<!-- stage-audit-ready: sha={SHA} audit={digest} generation=0 -->"),
            comment(2, f"/approve-stage {SHA}", owner=True),
            comment(3, f"<!-- stage-approval: {SHA} command=2 audit={digest} generation=0 -->"),
            comment(4, f"/approve-stage {SHA}", owner=True),
            comment(5, f"<!-- stage-approval: {SHA} command=4 audit={digest} generation=0 -->"),
        ]
        with patch.object(github_api, "comment_pages", return_value=comments):
            self.assertFalse(stage_gate._stage_approval_recorded(REPO, 27, SHA, body, command_id=2))
            self.assertTrue(stage_gate._stage_approval_recorded(REPO, 27, SHA, body, command_id=4))

    def test_scheduled_recovery_ignores_command_from_invalidated_generation(self):
        body = review_body()
        digest = stage_gate._audit_digest(body)
        comments = [
            comment(1, f"<!-- stage-audit-ready: sha={SHA} audit={digest} generation=0 -->"),
            comment(2, f"/approve-stage {SHA}", owner=True),
            comment(3, f"<!-- stage-audit-invalidated:{SHA} after=1 -->"),
            comment(4, f"<!-- stage-audit-ready: sha={SHA} audit={digest} generation=3 -->"),
        ]
        board = roadmap()
        board["body"] = board["body"].replace("**Stage Gate:** `active`",
                                               "**Stage Gate:** `awaiting-human-review`")
        start, end = stage_gate.marker_pair("stage-review")
        board["body"] += f"\n{start}\n**Human Stage Review Issue:** #27\n{end}"
        review = {"number": 27, "body": body}
        with patch.object(stage_gate, "active_roadmap", return_value=board), \
             patch.object(stage_gate, "refresh_stage", return_value={"eligible": True, "main_sha": SHA}), \
             patch.object(stage_gate, "ensure_main_ci"), \
             patch.object(github_api, "comment_pages", side_effect=lambda _, number: comments if number == 27 else []), \
             patch.object(github_api, "api", return_value=review), \
             patch.object(stage_gate, "approve_stage") as approve:
            stage_gate.recover_commands(REPO)
            approve.assert_not_called()
            comments.append(comment(5, f"/approve-stage {SHA}", owner=True))
            stage_gate.recover_commands(REPO)
            approve.assert_called_once_with(REPO, review, SHA, 5)


class ApprovalRevalidationTests(unittest.TestCase):
    def setUp(self):
        self.roadmap = {"number": 12, "milestone": {"number": 3}, "body": "fresh roadmap"}
        self.expected_roadmap = {"number": 12, "milestone": {"number": 3}, "body": "prior roadmap"}
        self.review = {"number": 27, "state": "open", "milestone": {"number": 3}, "body": review_body()}
        self.command = comment(5, f"/approve-stage {SHA}", owner=True)
        self.command_match = stage_gate.APPROVE_COMMAND.fullmatch(self.command["body"])
        self.digest = "d" * 64
        self.eligibility = {
            "eligible": True, "main_sha": SHA, "baseline": BASE,
            "milestone": {"number": 3}, "warnings": [], "blockers": [],
        }

    def _revalidate(self, *, ready_generation=4, main_sha=SHA, eligible=True, live_command="original"):
        eligibility = {**self.eligibility, "eligible": eligible}
        command = (self.command, self.command_match) if live_command == "original" else live_command
        with patch.object(stage_gate, "active_roadmap", return_value=self.roadmap), \
             patch.object(stage_gate, "_stage_review_number", return_value=27), \
             patch.object(stage_gate, "stage_identity", return_value=("v0.1-foundation", "goal:v0.1-foundation")), \
             patch.object(stage_gate, "milestone_number", return_value=3), \
             patch.object(stage_gate, "_baseline_sha", return_value=BASE), \
             patch.object(stage_gate, "_gate", return_value="awaiting-human-review"), \
             patch.object(stage_gate, "evaluate_stage", return_value=eligibility), \
             patch.object(github_api, "api", return_value=self.review), \
             patch.object(stage_gate, "_review_fields", return_value=("awaiting-approval", SHA, f"{BASE}..{SHA}")), \
             patch.object(stage_gate, "_audit_checklist_complete", return_value=True), \
             patch.object(stage_gate, "_audit_sections_complete", return_value=True), \
             patch.object(stage_gate, "_historical_dispositions_complete", return_value=True), \
             patch.object(stage_gate, "_audit_digest", return_value=self.digest), \
             patch.object(stage_gate, "_live_owner_command", return_value=command), \
             patch.object(github_api, "comment_pages", return_value=[]), \
             patch.object(stage_gate, "_ready_for_command", return_value=ready_generation), \
             patch.object(stage_gate, "_stage_approval_recorded", return_value=True) as recorded, \
             patch.object(stage_gate, "_main_sha", return_value=main_sha):
            result = stage_gate._revalidate_stage_approval_after_proposal(
                REPO, self.expected_roadmap, 27, SHA, BASE, f"{BASE}..{SHA}",
                self.digest, 4, 5, expected_command=(self.command, self.command_match),
            )
            if eligible and ready_generation == 4:
                recorded.assert_called_once_with(REPO, 27, SHA, self.review["body"], command_id=5)
            else:
                recorded.assert_not_called()
            return result

    def test_revalidation_accepts_unchanged_approval_inputs_and_binds_command_id(self):
        fresh_roadmap, fresh_review, state = self._revalidate()
        self.assertIs(fresh_roadmap, self.roadmap)
        self.assertIs(fresh_review, self.review)
        self.assertEqual(state, "awaiting-approval")

    def test_revalidation_rejects_changed_audit_generation(self):
        with self.assertRaisesRegex(ValueError, "Audit generation or approval receipt changed"):
            self._revalidate(ready_generation=5)

    def test_revalidation_rejects_main_advance_after_proposal(self):
        with self.assertRaisesRegex(ValueError, "Main advanced during final stage-approval revalidation"):
            self._revalidate(main_sha=BASE)

    def test_revalidation_rejects_stage_eligibility_loss(self):
        with self.assertRaisesRegex(ValueError, "Stage eligibility, milestone, baseline or exact main SHA changed"):
            self._revalidate(eligible=False)

    def test_revalidation_rejects_edited_or_deleted_original_owner_command(self):
        edited = {**self.command, "body": f"/approve-stage {BASE}",
                  "updated_at": (EPOCH + timedelta(seconds=20)).isoformat()}
        for current in ((edited, stage_gate.APPROVE_COMMAND.fullmatch(edited["body"])), None):
            with self.subTest(current=current), \
                 self.assertRaisesRegex(ValueError, "Owner approval command changed"):
                self._revalidate(live_command=current)

    def test_approve_stage_revalidates_after_review_state_write_before_roadmap_gate(self):
        edited_live_command = dict(self.command)
        revalidations = []

        def revalidate(*_args, **_kwargs):
            revalidations.append(True)
            if len(revalidations) == 1:
                return self.roadmap, self.review, "awaiting-approval"
            self.assertNotEqual(edited_live_command["body"], self.command["body"])
            raise ValueError("Owner approval command changed during approval finalization")

        def set_review_state(_repo, review, state):
            self.assertEqual(state, "approved")
            edited_live_command["body"] = f"/approve-stage {BASE}"
            edited_live_command["updated_at"] = (EPOCH + timedelta(seconds=30)).isoformat()
            return {**review, "body": review_body().replace("awaiting-approval", "approved")}

        with ExitStack() as stack:
            stack.enter_context(patch.object(stage_gate, "active_roadmap", return_value=self.roadmap))
            stack.enter_context(patch.object(stage_gate, "_stage_review_number", return_value=27))
            stack.enter_context(patch.object(
                stage_gate, "_live_owner_command", return_value=(self.command, self.command_match),
            ))
            stack.enter_context(patch.object(stage_gate, "milestone_number", return_value=3))
            stack.enter_context(patch.object(stage_gate, "_gate", return_value="awaiting-human-review"))
            stack.enter_context(patch.object(stage_gate, "evaluate_stage", return_value=self.eligibility))
            stack.enter_context(patch.object(stage_gate, "_ensure_review_metadata", return_value=self.review))
            stack.enter_context(patch.object(
                stage_gate, "_review_fields", return_value=("awaiting-approval", SHA, f"{BASE}..{SHA}"),
            ))
            stack.enter_context(patch.object(stage_gate, "_audit_checklist_complete", return_value=True))
            stack.enter_context(patch.object(stage_gate, "_audit_sections_complete", return_value=True))
            stack.enter_context(patch.object(stage_gate, "_historical_dispositions_complete", return_value=True))
            stack.enter_context(patch.object(stage_gate, "_audit_digest", return_value=self.digest))
            stack.enter_context(patch.object(github_api, "comment_pages", return_value=[]))
            stack.enter_context(patch.object(stage_gate, "_ready_for_command", return_value=4))
            stack.enter_context(patch.object(stage_gate, "_post_once"))
            stack.enter_context(patch.object(stage_gate, "_prepare_next_milestone_proposal", return_value=None))
            final_revalidation = stack.enter_context(patch.object(
                stage_gate, "_revalidate_stage_approval_after_proposal", side_effect=revalidate,
            ))
            set_state = stack.enter_context(patch.object(
                stage_gate, "_set_review_state", side_effect=set_review_state,
            ))
            set_gate = stack.enter_context(patch.object(stage_gate, "_set_roadmap_fields"))
            stack.enter_context(patch.object(stage_gate, "_main_sha", return_value=SHA))
            stack.enter_context(patch.object(github_api, "api", return_value=self.review))
            with self.assertRaisesRegex(ValueError, "Owner approval command changed"):
                stage_gate.approve_stage(REPO, self.review, SHA, command_id=5)

        self.assertEqual(final_revalidation.call_count, 2)
        set_state.assert_called_once()
        set_gate.assert_not_called()


class RetirementTests(unittest.TestCase):
    def setUp(self):
        self.issue = {"number": 8, "state": "open", "milestone": {"number": 3},
                      "labels": [{"name": "goal:v0.1-foundation"}, {"name": "ready"}]}
        self.command = comment(1, f"/retire-stage-item #8 {SHA}", owner=True)

    def test_pending_or_malformed_receipt_without_claim_label_blocks_retirement(self):
        for receipt in (
            "<!-- agent-claim-pending:implement implementation-123 owner -->",
            "🤖 Agent: ClaimBot | Claim pending (implement) without a receipt",
            "<!-- agent-claim:implement malformed -->",
            "<!-- agent-claim-pending:review review-token-123 owner -->",
            "🤖 Agent: ClaimBot | Claim pending (review) without a receipt",
            "<!-- agent-claim:review malformed -->",
            "<!-- agent-claim-pending:fix fix-token-123 owner -->",
            "🤖 Agent: ClaimBot | Claim pending (fix) without a receipt",
            "<!-- agent-claim:fix malformed -->",
        ):
            with patch.object(github_api, "api", return_value=self.issue), \
                 patch.object(github_api, "comment_pages", return_value=[self.command, comment(2, receipt)]), \
                 patch.object(github_api, "gh") as mutation:
                with self.assertRaisesRegex(ValueError, "pending, malformed or unreleased"):
                    stage_gate._validate_retirement(REPO, roadmap(), 8)
                mutation.assert_not_called()

    def test_recovery_only_does_not_deadlock_queue_on_unstarted_claim_reservations(self):
        for receipt in (
            "<!-- agent-claim-pending:implement implementation-123 owner -->",
            "🤖 Agent: ClaimBot | Claim pending (implement) without a receipt",
            "<!-- agent-claim:implement malformed -->",
        ):
            with self.subTest(receipt=receipt), \
                 patch.object(stage_gate, "active_roadmap", return_value=roadmap()), \
                 patch.object(github_api, "pages", return_value=[self.issue]), \
                 patch.object(github_api, "comment_pages",
                              return_value=[self.command, comment(2, receipt)]), \
                 patch.object(github_api, "api", return_value=self.issue), \
                 patch.object(stage_gate, "_main_sha", return_value=SHA), \
                 patch.object(stage_gate.claim_command, "linked_open_pr", return_value=None), \
                 patch.object(command_queue, "pending_commands", return_value=[]), \
                 patch.object(github_api, "gh") as mutation:
                # No durable retirement receipt exists yet. The retirement is
                # deferred so the following ClaimBot/expiry steps can release
                # an existing pending or malformed reservation. Once a trusted
                # retirement receipt exists, the separate interruption test
                # above proves that the preflight blocks later claims.
                stage_gate.recover_retirements_only(REPO)
                mutation.assert_not_called()

    def test_recovery_only_defers_retirement_until_earlier_claimbot_commands_replay(self):
        board = roadmap()
        retirement = comment(20, f"/retire-stage-item #8 {SHA}", owner=True)
        earlier_claim = comment(10, "/claim token-earlier-than-retirement")
        match = command_queue.claim_command.COMMAND.fullmatch(earlier_claim["body"])
        queued = [(command_queue._time(earlier_claim["created_at"]), earlier_claim["id"],
                   8, earlier_claim, [earlier_claim], match)]
        with patch.object(stage_gate, "active_roadmap", return_value=board), \
             patch.object(github_api, "pages", return_value=[self.issue]), \
             patch.object(github_api, "comment_pages", return_value=[retirement]), \
             patch.object(command_queue, "pending_commands", return_value=queued), \
             patch.object(stage_gate, "_retire_item") as retire:
            stage_gate.recover_retirements_only(REPO)
        retire.assert_not_called()

    def test_retirement_rechecks_reservation_after_label_setup(self):
        pending = comment(2, "<!-- agent-claim-pending:implement implementation-123 owner -->")
        comments = [self.command]
        with patch.object(github_api, "api", return_value=self.issue), \
             patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
             patch.object(stage_gate, "_main_sha", return_value=SHA), \
             patch.object(stage_gate, "active_roadmap", return_value=roadmap()), \
             patch.object(stage_gate.claim_command, "linked_open_pr", return_value=None), \
             patch.object(stage_gate, "_ensure_label", side_effect=lambda *_: comments.append(pending)), \
             patch.object(stage_gate, "_post_once") as receipt, \
             patch.object(github_api, "gh") as mutation:
            with self.assertRaisesRegex(ValueError, "pending, malformed or unreleased"):
                stage_gate._retire_item(REPO, roadmap(), 8, SHA, 1)
            receipt.assert_not_called()
            mutation.assert_not_called()

    def test_scheduled_recovery_replays_burst_in_chronological_order(self):
        board = roadmap()
        issues = [
            {**self.issue, "number": number}
            for number in (8, 9, 10, 11, 13, 14, 15, 16)
        ]
        issues[3] = {**issues[3], "labels": [{"name": "goal:v0.1-foundation"}, {"name": "stage-gate"}]}
        issues[4] = {**issues[4], "milestone": {"number": 99}}
        issues[5] = {**issues[5], "pull_request": {}}
        issues[6] = {**issues[6], "state": "closed",
                     "labels": [{"name": "goal:v0.1-foundation"}, {"name": "retired-by-maintainer"}]}
        comments = {
            12: [],
            8: [comment(1, f"/retire-stage-item #8 {BASE}", owner=True),
                comment(8, f"/retire-stage-item #8 {SHA}", owner=True)],
            9: [comment(3, f"/retire-stage-item #9 {SHA}", owner=True)],
            10: [comment(4, f"/retire-stage-item #10 {SHA}", owner=True)],
            11: [comment(5, f"/retire-stage-item #11 {SHA}", owner=True)],
            13: [comment(6, f"/retire-stage-item #13 {SHA}", owner=True)],
            14: [comment(7, f"/retire-stage-item #14 {SHA}", owner=True)],
            15: [comment(2, f"/retire-stage-item #15 {SHA}", owner=True),
                 comment(9, stage_gate._retirement_marker(15, SHA, 2))],
            16: [comment(10, f"/retire-stage-item #16 {SHA}", owner=True),
                 comment(11, f"/retire-stage-item #16 {BASE}")],
        }
        comments[16][0]["updated_at"] = comments[16][1]["created_at"]
        def replay(_repo, _board, number, _sha, _command):
            if number == 9:
                raise ValueError("active ClaimBot reservation")
        with patch.object(stage_gate, "active_roadmap", return_value=board), \
             patch.object(github_api, "pages", return_value=issues) as pages, \
             patch.object(github_api, "comment_pages", side_effect=lambda _, number: comments[number]) as scan, \
             patch.object(command_queue, "pending_commands", return_value=[]), \
             patch.object(stage_gate, "_retire_item", side_effect=replay) as retire, \
             patch.object(stage_gate, "refresh_stage", return_value={"eligible": False, "main_sha": SHA}), \
             patch.object(stage_gate, "ensure_main_ci"):
            stage_gate.recover_commands(REPO)
            self.assertEqual(retire.call_args_list, [
                call(REPO, board, 9, SHA, 3),
                call(REPO, board, 10, SHA, 4),
                call(REPO, board, 8, SHA, 8),
            ])
            pages.assert_called_once_with(REPO, "issues?state=all&milestone=3&per_page=100")
            self.assertEqual([args.args[1] for args in scan.call_args_list], [12, 8, 9, 10, 15, 16])

    def test_scheduled_recovery_resumes_after_receipt_and_label_interruptions(self):
        board = roadmap()
        comments = [self.command]
        mutations = []
        failures = ["edit", "close"]

        def api(_repo, endpoint, **kwargs):
            if endpoint == "issues/8":
                return self.issue
            self.assertEqual(endpoint, "issues/8/comments")
            self.assertEqual(kwargs["method"], "POST")
            mutations.append("receipt")
            comments.append(comment(2, kwargs["fields"]["body"]))
            return comments[-1]

        def gh(*args):
            action = args[1]
            mutations.append(action)
            if failures and failures[0] == action:
                failures.pop(0)
                raise github_api.GitHubError("interrupted " + action)
            if action == "edit":
                self.issue["labels"] = [{"name": "goal:v0.1-foundation"}, {"name": "retired-by-maintainer"}]
            elif action == "close":
                self.issue["state"] = "closed"
            else:
                self.fail(f"unexpected mutation {args}")

        with patch.object(stage_gate, "active_roadmap", return_value=board), \
             patch.object(github_api, "pages", return_value=[self.issue]), \
             patch.object(github_api, "comment_pages", side_effect=lambda _, n: list(comments) if n == 8 else []), \
             patch.object(github_api, "api", side_effect=api), \
             patch.object(github_api, "gh", side_effect=gh), \
             patch.object(stage_gate, "_main_sha", return_value=SHA), \
             patch.object(stage_gate, "_ensure_label"), \
             patch.object(stage_gate.claim_command, "linked_open_pr", return_value=None), \
             patch.object(command_queue, "pending_commands", return_value=[]), \
             patch.object(stage_gate, "refresh_stage", return_value={"eligible": False, "main_sha": SHA}), \
             patch.object(stage_gate, "ensure_main_ci"):
            stage_gate.recover_commands(REPO)
            self.assertEqual(mutations, ["receipt", "edit"])
            self.assertEqual(self.issue["state"], "open")
            stage_gate.recover_commands(REPO)
            self.assertEqual(mutations, ["receipt", "edit", "edit", "close"])
            self.assertEqual(self.issue["state"], "open")
            stage_gate.recover_commands(REPO)
            self.assertEqual(mutations, ["receipt", "edit", "edit", "close", "close"])
            self.assertEqual(self.issue["state"], "closed")
            stage_gate.recover_commands(REPO)
            self.assertEqual(mutations, ["receipt", "edit", "edit", "close", "close"])
            self.assertEqual(len(comments), 2)

    def test_existing_receipt_does_not_bypass_live_retirement_guards(self):
        comments = [self.command, comment(2, stage_gate._retirement_marker(8, SHA, 1))]
        with patch.object(github_api, "api", return_value=self.issue) as api, \
             patch.object(github_api, "comment_pages", return_value=comments), \
             patch.object(stage_gate, "_main_sha", return_value=BASE) as main, \
             patch.object(github_api, "gh") as mutation:
            with self.assertRaisesRegex(ValueError, "current main SHA"):
                stage_gate._retire_item(REPO, roadmap(), 8, SHA, 1)
            main.return_value = SHA
            comments.append(comment(3, "<!-- agent-claim:implement malformed -->"))
            with self.assertRaisesRegex(ValueError, "pending, malformed or unreleased"):
                stage_gate._retire_item(REPO, roadmap(), 8, SHA, 1)
            mutation.assert_not_called()
            self.assertTrue(all(not call.kwargs for call in api.call_args_list))

    def test_main_advance_after_receipt_prevents_retirement_label_mutation(self):
        comments = [self.command]
        posted = []

        def api(_repo, endpoint, *, method="GET", fields=None, body=None):
            if endpoint == "issues/8":
                return self.issue
            self.assertEqual((endpoint, method), ("issues/8/comments", "POST"))
            posted.append(fields["body"])
            return comment(2, fields["body"])

        with patch.object(github_api, "api", side_effect=api), \
             patch.object(github_api, "comment_pages", return_value=comments), \
             patch.object(stage_gate, "_main_sha", side_effect=[SHA, SHA, BASE]), \
             patch.object(stage_gate, "active_roadmap", return_value=roadmap()), \
             patch.object(stage_gate.claim_command, "linked_open_pr", return_value=None), \
             patch.object(github_api, "pages", return_value=[]), \
             patch.object(stage_gate, "_ensure_label"), \
             patch.object(github_api, "gh") as mutation:
            with self.assertRaisesRegex(ValueError, "while recording the retirement receipt"):
                stage_gate._retire_item(REPO, roadmap(), 8, SHA, 1)
        self.assertEqual(len(posted), 1)
        mutation.assert_not_called()

    def test_main_advance_after_retirement_label_prevents_issue_close(self):
        comments = [self.command]
        mutations = []

        def api(_repo, endpoint, *, method="GET", fields=None, body=None):
            if endpoint == "issues/8":
                return self.issue
            self.assertEqual((endpoint, method), ("issues/8/comments", "POST"))
            comments.append(comment(2, fields["body"]))
            return comments[-1]

        def gh(*args):
            mutations.append(args[1])
            if args[1] == "edit":
                self.issue["labels"] = [
                    {"name": "goal:v0.1-foundation"}, {"name": "retired-by-maintainer"},
                ]
            else:
                self.fail(f"unexpected mutation {args}")

        with patch.object(github_api, "api", side_effect=api), \
             patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
             patch.object(stage_gate, "_main_sha", side_effect=[SHA, SHA, SHA, BASE]), \
             patch.object(stage_gate, "active_roadmap", return_value=roadmap()), \
             patch.object(stage_gate.claim_command, "linked_open_pr", return_value=None), \
             patch.object(github_api, "pages", return_value=[]), \
             patch.object(stage_gate, "_ensure_label"), \
             patch.object(github_api, "gh", side_effect=gh):
            with self.assertRaisesRegex(ValueError, "after retirement labeling"):
                stage_gate._retire_item(REPO, roadmap(), 8, SHA, 1)
        self.assertEqual(mutations, ["edit"])
        self.assertEqual(self.issue["state"], "open")

    def test_owner_retirement_command_edit_or_delete_during_label_mutation_prevents_close(self):
        for action in ("edit-command", "delete-command"):
            with self.subTest(action=action):
                self.issue = {"number": 8, "state": "open", "milestone": {"number": 3},
                              "labels": [{"name": "goal:v0.1-foundation"}, {"name": "ready"}]}
                comments = [self.command]
                mutations = []

                def api(_repo, endpoint, *, method="GET", fields=None, body=None):
                    if endpoint == "issues/8":
                        return self.issue
                    self.assertEqual((endpoint, method), ("issues/8/comments", "POST"))
                    receipt = comment(2, fields["body"])
                    comments.append(receipt)
                    return receipt

                def gh(*args):
                    action_name = args[1]
                    mutations.append(action_name)
                    if action_name == "edit":
                        self.issue["labels"] = [
                            {"name": "goal:v0.1-foundation"}, {"name": "retired-by-maintainer"},
                        ]
                        if action == "edit-command":
                            comments[0] = {
                                **comments[0], "body": f"/retire-stage-item #8 {BASE}",
                                "updated_at": (EPOCH + timedelta(seconds=10)).isoformat(),
                            }
                        else:
                            comments.pop(0)
                    else:
                        self.fail(f"unexpected close after revoked command: {args}")

                with patch.object(github_api, "api", side_effect=api), \
                     patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
                     patch.object(stage_gate, "_main_sha", return_value=SHA), \
                     patch.object(stage_gate, "active_roadmap", return_value=roadmap()), \
                     patch.object(stage_gate.claim_command, "linked_open_pr", return_value=None), \
                     patch.object(github_api, "pages", return_value=[]), \
                     patch.object(stage_gate, "_ensure_label"), \
                     patch.object(github_api, "gh", side_effect=gh):
                    with self.assertRaisesRegex(ValueError, "Owner retirement command or receipt changed after retirement labeling"):
                        stage_gate._retire_item(REPO, roadmap(), 8, SHA, 1)

                self.assertEqual(mutations, ["edit"])
                self.assertEqual(self.issue["state"], "open")

    def test_retirement_receipt_edit_or_delete_during_label_mutation_prevents_close(self):
        for action in ("edit-receipt", "delete-receipt"):
            with self.subTest(action=action):
                self.issue = {"number": 8, "state": "open", "milestone": {"number": 3},
                              "labels": [{"name": "goal:v0.1-foundation"}, {"name": "ready"}]}
                comments = [self.command]
                mutations = []

                def api(_repo, endpoint, *, method="GET", fields=None, body=None):
                    if endpoint == "issues/8":
                        return self.issue
                    self.assertEqual((endpoint, method), ("issues/8/comments", "POST"))
                    receipt = comment(2, fields["body"])
                    comments.append(receipt)
                    return receipt

                def gh(*args):
                    action_name = args[1]
                    mutations.append(action_name)
                    if action_name == "edit":
                        self.issue["labels"] = [
                            {"name": "goal:v0.1-foundation"}, {"name": "retired-by-maintainer"},
                        ]
                        if action == "edit-receipt":
                            comments[1] = {
                                **comments[1], "body": "receipt edited",
                                "updated_at": (EPOCH + timedelta(seconds=10)).isoformat(),
                            }
                        else:
                            comments.pop(1)
                    else:
                        self.fail(f"unexpected close after revoked receipt: {args}")

                with patch.object(github_api, "api", side_effect=api), \
                     patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
                     patch.object(stage_gate, "_main_sha", return_value=SHA), \
                     patch.object(stage_gate, "active_roadmap", return_value=roadmap()), \
                     patch.object(stage_gate.claim_command, "linked_open_pr", return_value=None), \
                     patch.object(github_api, "pages", return_value=[]), \
                     patch.object(stage_gate, "_ensure_label"), \
                     patch.object(github_api, "gh", side_effect=gh):
                    with self.assertRaisesRegex(ValueError, "Owner retirement command or receipt changed after retirement labeling"):
                        stage_gate._retire_item(REPO, roadmap(), 8, SHA, 1)

                self.assertEqual(mutations, ["edit"])
                self.assertEqual(self.issue["state"], "open")

    def test_new_reservation_or_linked_open_pr_during_label_mutation_prevents_close(self):
        for race in ("reservation", "linked-pr", "goal-label", "milestone"):
            with self.subTest(race=race):
                self.issue = {"number": 8, "state": "open", "milestone": {"number": 3},
                              "labels": [{"name": "goal:v0.1-foundation"}, {"name": "ready"}]}
                comments = [self.command]
                mutations = []
                linked = [None, None, {"number": 99}] if race == "linked-pr" else [None, None, None]

                def api(_repo, endpoint, *, method="GET", fields=None, body=None):
                    if endpoint == "issues/8":
                        return self.issue
                    self.assertEqual((endpoint, method), ("issues/8/comments", "POST"))
                    receipt = comment(2, fields["body"])
                    comments.append(receipt)
                    return receipt

                def gh(*args):
                    action_name = args[1]
                    mutations.append(action_name)
                    if action_name != "edit":
                        self.fail(f"unexpected close after new retirement blocker: {args}")
                    self.issue["labels"] = [
                        {"name": "goal:v0.1-foundation"}, {"name": "retired-by-maintainer"},
                    ]
                    if race == "reservation":
                        comments.append(comment(3, "<!-- agent-claim-pending:implement implementation-123 owner -->"))
                    elif race == "goal-label":
                        self.issue["labels"] = [{"name": "retired-by-maintainer"}]
                    elif race == "milestone":
                        self.issue["milestone"] = {"number": 4}

                with patch.object(github_api, "api", side_effect=api), \
                     patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
                     patch.object(stage_gate, "_main_sha", return_value=SHA), \
                     patch.object(stage_gate, "active_roadmap", return_value=roadmap()), \
                     patch.object(stage_gate.claim_command, "linked_open_pr", side_effect=linked), \
                     patch.object(github_api, "pages", return_value=[]), \
                     patch.object(stage_gate, "_ensure_label"), \
                     patch.object(github_api, "gh", side_effect=gh):
                    expected = {
                        "reservation": "pending, malformed or unreleased",
                        "linked-pr": "linked open delivery PR",
                        "goal-label": "Only an open non-meta issue in the active stage milestone",
                        "milestone": "Only an open non-meta issue in the active stage milestone",
                    }[race]
                    with self.assertRaisesRegex(ValueError, expected):
                        stage_gate._retire_item(REPO, roadmap(), 8, SHA, 1)

                self.assertEqual(mutations, ["edit"])
                self.assertEqual(self.issue["state"], "open")

    def test_recovery_only_cli_blocks_later_claim_until_interrupted_retirement_finishes(self):
        board = roadmap()
        claim = comment(3, "/claim token-same-run", owner=True)
        comments = [self.command, claim]
        mutations = []
        issue_state = self.issue
        failures = ["edit"]

        def api(_repo, endpoint, **kwargs):
            if endpoint == "issues/8":
                return issue_state
            self.assertEqual(endpoint, "issues/8/comments")
            self.assertEqual(kwargs["method"], "POST")
            receipt = comment(4, kwargs["fields"]["body"])
            comments.append(receipt)
            mutations.append("receipt")
            return receipt

        def gh(*args):
            action = args[1]
            mutations.append(action)
            if failures and failures[0] == action:
                failures.pop(0)
                raise github_api.GitHubError("simulated interruption before ready-label removal")
            if action == "edit":
                issue_state["labels"] = [
                    {"name": "goal:v0.1-foundation"}, {"name": "retired-by-maintainer"},
                ]
            elif action == "close":
                issue_state["state"] = "closed"
            else:
                self.fail(f"unexpected mutation {args}")

        def pages(_repo, endpoint, **_kwargs):
            if endpoint == "issues?state=all&milestone=3&per_page=100":
                return [issue_state]
            if endpoint == "issues?state=open&per_page=100":
                return [issue_state] if issue_state["state"] == "open" else []
            raise AssertionError(endpoint)

        def run_retirement_recovery():
            with patch.object(sys, "argv", ["stage_gate", "--recover-retirements-only"]):
                return stage_gate.main()

        with patch.object(github_api, "repository", return_value=REPO), \
             patch.object(stage_gate, "active_roadmap", return_value=board), \
             patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
             patch.object(github_api, "api", side_effect=api), \
             patch.object(github_api, "gh", side_effect=gh), \
             patch.object(stage_gate, "_main_sha", return_value=SHA), \
             patch.object(stage_gate, "_ensure_label"), \
             patch.object(stage_gate.claim_command, "linked_open_pr", return_value=None), \
             patch.object(command_queue, "pending_commands", return_value=[]), \
             patch.object(command_queue, "_current_run_start", return_value=None), \
             patch.object(command_queue, "_invoke") as invoke:
            # The first coordinator run writes the durable retirement receipt,
            # then fails before label removal. Its non-zero result stops the
            # following command_queue step in the workflow.
            self.assertEqual(run_retirement_recovery(), 1)
            self.assertEqual(mutations, ["receipt", "edit"])
            invoke.assert_not_called()

            # A surviving run resumes the exact receipt, removes readiness,
            # and closes the issue before the queue is allowed to scan claims.
            self.assertEqual(run_retirement_recovery(), 0)
            self.assertEqual(mutations, ["receipt", "edit", "edit", "close"])
            self.assertEqual(issue_state["state"], "closed")
            self.assertEqual(command_queue.recover(REPO), 0)
            invoke.assert_not_called()

    def test_recovery_only_replays_retirement_commands_in_global_comment_order(self):
        board = roadmap()
        issues = [
            {**self.issue, "number": 8},
            {**self.issue, "number": 9},
        ]
        comments = {
            8: [comment(5, f"/retire-stage-item #8 {SHA}", owner=True)],
            9: [comment(2, f"/retire-stage-item #9 {SHA}", owner=True)],
        }
        with patch.object(stage_gate, "active_roadmap", return_value=board), \
             patch.object(github_api, "pages", return_value=issues), \
             patch.object(github_api, "comment_pages", side_effect=lambda _, n: comments[n]), \
             patch.object(command_queue, "pending_commands", return_value=[]), \
             patch.object(stage_gate, "_retire_item") as retire:
            stage_gate.recover_retirements_only(REPO)
        self.assertEqual(retire.call_args_list, [
            call(REPO, board, 9, SHA, 2),
            call(REPO, board, 8, SHA, 5),
        ])

    def test_unstarted_retirement_blocked_by_existing_claim_does_not_deadlock_release_queue(self):
        board = roadmap()
        with patch.object(stage_gate, "active_roadmap", return_value=board), \
             patch.object(github_api, "pages", return_value=[self.issue]), \
             patch.object(github_api, "comment_pages", return_value=[self.command]), \
             patch.object(stage_gate, "_retire_item", side_effect=ValueError("active ClaimBot reservation")), \
             patch.object(command_queue, "pending_commands", return_value=[]), \
             patch.object(github_api, "api", return_value=self.issue):
            # There is no durable retirement receipt yet, so the queue must
            # remain able to process an earlier /unclaim or expiry command.
            stage_gate.recover_retirements_only(REPO)

    def test_stage_gate_uses_claimbot_lock_without_nested_acquisition(self):
        root = Path(__file__).resolve().parents[1] / ".github" / "workflows"
        source = (root / "governance-status-publisher.yml").read_text(encoding="utf-8")
        source, maintenance = source.split("\n  maintenance:\n", 1)
        self.assertEqual(source.count("group: agent-queue-claims"), 1)
        self.assertEqual(maintenance.count("group: agent-queue-claims"), 1)
        self.assertNotIn("scripts.governance.stage_gate", maintenance)
        self.assertIn("cancel-in-progress: false", source)
        self.assertIn("scripts.governance.command_queue --recover", source)
        self.assertIn("scripts.governance.stage_gate --refresh", source)
        self.assertIn("scripts.governance.stage_gate --recover-retirements-only", source)
        self.assertIn("scripts.governance.claim_expiry", source)
        self.assertIn("scripts.governance.auto_merge --refresh-batch", source)
        self.assertIn('cron: "*/5 * * * *"', source)
        self.assertEqual(source[source.index("jobs:"):].count("concurrency:"), 1)
        self.assertLess(source.index("stage_gate --recover-retirements-only"),
                        source.index("command_queue --recover"))
        self.assertLess(source.index("command_queue --recover"), source.index("claim_expiry"))
        self.assertLess(source.index("claim_expiry"), source.index("stage_gate --refresh"))


if __name__ == "__main__":
    unittest.main()
