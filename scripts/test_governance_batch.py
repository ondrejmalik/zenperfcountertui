#!/usr/bin/env python3
"""Regression tests for exact-head batch and stage authorization."""
from __future__ import annotations

import hashlib
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts.governance import auto_merge, github_api, repo_policy, stage_gate

REPO = "owner/repo"
A, B, C, D = (character * 40 for character in "abcd")
TIME = "2026-01-01T00:00:00Z"


def command(number, body, *, edited=False, time=TIME):
    return {"id": number, "created_at": time, "updated_at": "2026-01-02T00:00:00Z" if edited else time,
            "user": {"login": "owner"}, "author_association": "OWNER", "body": body}


def bot(number, body):
    return {"id": number, "created_at": TIME, "updated_at": TIME,
            "user": {"login": github_api.GITHUB_ACTIONS_BOT_LOGIN, "id": github_api.GITHUB_ACTIONS_BOT_ID},
            "body": body}


def authorization(number=2, candidate=A, command_id=1):
    digest = hashlib.sha256(f"49:{C}".encode()).hexdigest()
    marker = (f"<!-- zen2top-stage-batch: candidate={candidate} base={B} "
              f"branch=candidate/stage-test run=12345 manifest={digest} command={command_id} -->")
    return bot(number, f"PR #49 {C}\n{marker}")


class AuthorizationTests(unittest.TestCase):
    def test_revocation_before_delayed_authorization_is_permanent(self):
        comments = [command(1, f"/authorize-batch {A}"), command(2, f"/revoke-batch {A}"),
                    authorization(3), command(4, f"/authorize-batch {A}")]
        with patch.object(github_api, "comment_pages", return_value=comments):
            self.assertIsNone(auto_merge.load_authorization(REPO, {"number": 12}))
            self.assertEqual(auto_merge.load_authorization(REPO, {"number": 12}, include_revoked=True)["candidate"], A)
        self.assertIsNone(auto_merge.current_batch_command(REPO, comments, A))

    def test_bot_revocation_receipt_prevents_reuse_after_owner_comment_deleted(self):
        comments = [command(1, f"/authorize-batch {A}"), authorization(),
                    bot(3, f"<!-- zen2top-stage-batch-revoked: candidate={A} -->")]
        self.assertIsNone(auto_merge.current_batch_command(REPO, comments, A))
        comments[-1]["body"] = f"<!-- zen2top-stage-batch-invalidated: candidate={A} -->"
        self.assertIsNone(auto_merge.current_batch_command(REPO, comments, A))

    def test_deleted_edited_and_superseded_commands_fail_closed(self):
        original = command(1, f"/authorize-batch {A}")
        record = authorization()
        for comments in ([record], [command(1, f"/authorize-batch {A}", edited=True), record]):
            with patch.object(github_api, "comment_pages", return_value=comments):
                with self.assertRaisesRegex(ValueError, "original owner"):
                    auto_merge.load_authorization(REPO, {"number": 12})
        with patch.object(github_api, "comment_pages", return_value=[original, record, command(3, f"/authorize-batch {D}")]):
            self.assertIsNone(auto_merge.load_authorization(REPO, {"number": 12}))

    def test_duplicate_same_candidate_command_does_not_invalidate_original_record(self):
        comments = [command(1, f"/authorize-batch {A}"), authorization(), command(3, f"/authorize-batch {A}")]
        with patch.object(github_api, "comment_pages", return_value=comments):
            self.assertEqual(auto_merge.load_authorization(REPO, {"number": 12})["manifest"], {49: C})

    def test_fake_bot_identity_cannot_authorize(self):
        record = authorization()
        record["user"]["id"] = 42
        with patch.object(github_api, "comment_pages", return_value=[command(1, f"/authorize-batch {A}"), record]):
            self.assertIsNone(auto_merge.load_authorization(REPO, {"number": 12}))

    def test_revocation_receipt_is_written_before_cleanup(self):
        comments = [command(1, f"/revoke-batch {A}")]
        events = []
        with patch.object(github_api, "comment_pages", return_value=comments), \
             patch.object(github_api, "api", side_effect=lambda *a, **k: events.append("receipt")), \
             patch.object(auto_merge, "evaluate_batch", side_effect=lambda *a, **k: events.append("cleanup")):
            auto_merge.revoke_batch(REPO, {"number": 12}, A)
        self.assertEqual(events, ["receipt", "cleanup"])


class CandidateTreeTests(unittest.TestCase):
    def test_exact_tree_proof_rejects_extra_content_and_modified_trusted_workflow(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            def git(*args, check=True):
                return subprocess.run(["git", *args], cwd=root, capture_output=True, text=True,
                                      encoding="utf-8", check=check)
            def commit(path, content):
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(content, encoding="utf-8")
                git("add", path)
                git("commit", "-m", path)
                return git("rev-parse", "HEAD").stdout.strip()
            git("init", "-b", "main")
            git("config", "user.name", "Test")
            git("config", "user.email", "test@example.invalid")
            base = commit(".github/workflows/ci.yml", "trusted")
            git("checkout", "-b", "one")
            one = commit("one.txt", "one")
            git("checkout", "-b", "two", base)
            two = commit("two.txt", "two")
            git("checkout", "-b", "candidate", base)
            git("merge", "--no-ff", "one", "-m", "one")
            git("merge", "--no-ff", "two", "-m", "two")
            candidate = git("rev-parse", "HEAD").stdout.strip()
            extra = commit("extra.txt", "not in PRs")
            with patch.object(auto_merge, "_git", side_effect=git):
                self.assertTrue(auto_merge.candidate_tree_matches(candidate, base, {1: one, 2: two}))
                self.assertFalse(auto_merge.candidate_tree_matches(extra, base, {1: one, 2: two}))
                self.assertFalse(auto_merge.candidate_tree_matches(candidate, base, {1: one}))
            git("checkout", "-b", "changed-ci", base)
            changed_ci = commit(".github/workflows/ci.yml", "untrusted")
            with patch.object(auto_merge, "_git", side_effect=git):
                self.assertFalse(auto_merge.candidate_tree_matches(changed_ci, base, {3: changed_ci}))


class StatusTests(unittest.TestCase):
    def test_disable_batch_revokes_without_evaluating_or_enabling(self):
        prs = [{"number": 49, "state": "open", "head": {"sha": C}, "base": {"ref": "main"},
                "labels": [{"name": "stage-batch-authorized"}], "auto_merge": {"enabled_at": TIME}}]
        with patch.object(auto_merge, "_cleanup_inventory", return_value=(prs, [])), \
             patch.object(auto_merge, "_disable_batch") as disable, \
             patch.object(auto_merge, "evaluate_batch") as evaluate:
            auto_merge.disable_batch(REPO)
        disable.assert_called_once_with(REPO, prs)
        evaluate.assert_not_called()

    def test_missing_native_auto_merge_state_prevents_authorization_label_removal(self):
        malformed = {"number": 49, "state": "open", "labels": [{"name": "stage-batch-authorized"}]}
        with patch.object(github_api, "api", side_effect=[malformed, malformed]), patch.object(github_api, "gh") as gh:
            with self.assertRaisesRegex(github_api.GitHubError, "could not be proven disabled"):
                auto_merge._remove_authorization(REPO, 49)
        self.assertIn("--disable-auto", gh.call_args.args)
        self.assertEqual(gh.call_count, 1)

    def test_missing_initial_pr_detail_still_attempts_disable_and_verifies_before_label_removal(self):
        disabled = {"number": 49, "state": "open", "auto_merge": None,
                    "labels": [{"name": "stage-batch-authorized"}]}
        with patch.object(github_api, "api", side_effect=[github_api.GitHubError("read failed"), disabled]), \
             patch.object(github_api, "gh") as gh:
            auto_merge._remove_authorization(REPO, 49)
        self.assertIn("--disable-auto", gh.call_args_list[0].args)
        self.assertIn("DELETE", gh.call_args_list[1].args)

    def test_authorization_label_is_removed_only_after_fresh_native_request_is_null(self):
        active = {"number": 49, "state": "open", "auto_merge": {"enabled_at": TIME},
                  "labels": [{"name": "stage-batch-authorized"}]}
        disabled = {"number": 49, "state": "open", "auto_merge": None,
                    "labels": [{"name": "stage-batch-authorized"}]}
        with patch.object(github_api, "api", side_effect=[active, disabled]), \
             patch.object(github_api, "gh") as gh:
            auto_merge._remove_authorization(REPO, 49)
        self.assertIn("--disable-auto", gh.call_args_list[0].args)
        self.assertIn("DELETE", gh.call_args_list[1].args)

    def test_cleanup_continues_after_one_pr_detail_fetch_fails_but_reports_incomplete_inventory(self):
        first = {"number": 49, "state": "open", "labels": [{"name": "stage-batch-authorized"}]}
        second = {"number": 50, "state": "open", "head": {"sha": D}, "base": {"ref": "main"},
                  "labels": [{"name": "stage-batch-authorized"}], "auto_merge": {"enabled_at": TIME}}
        with patch.object(github_api, "pages", return_value=[first, {"number": 50, "state": "open"}]), \
             patch.object(github_api, "api", side_effect=[github_api.GitHubError("detail unavailable"), second]), \
             patch.object(repo_policy, "trusted_producer_ready", return_value=False), \
             patch.object(auto_merge, "_remove_authorization") as remove:
            with self.assertRaisesRegex(github_api.GitHubError, "detail fetch failed"):
                auto_merge.disable_batch(REPO)
        self.assertEqual([call.args for call in remove.call_args_list], [(REPO, 49), (REPO, 50)])

    def test_disable_batch_cli_uses_only_the_revocation_path(self):
        with patch.object(auto_merge.github_api, "repository", return_value=REPO), \
             patch.object(auto_merge, "disable_batch") as disable, \
             patch.object(auto_merge, "evaluate_batch") as evaluate, \
             patch("sys.argv", ["auto_merge", "--disable-batch"]):
            self.assertEqual(auto_merge.main(), 0)
        disable.assert_called_once_with(REPO)
        evaluate.assert_not_called()

    def test_exact_head_status_and_idempotence(self):
        identity = {"app_id": 9876, "bot_login": "zen2top-status[bot]", "bot_user_id": 8765}
        with patch.object(github_api, "trusted_producer_identity", return_value=identity), \
             patch.object(github_api, "installation_access_token", return_value="app-token"), \
             patch.object(github_api, "pages", return_value=[]), patch.object(github_api, "api") as api:
            auto_merge.publish_status(REPO, A, False)
        self.assertEqual(api.call_args.args, (REPO, f"statuses/{A}"))
        self.assertEqual(api.call_args.kwargs["body"]["state"], "failure")
        self.assertEqual(api.call_args.kwargs["body"]["context"], auto_merge.BATCH_STATUS)
        previous = {"context": auto_merge.BATCH_STATUS, "state": "failure", "created_at": TIME,
                    "creator": {"login": identity["bot_login"], "id": identity["bot_user_id"]},
                    "description": api.call_args.kwargs["body"]["description"]}
        with patch.object(github_api, "trusted_producer_identity", return_value=identity), \
             patch.object(github_api, "installation_access_token", return_value="app-token"), \
             patch.object(github_api, "is_trusted_producer_status", return_value=True), \
             patch.object(github_api, "pages", return_value=[previous]), patch.object(github_api, "api") as api:
            auto_merge.publish_status(REPO, A, False)
            api.assert_not_called()

    def test_paginated_conversations_fail_closed(self):
        def page(resolved, next_page):
            return {"data": {"repository": {"pullRequest": {"reviewThreads": {
                "nodes": [{"isResolved": resolved}], "pageInfo": {"hasNextPage": next_page, "endCursor": "cursor"}
            }}}}}
        with patch.object(github_api, "gh", return_value=json.dumps([page(True, True), page(True, False)])):
            self.assertTrue(auto_merge.conversations_resolved(REPO, 49))
        with patch.object(github_api, "gh", return_value=json.dumps([page(True, True), page(False, False)])):
            self.assertFalse(auto_merge.conversations_resolved(REPO, 49))
        with patch.object(github_api, "gh", return_value=json.dumps([page(True, True)])):
            with self.assertRaisesRegex(github_api.GitHubError, "pagination"):
                auto_merge.conversations_resolved(REPO, 49)

    def test_pr_list_fetches_full_open_pr(self):
        listed = {"number": 49, "state": "open"}
        full = {**listed, "mergeable": True, "mergeable_state": "blocked"}
        with patch.object(github_api, "pages", return_value=[listed]), patch.object(github_api, "api", return_value=full) as api:
            self.assertEqual(auto_merge.fetch_prs(REPO), [full])
        api.assert_called_once_with(REPO, "pulls/49")

    def test_only_one_head_is_authorized_and_failure_blocks_old_heads(self):
        def pr(number, head):
            return {"number": number, "state": "open", "head": {"sha": head},
                    "base": {"ref": "main"}, "labels": []}
        prs = [pr(49, C), pr(50, D)]
        auth = {"candidate": A, "base": B, "manifest": {49: C, 50: D}}
        roadmap = {"number": 12}
        with patch.object(github_api, "pages", return_value=prs), \
             patch.object(auto_merge, "fetch_prs", return_value=prs), \
             patch.object(auto_merge, "active_roadmap", return_value=roadmap), \
             patch.object(auto_merge, "load_authorization", return_value=auth), \
             patch.object(auto_merge, "_validated_snapshot", return_value=(auth, prs, "validated")), \
             patch.object(auto_merge, "policy_ready", return_value=True), \
             patch.object(repo_policy, "trusted_producer_ready", return_value=True), \
             patch.object(stage_gate, "_main_sha", return_value=B), \
             patch.object(github_api, "api", return_value={"number": 50, "state": "open", "auto_merge": None, "labels": []}), \
             patch.object(auto_merge, "publish_status") as statuses, \
             patch.object(github_api, "gh") as merge:
            self.assertTrue(auto_merge.evaluate_batch(REPO)[0])
            self.assertEqual([call.args for call in statuses.call_args_list], [(REPO, D, False), (REPO, C, True)])
            merge.assert_called_once_with("pr", "merge", "49", "--auto", "--squash", "--match-head-commit", C, "-R", REPO)
        with patch.object(github_api, "pages", return_value=prs), \
             patch.object(auto_merge, "fetch_prs", return_value=prs), \
             patch.object(auto_merge, "active_roadmap", return_value=roadmap), \
             patch.object(auto_merge, "load_authorization", return_value=auth), \
             patch.object(auto_merge, "_validated_snapshot", return_value=(auth, prs, "validated")), \
             patch.object(auto_merge, "policy_ready", return_value=False), \
             patch.object(repo_policy, "trusted_producer_ready", return_value=True), \
             patch.object(auto_merge, "_cleanup_inventory", return_value=(prs, [])), \
             patch.object(auto_merge, "_remove_authorization"), \
             patch.object(auto_merge, "publish_status") as statuses, \
             patch.object(github_api, "gh") as merge:
            self.assertFalse(auto_merge.evaluate_batch(REPO)[0])
            self.assertTrue(all(call.args[-1] is False for call in statuses.call_args_list))
            merge.assert_not_called()

    def test_revocation_arriving_during_success_status_publication_blocks_auto_merge(self):
        prs = [{"number": 49, "state": "open", "head": {"sha": C}, "base": {"ref": "main"}, "labels": []}]
        auth = {"candidate": A, "base": B, "manifest": {49: C}}
        roadmap = {"number": 12}
        invalidated = bot(90, f"<!-- zen2top-stage-batch-invalidated: candidate={A} -->")
        with patch.object(github_api, "pages", return_value=prs), \
             patch.object(auto_merge, "fetch_prs", return_value=prs), \
             patch.object(auto_merge, "active_roadmap", return_value=roadmap), \
             patch.object(auto_merge, "load_authorization", side_effect=[auth, auth, None]), \
             patch.object(auto_merge, "_validated_snapshot", return_value=(auth, prs, "validated")) as snapshot, \
             patch.object(auto_merge, "policy_ready", return_value=True), \
             patch.object(repo_policy, "trusted_producer_ready", return_value=True), \
             patch.object(stage_gate, "_main_sha", return_value=B), \
             patch.object(auto_merge, "_cleanup_inventory", return_value=(prs, [])), \
             patch.object(auto_merge, "_remove_authorization"), \
             patch.object(auto_merge, "trusted_bot", return_value=True), \
             patch.object(github_api, "comment_pages", return_value=[invalidated]), \
             patch.object(auto_merge, "publish_status") as statuses, \
             patch.object(github_api, "gh") as merge:
            ok, detail = auto_merge.evaluate_batch(REPO)
        self.assertFalse(ok)
        self.assertIn("immediately before Auto-Merge enablement", detail)
        self.assertEqual(snapshot.call_count, 3)
        self.assertIn((REPO, C, True), [call.args for call in statuses.call_args_list])
        self.assertGreaterEqual([call.args for call in statuses.call_args_list].count((REPO, C, False)), 2)
        merge.assert_not_called()

    def test_untrusted_producer_cannot_publish_even_failure_or_success_status(self):
        with patch.object(github_api, "trusted_producer_identity",
                          side_effect=github_api.GitHubError("workflow provenance missing")), \
             patch.object(github_api, "api") as api:
            with self.assertRaisesRegex(github_api.GitHubError, "workflow provenance"):
                auto_merge.publish_status(REPO, A, True)
            with self.assertRaisesRegex(github_api.GitHubError, "workflow provenance"):
                auto_merge.publish_status(REPO, A, False)
        api.assert_not_called()

    def test_unexpected_policy_evaluation_failure_still_disables_native_request(self):
        pr = {"number": 49, "state": "open", "head": {"sha": C}, "base": {"ref": "main"},
              "labels": [{"name": "stage-batch-authorized"}], "auto_merge": {"enabled_at": TIME}}
        prs = [pr]
        auth = {"candidate": A, "base": B, "manifest": {49: C}}
        with patch.object(github_api, "pages", return_value=prs), \
             patch.object(auto_merge, "fetch_prs", return_value=prs), \
             patch.object(auto_merge, "_cleanup_inventory", return_value=(prs, [])), \
             patch.object(auto_merge, "active_roadmap", return_value={"number": 12}), \
             patch.object(auto_merge, "load_authorization", return_value=auth), \
             patch.object(auto_merge, "_validated_snapshot", return_value=(auth, prs, "validated")), \
             patch.object(auto_merge, "policy_ready", side_effect=AttributeError("missing producer contract")), \
             patch.object(repo_policy, "trusted_producer_ready", return_value=False), \
             patch.object(auto_merge, "publish_status") as statuses, \
             patch.object(auto_merge, "_remove_authorization") as remove:
            passed, detail = auto_merge.evaluate_batch(REPO)
        self.assertFalse(passed)
        self.assertIn("missing producer contract", detail)
        statuses.assert_not_called()
        remove.assert_called_once_with(REPO, 49)

    def test_cleanup_attempts_every_head_when_one_status_or_label_response_is_malformed(self):
        prs = [
            {"number": 49, "state": "open", "head": {"sha": C}, "base": {"ref": "main"},
             "labels": "malformed", "auto_merge": {"enabled_at": TIME}},
            {"number": 50, "state": "open", "head": {"sha": D}, "base": {"ref": "main"},
             "labels": [{"name": "stage-batch-authorized"}], "auto_merge": {"enabled_at": TIME}},
        ]
        with patch.object(repo_policy, "trusted_producer_ready", return_value=True), \
             patch.object(auto_merge, "publish_status", side_effect=[RuntimeError("publisher failure"), None]) as status, \
             patch.object(auto_merge, "_remove_authorization") as remove:
            with self.assertRaisesRegex(github_api.GitHubError, "Could not fully disable"):
                auto_merge._disable_batch(REPO, prs)
        self.assertEqual(status.call_count, 2)
        self.assertEqual(remove.call_count, 2)
        self.assertEqual([call.args[1] for call in remove.call_args_list], [49, 50])


class StageApprovalTests(unittest.TestCase):
    def test_stage_approval_requires_live_owner_command_and_unchanged_audit(self):
        body = (f"{stage_gate.REVIEW_META_START}\n**Audit State:** awaiting-approval\n"
                f"**Audited Main SHA:** {A}\n**Audit Range:** {B}..{A}\n{stage_gate.REVIEW_META_END}\nAudit.")
        digest = stage_gate._audit_digest(body)
        ready = bot(0, f"<!-- stage-audit-ready: sha={A} audit={digest} generation=0 -->")
        record = bot(2, f"<!-- stage-approval: {A} command=1 audit={digest} generation=0 -->")
        comments = [ready, command(1, f"/approve-stage {A}"), record]
        with patch.object(github_api, "comment_pages", return_value=comments):
            self.assertTrue(stage_gate._stage_approval_recorded(REPO, 27, A, body))
            self.assertTrue(stage_gate._stage_approval_recorded(REPO, 27, A, body.replace("awaiting-approval", "approved")))
            self.assertFalse(stage_gate._stage_approval_recorded(REPO, 27, A, body + "Changed audit"))
        with patch.object(github_api, "comment_pages", return_value=[command(1, f"/approve-stage {A}", edited=True), record]):
            self.assertFalse(stage_gate._stage_approval_recorded(REPO, 27, A, body))


if __name__ == "__main__":
    unittest.main()
