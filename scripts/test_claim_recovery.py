#!/usr/bin/env python3
"""Exercise ClaimBot recovery against changing live state and failed API writes."""
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.gh_ci import claim_command


TOKEN = "first-token"
REPO = "owner/repo"
NUMBER = "12"
HEAD = "2" * 40


class ClaimState:
    """An in-memory GitHub state; each simulated invocation fetches live state."""

    def __init__(self, role="review"):
        self.role = role
        self.label = claim_command.CLAIM_LABEL[role]
        self.command = {"review": "/claim-review", "fix": "/claim-fix", "implement": "/claim"}[role]
        required = {"review": "needs-review", "fix": "changes-requested", "implement": "ready"}[role]
        self.labels = {required}
        self.item = {"state": "open", "body": "### Touch Scope\n- `crates/core/src`"}
        if role != "implement":
            self.item["pull_request"] = {}
        self.draft = False
        self.head = HEAD
        self.board = f"**Stage Gate:** `active`\n## {claim_command.QUEUE[role]}. Queue\n| #{NUMBER} |"
        self.comments = []
        self.open_prs = []
        self.files = {}
        self.reservations = []
        self.fail = None
        self.native_pages = {}
        self.native_requests = []
        self.before_comment_read = None
        self.before_item_read = None

    def api(self, repo, endpoint):
        if endpoint == f"issues/{NUMBER}":
            if self.before_item_read:
                self.before_item_read()
            return {**self.item, "labels": [{"name": label} for label in self.labels]}
        if endpoint == f"pulls/{NUMBER}":
            return {"draft": self.draft, "head": {"sha": self.head}}
        raise AssertionError(endpoint)

    def pages(self, repo, endpoint):
        if endpoint == f"issues/{NUMBER}/comments?per_page=100":
            if self.before_comment_read:
                self.before_comment_read()
            return [dict(comment) for comment in self.comments]
        if endpoint == "issues?state=open&labels=roadmap,stage%3Aactive&per_page=100":
            return [{"body": self.board}]
        if endpoint.startswith("issues?state=open&labels=in"):
            return self.reservations
        if endpoint == "pulls?state=open&per_page=100":
            return self.open_prs
        if endpoint.startswith("pulls/") and "/files?" in endpoint:
            return self.files.get(int(endpoint.split("/")[1]), [])
        raise AssertionError(endpoint)

    def gh(self, *args):
        if args[:2] == ("api", "graphql"):
            fields = dict(arg.split("=", 1) for arg in args[2:] if "=" in arg)
            assert fields["owner"] == "owner" and fields["name"] == "repo"
            assert "closingIssuesReferences(first: 100, after: $cursor)" in fields["query"]
            key = (int(fields["number"]), fields.get("cursor"))
            self.native_requests.append(key)
            response = self.native_pages.get(key, native_page())
            if isinstance(response, Exception):
                raise response
            return json.dumps(response)
        method = args[2]
        if method == "DELETE":
            if self.fail == "delete":
                raise RuntimeError("label deletion failed")
            self.labels.remove(args[3].rsplit("/", 1)[1])
        elif args[-1].startswith("labels[]="):
            if self.fail == "label":
                self.fail = None
                raise RuntimeError("label write failed")
            self.labels.add(args[-1].split("=", 1)[1])
        elif args[-1].startswith("body="):
            body = args[-1][5:]
            if self.fail == "grant" and "Claim granted" in body:
                self.fail = None
                raise RuntimeError("grant receipt write failed")
            if self.fail == "release" and claim_command.RELEASE.search(body):
                raise RuntimeError("release receipt write failed")
            created = datetime.now(timezone.utc).isoformat()
            self.comments.append({
                "id": len(self.comments) + 1,
                "user": {"login": "github-actions[bot]"},
                "body": body,
                "created_at": created,
                "updated_at": created,
            })
        else:
            raise AssertionError(args)
        return ""

    def run(self, command=None, token=TOKEN, author="shared", association="OWNER", mode="active"):
        env = dict(REPO=REPO, ISSUE=NUMBER, AUTHOR=author, ASSOCIATION=association,
                   MODE=mode, BODY=f"{command or self.command} {token}")
        with ExitStack() as stack:
            stack.enter_context(patch.dict(os.environ, env))
            for name in ("api", "pages", "gh"):
                stack.enter_context(patch.object(claim_command, name, getattr(self, name)))
            return claim_command.main()

    def age_receipt(self, hours):
        self.comments[-1]["created_at"] = (datetime.now(timezone.utc) - timedelta(hours=hours)).isoformat()
        self.comments[-1]["updated_at"] = self.comments[-1]["created_at"]


def native_page(issues=(), cursor=None):
    return {"data": {"repository": {"pullRequest": {"closingIssuesReferences": {
        "nodes": [{"number": number, "repository": {"nameWithOwner": repo}} for repo, number in issues],
        "pageInfo": {"hasNextPage": cursor is not None, "endCursor": cursor},
    }}}}}


class ClaimRecoveryTests(unittest.TestCase):
    def test_pr_grant_and_release_are_bound_to_original_head_and_grant(self):
        for role in ("review", "fix"):
            with self.subTest(role=role):
                state = ClaimState(role)
                self.assertEqual(state.run(), 0)
                grant = state.comments[-1]
                identity = (role, TOKEN, "shared", NUMBER, HEAD)
                self.assertEqual(claim_command.RECEIPT.search(grant["body"]).groups(), identity)
                state.head = "3" * 40
                self.assertEqual(state.run("/unclaim"), 0)
                release = state.comments[-1]
                self.assertEqual(claim_command.RELEASE.search(release["body"]).groups(),
                                 (*identity, str(grant["id"])))
                self.assertNotIn(state.label, state.labels)
                # Re-adding a label manually cannot resurrect a released claim.
                state.labels.add(state.label)
                self.assertEqual(state.run(), 0)
                self.assertIn("another session", state.comments[-1]["body"])

    def test_head_change_cannot_renew_a_bound_grant_or_recover_pending(self):
        for pending in (False, True):
            with self.subTest(pending=pending):
                state = self.interrupted_grant("review") if pending else ClaimState()
                if not pending:
                    self.assertEqual(state.run(), 0)
                state.head = "3" * 40
                self.assertEqual(state.run(), 0)
                self.assertIn("not bound to this PR head", state.comments[-1]["body"])
                self.assertEqual(state.label in state.labels, not pending)
                self.assertFalse(any(match and match[5] == state.head for match in
                                     (claim_command.RECEIPT.search(c["body"]) for c in state.comments)))

    def test_failed_or_denied_release_has_no_successful_receipt(self):
        for failure in ("delete", "release", "wrong owner", "wrong token"):
            with self.subTest(failure=failure):
                state = ClaimState()
                self.assertEqual(state.run(), 0)
                if failure in {"delete", "release"}:
                    state.fail = failure
                    with self.assertRaises(RuntimeError):
                        state.run("/unclaim")
                else:
                    self.assertEqual(state.run("/unclaim", author="different" if failure == "wrong owner" else "shared",
                                               token="other-token" if failure == "wrong token" else TOKEN), 0)
                self.assertFalse(any(claim_command.RELEASE.search(c["body"]) for c in state.comments))
                self.assertEqual(state.label in state.labels, failure != "release")

    def interrupted_grant(self, role):
        state = ClaimState(role)
        state.fail = "grant"
        with self.assertRaisesRegex(RuntimeError, "grant receipt write failed"):
            state.run()
        self.assertIn(state.label, state.labels)
        self.assertIsNotNone(claim_command.PENDING.search(state.comments[-1]["body"]))
        return state

    def assert_denied_and_released(self, state):
        self.assertEqual(state.run(), 0)
        self.assertNotIn(state.label, state.labels)
        self.assertIn("Claim denied", state.comments[-1]["body"])
        self.assertFalse(any(claim_command.RECEIPT.search(c["body"]) for c in state.comments))

    def test_pending_pr_rechecks_draft_and_required_labels(self):
        for role in ("review", "fix"):
            for change in ("draft", "required label", "queue", "blocked"):
                with self.subTest(role=role, change=change):
                    state = self.interrupted_grant(role)
                    if change == "draft":
                        state.draft = True
                    elif change == "required label":
                        state.labels.discard("needs-review" if role == "review" else "changes-requested")
                    elif change == "queue":
                        state.board = state.board.replace(f"#{NUMBER}", "#999")
                    else:
                        state.labels.add("blocked")
                    self.assert_denied_and_released(state)

    def test_pending_implementation_rechecks_ready_scope_and_open_prs(self):
        for change in ("ready", "scope", "other claim", "open PR", "delivery", "gate"):
            with self.subTest(change=change):
                state = self.interrupted_grant("implement")
                if change == "ready":
                    state.labels.remove("ready")
                elif change == "scope":
                    state.item["body"] = ""
                elif change == "other claim":
                    state.reservations.append({"number": 23, "body": state.item["body"]})
                elif change == "open PR":
                    state.open_prs.append({"number": 23, "body": ""})
                    state.files[23] = [{"filename": "crates/core/src/lib.rs"}]
                elif change == "delivery":
                    state.open_prs.append({"number": 23, "body": "Part of #12"})
                else:
                    state.board = state.board.replace("`active`", "`awaiting-human-review`")
                self.assert_denied_and_released(state)

    def test_invalid_retry_cannot_release_someone_elses_pending_claim(self):
        state = self.interrupted_grant("review")
        state.draft = True
        for token, author in (("other-token", "shared"), (TOKEN, "different-user")):
            self.assertEqual(state.run(token=token, author=author), 0)
            self.assertIn(state.label, state.labels)
            self.assertIn("another session", state.comments[-1]["body"])
        self.assert_denied_and_released(state)

    def test_invalid_renewal_keeps_established_grant_without_new_receipt(self):
        for role in ("review", "fix", "implement"):
            with self.subTest(role=role):
                state = ClaimState(role)
                self.assertEqual(state.run(), 0)
                state.labels.add("blocked")
                self.assertEqual(state.run(), 0)
                self.assertIn(state.label, state.labels)
                self.assertIn("Claim denied", state.comments[-1]["body"])
                self.assertEqual(sum(bool(claim_command.RECEIPT.search(c["body"])) for c in state.comments), 1)

    def test_recovery_after_failed_label_write_rechecks_before_reserving(self):
        state = ClaimState()
        state.fail = "label"
        with self.assertRaisesRegex(RuntimeError, "label write failed"):
            state.run()
        self.assertNotIn(state.label, state.labels)
        state.draft = True
        self.assert_denied_and_released(state)
        state.draft = False
        self.assertEqual(state.run(token="fresh-token"), 0)
        self.assertIn("Claim granted for `fresh-token`", state.comments[-1]["body"])

    def test_expiry_preserves_linked_open_delivery_even_when_scope_disjoint(self):
        for link in ("Closes #12", "Part of #12", "Fixes owner/repo#12",
                     "Resolves https://github.com/owner/repo/issues/12"):
            with self.subTest(link=link):
                state = ClaimState("implement")
                self.assertEqual(state.run(), 0)
                state.age_receipt(49)
                state.open_prs.append({"number": 23, "body": link, "draft": True})
                self.assertEqual(state.run("/expire-claim"), 0)
                self.assertIn(state.label, state.labels)
                self.assertIn("linked open PR #23", state.comments[-1]["body"])
                state.open_prs.clear()
                self.assertEqual(state.run("/expire-claim"), 0)
                self.assertNotIn(state.label, state.labels)

    def test_expiry_does_not_confuse_other_issue_or_repo_links(self):
        state = ClaimState("implement")
        self.assertEqual(state.run(), 0)
        state.age_receipt(49)
        state.open_prs.append({"number": 23, "body": "Closes #123\nFixes other/repo#12"})
        self.assertEqual(state.run("/expire-claim"), 0)
        self.assertNotIn(state.label, state.labels)

    def test_recent_renewal_prevents_expiration(self):
        state = ClaimState("review")
        self.assertEqual(state.run(), 0)
        state.age_receipt(4)
        self.assertEqual(state.run(), 0)
        self.assertEqual(state.run("/expire-claim"), 0)
        self.assertIn(state.label, state.labels)
        state.age_receipt(4)
        self.assertEqual(state.run("/expire-claim", association="MEMBER"), 0)
        self.assertIn(state.label, state.labels)

    def test_native_link_on_later_page_blocks_grant_and_expiry(self):
        for existing in (False, True):
            with self.subTest(existing=existing):
                state = ClaimState("implement")
                if existing:
                    self.assertEqual(state.run(), 0)
                    state.age_receipt(49)
                state.open_prs.extend([{"number": 23, "body": ""}, {"number": 24, "body": ""}])
                state.native_pages[(24, None)] = native_page([("other/repo", 12), (REPO, 123)], "next-page")
                state.native_pages[(24, "next-page")] = native_page([("OWNER/REPO", 12)])
                self.assertEqual(state.run("/expire-claim" if existing else None), 0)
                self.assertEqual(state.native_requests, [(23, None), (24, None), (24, "next-page")])
                self.assertEqual(state.label in state.labels, existing)
                self.assertIn("linked open PR #24", state.comments[-1]["body"])

    def test_native_link_lookup_fails_closed_on_errors_and_bad_pagination(self):
        invalid = [
            {"errors": [{"message": "not authorized"}], **native_page()},
            {"data": {"repository": None}},
            {"data": {"repository": {"pullRequest": {"closingIssuesReferences": None}}}},
            native_page(cursor="loop"),
            RuntimeError("GraphQL unavailable"),
        ]
        for response in invalid:
            for existing in (False, True):
                with self.subTest(response=response, existing=existing):
                    state = ClaimState("implement")
                    if existing:
                        self.assertEqual(state.run(), 0)
                        state.age_receipt(49)
                    state.open_prs.append({"number": 23, "body": ""})
                    state.native_pages[(23, None)] = response
                    state.native_pages[(23, "loop")] = response
                    with self.assertRaises(RuntimeError):
                        state.run("/expire-claim" if existing else None)
                    self.assertEqual(state.label in state.labels, existing)
                    self.assertEqual(len(state.comments), 2 if existing else 0)

    def test_paused_queue_denies_grants_but_allows_release_and_expiry(self):
        state = ClaimState()
        self.assertEqual(state.run(mode="paused"), 0)
        self.assertIn("queue is paused", state.comments[-1]["body"])
        self.assertNotIn(state.label, state.labels)
        self.assertEqual(state.run(), 0)
        self.assertEqual(state.run(mode="paused"), 0)
        self.assertIn("queue is paused", state.comments[-1]["body"])
        self.assertIn(state.label, state.labels)
        self.assertEqual(state.run("/unclaim", mode="paused"), 0)
        self.assertNotIn(state.label, state.labels)
        self.assertEqual(state.run(), 0)
        state.age_receipt(4)
        self.assertEqual(state.run("/expire-claim", mode="paused"), 0)
        self.assertNotIn(state.label, state.labels)

        pending = self.interrupted_grant("review")
        self.assertEqual(pending.run(mode="paused"), 0)
        self.assertIn("queue is paused", pending.comments[-1]["body"])
        self.assertNotIn(pending.label, pending.labels)

    def test_deletion_rechecks_receipt_and_label(self):
        for operation in ("pending", "unclaim", "expire"):
            for change in ("receipt", "renewal", "label"):
                with self.subTest(operation=operation, change=change):
                    state = self.interrupted_grant("review") if operation == "pending" else ClaimState()
                    if operation != "pending":
                        self.assertEqual(state.run(), 0)
                    if operation == "expire":
                        state.age_receipt(4)
                    if operation == "pending":
                        state.draft = True
                    reads = 0

                    def change_before_second_read():
                        nonlocal reads
                        reads += 1
                        if reads != 2:
                            return
                        if change == "label":
                            state.labels.remove(state.label)
                        else:
                            token = TOKEN if change == "renewal" else "other-token"
                            state.comments.append({
                                "user": {"login": "github-actions[bot]"},
                                "body": f"🤖 Agent: ClaimBot | Claim granted for `{token}` (review) to @shared.\n\n"
                                        f"<!-- agent-claim:review {token} shared -->",
                                "created_at": datetime.now(timezone.utc).isoformat(),
                            })

                    if change == "label":
                        state.before_item_read = change_before_second_read
                    else:
                        state.before_comment_read = change_before_second_read
                    command = {"pending": None, "unclaim": "/unclaim", "expire": "/expire-claim"}[operation]
                    self.assertEqual(state.run(command), 0)
                    self.assertEqual(state.label in state.labels, change != "label")
                    self.assertIn("reservation changed", state.comments[-1]["body"])

    def test_linked_delivery_keeps_established_reservation_without_renewal(self):
        state = ClaimState("implement")
        self.assertEqual(state.run(), 0)
        state.open_prs.append({"number": 23, "body": "Closes #12"})
        self.assertEqual(state.run(), 0)
        self.assertIn("linked open PR", state.comments[-1]["body"])
        self.assertIn(state.label, state.labels)
        self.assertEqual(state.run(token="other-token"), 0)
        self.assertIn("another session", state.comments[-1]["body"])
        self.assertEqual(state.run("/unclaim"), 0)
        self.assertEqual(state.run(token="other-token"), 0)
        self.assertIn("linked open PR", state.comments[-1]["body"])
        self.assertNotIn(state.label, state.labels)


if __name__ == "__main__":
    unittest.main()
