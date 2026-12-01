from __future__ import annotations

from datetime import datetime, timedelta, timezone
import unittest
from unittest.mock import patch

from scripts.governance import command_queue, github_api, stage_gate


def comment(comment_id: int, body: str, *, login: str = "agent", association: str = "COLLABORATOR",
            created: datetime | None = None, updated: datetime | None = None) -> dict:
    when = created or datetime(2026, 11, 30, tzinfo=timezone.utc) + timedelta(seconds=comment_id)
    changed = updated or when
    return {
        "id": comment_id, "body": body, "created_at": when.isoformat(), "updated_at": changed.isoformat(),
        "user": {
            "login": login,
            "id": github_api.GITHUB_ACTIONS_BOT_ID if login == github_api.GITHUB_ACTIONS_BOT_LOGIN else 12345,
        },
        "author_association": association,
    }


def bot_comment(comment_id: int, body: str, *, created: datetime | None = None) -> dict:
    return comment(comment_id, body, login="github-actions[bot]", association="NONE", created=created)


def started(source: dict, command: str, comment_id: int) -> dict:
    return bot_comment(
        comment_id,
        f"ClaimBot command comment #{source['id']} started ({command}).\n\n"
        f"{command_queue._started_marker(source, command)}",
    )


def processed(source: dict, comment_id: int) -> dict:
    marker = f"<!-- governance-command-processed: source={source['id']} digest=" \
        f"{command_queue._digest(source['body'])} -->"
    return bot_comment(comment_id, f"ClaimBot command comment #{source['id']} processed.\n\n{marker}")


class DurableClaimCommandQueueTests(unittest.TestCase):
    def setUp(self):
        self.pending_retirement_barriers_impl = command_queue._pending_retirement_barriers
        self.retirement_barriers = patch.object(command_queue, "_pending_retirement_barriers", return_value={})
        self.retirement_barriers.start()
        self.addCleanup(self.retirement_barriers.stop)

    def test_burst_is_replayed_in_global_comment_order_and_marked_exactly_once(self):
        first = comment(10, "/claim token-first")
        second = comment(11, "/claim-review token-second")
        items = [{"number": 1, "state": "open"}, {"number": 2, "state": "open"}]
        comments = {1: [first], 2: [second]}
        calls = []
        next_comment_id = 100

        def pages(_repo, endpoint, **_kwargs):
            if endpoint == "issues?state=open&per_page=100":
                return items
            raise AssertionError(endpoint)

        def comment_pages(_repo, number):
            return list(comments[number])

        def invoke(_repo, number, source, _match, _mode):
            calls.append((number, source["id"]))

        def api(_repo, endpoint, *, method="GET", fields=None, body=None):
            number = int(endpoint.split("/")[1])
            nonlocal next_comment_id
            comments[number].append(bot_comment(next_comment_id, fields["body"]))
            next_comment_id += 1
            return {"id": 200 + len(calls)}

        with patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "comment_pages", side_effect=comment_pages), \
             patch.object(command_queue, "_invoke", side_effect=invoke), \
             patch.object(github_api, "api", side_effect=api), \
             patch.object(command_queue, "_current_run_start", return_value=None):
            self.assertEqual(command_queue.recover("owner/repo"), 2)
            self.assertEqual(command_queue.recover("owner/repo"), 0)
        self.assertEqual(calls, [(1, 10), (2, 11)])

    def test_recovery_after_claimbot_terminal_reply_does_not_duplicate_command(self):
        source = comment(10, "/claim token-reply")
        marker = started(source, "claim", 11)
        reply = bot_comment(
            12,
            "🤖 Agent: ClaimBot | Claim granted for `token-reply` (implement) to @agent.\n\n"
            "<!-- agent-claim:implement token-reply agent -->",
        )
        comments = [source, marker, reply]
        writes = []
        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", return_value=comments), \
             patch.object(command_queue, "_invoke", side_effect=AssertionError("must not replay grant")), \
             patch.object(github_api, "api", side_effect=lambda *a, **k: writes.append(k["fields"]["body"])), \
             patch.object(command_queue, "_current_run_start", return_value=None):
            self.assertEqual(command_queue.recover("owner/repo"), 1)
        self.assertIn("source=10", writes[0])

    def test_start_marker_is_written_immediately_before_claimbot_invocation(self):
        source = comment(10, "/claim token-start")
        events = []

        def api(_repo, _endpoint, *, method="GET", fields=None, body=None):
            marker_body = fields["body"]
            events.append("start" if "governance-command-started:" in marker_body else "processed")
            return {"id": 100 + len(events)}

        def invoke(*_args):
            events.append("invoke")

        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", return_value=[source]), \
             patch.object(command_queue, "_invoke", side_effect=invoke), \
             patch.object(github_api, "api", side_effect=api), \
             patch.object(command_queue, "_current_run_start", return_value=None):
            self.assertEqual(command_queue.recover("owner/repo"), 1)
        self.assertEqual(events, ["start", "invoke", "processed"])

    def test_source_edit_or_deletion_after_queue_snapshot_prevents_claimbot_invocation(self):
        source = comment(10, "/claim token-source-race")
        match = command_queue.claim_command.COMMAND.fullmatch(source["body"])
        queued = [(command_queue._time(source["created_at"]), source["id"], 1, source, [source], match)]
        edited_body = {**source, "body": "/claim token-source-race-edited",
                       "updated_at": (datetime.fromisoformat(source["updated_at"]) + timedelta(seconds=1)).isoformat()}
        changed_author = {**source, "user": {**source["user"], "id": 67890}}
        changed_login = {**source, "user": {**source["user"], "login": "renamed-agent"}}
        changed_association = {**source, "author_association": "OWNER"}
        changed_timestamp = {**source, "created_at": (datetime.fromisoformat(source["created_at"])
                                                        + timedelta(seconds=1)).isoformat()}
        changed_updated_at = {**source, "updated_at": (datetime.fromisoformat(source["updated_at"])
                                                         + timedelta(seconds=1)).isoformat()}
        cases = (
            ("edited body", [edited_body]),
            ("deleted source", []),
            ("changed author", [changed_author]),
            ("changed login", [changed_login]),
            ("changed association", [changed_association]),
            ("changed timestamp", [changed_timestamp]),
            ("changed update timestamp", [changed_updated_at]),
        )
        for label, fresh_comments in cases:
            with self.subTest(label=label), \
                 patch.object(command_queue, "pending_commands", return_value=queued), \
                 patch.object(command_queue, "_current_run_start", return_value=None), \
                 patch.object(github_api, "comment_pages", return_value=fresh_comments), \
                 patch.object(command_queue, "_invoke") as invoke, \
                 patch.object(github_api, "api") as api:
                self.assertEqual(command_queue.recover("owner/repo"), 0)
            invoke.assert_not_called()
            api.assert_not_called()

    def test_source_edit_after_start_marker_prevents_claimbot_invocation(self):
        source = comment(10, "/claim token-source-race-after-marker")
        edited = {**source, "author_association": "OWNER"}
        match = command_queue.claim_command.COMMAND.fullmatch(source["body"])
        queued = [(command_queue._time(source["created_at"]), source["id"], 1, source, [source], match)]
        writes = []

        def api(_repo, _endpoint, *, method="GET", fields=None, body=None):
            writes.append(fields["body"])
            return {"id": 100 + len(writes)}

        with patch.object(command_queue, "pending_commands", return_value=queued), \
             patch.object(command_queue, "_current_run_start", return_value=None), \
             patch.object(github_api, "comment_pages", side_effect=[[source], [edited]]), \
             patch.object(command_queue, "_claim_reservation_allows", return_value=True), \
             patch.object(command_queue, "_invoke") as invoke, \
             patch.object(github_api, "api", side_effect=api):
            self.assertEqual(command_queue.recover("owner/repo"), 0)
        self.assertEqual(len(writes), 1)
        self.assertIn("governance-command-started:", writes[0])
        invoke.assert_not_called()

    def test_source_edit_during_reservation_recheck_prevents_claimbot_invocation(self):
        source = comment(10, "/claim token-source-race-final")
        edited = {**source, "body": "/claim token-source-race-final-edited"}
        match = command_queue.claim_command.COMMAND.fullmatch(source["body"])
        queued = [(command_queue._time(source["created_at"]), source["id"], 1, source, [source], match)]
        writes = []

        def api(_repo, _endpoint, *, method="GET", fields=None, body=None):
            writes.append(fields["body"])
            return {"id": 100 + len(writes)}

        with patch.object(command_queue, "pending_commands", return_value=queued), \
             patch.object(command_queue, "_current_run_start", return_value=None), \
             patch.object(github_api, "comment_pages", side_effect=[[source], [source], [edited]]), \
             patch.object(command_queue, "_claim_reservation_allows", return_value=True), \
             patch.object(command_queue, "_invoke") as invoke, \
             patch.object(github_api, "api", side_effect=api):
            self.assertEqual(command_queue.recover("owner/repo"), 0)
        self.assertEqual(len(writes), 1)
        self.assertIn("governance-command-started:", writes[0])
        invoke.assert_not_called()

    def test_start_marker_must_match_source_digest_and_command_type(self):
        source = comment(10, "/claim token-marker")
        reply = bot_comment(
            12,
            "🤖 Agent: ClaimBot | Claim granted for `token-marker` (implement) to @agent.\n\n"
            "<!-- agent-claim:implement token-marker agent -->",
        )
        wrong_digest = bot_comment(
            11,
            "<!-- governance-command-started: source=10 digest="
            f"{command_queue._digest('different source body')} command=claim -->",
        )
        self.assertFalse(command_queue._terminal_reply(
            [wrong_digest, reply], source, "token-marker", "claim",
        ))
        wrong_command = bot_comment(
            11,
            "<!-- governance-command-started: source=10 digest="
            f"{command_queue._digest(source['body'])} command=claim-review -->",
        )
        self.assertFalse(command_queue._terminal_reply(
            [wrong_command, reply], source, "token-marker", "claim",
        ))

    def test_terminal_reply_must_follow_the_latest_matching_start_marker(self):
        source = comment(10, "/claim token-latest-marker")
        first = started(source, "claim", 11)
        reply = bot_comment(
            12,
            "🤖 Agent: ClaimBot | Claim granted for `token-latest-marker` (implement) to @agent.\n\n"
            "<!-- agent-claim:implement token-latest-marker agent -->",
        )
        later_start = started(source, "claim", 13)
        self.assertFalse(command_queue._terminal_reply(
            [source, first, reply, later_start], source, "token-latest-marker", "claim",
        ))

    def test_positive_claim_reply_requires_exact_role_token_and_author_receipt(self):
        for command, role in command_queue.CLAIM_ROLES.items():
            with self.subTest(command=command):
                source = comment(10, f"/{command} token-receipt")
                marker = started(source, command, 11)
                valid_reply = bot_comment(
                    12,
                    f"🤖 Agent: ClaimBot | Claim granted for `token-receipt` ({role}) to @agent.\n\n"
                    f"<!-- agent-claim:{role} token-receipt agent -->",
                )
                self.assertTrue(command_queue._terminal_reply(
                    [marker, valid_reply], source, "token-receipt", command,
                ))
                invalid_receipts = (
                    f"<!-- agent-claim:wrong-role token-receipt agent -->",
                    f"<!-- agent-claim:{role} another-token agent -->",
                    f"<!-- agent-claim:{role} token-receipt another-agent -->",
                )
                for receipt in invalid_receipts:
                    invalid_reply = bot_comment(
                        12, f"Claim granted for `token-receipt`\n\n{receipt}",
                    )
                    self.assertFalse(command_queue._terminal_reply(
                        [marker, invalid_reply], source, "token-receipt", command,
                    ))

    def test_release_denial_reply_is_terminal_after_interrupted_marker_write(self):
        source = comment(20, "/unclaim token-release")
        marker = started(source, "unclaim", 21)
        reply = bot_comment(22, "🤖 Agent: ClaimBot | Release denied for `token-release`: reservation changed")
        comments = [source, marker, reply]
        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", return_value=comments), \
             patch.object(command_queue, "_invoke", side_effect=AssertionError("must not duplicate denial")), \
             patch.object(github_api, "api") as api, \
             patch.object(command_queue, "_current_run_start", return_value=None):
            self.assertEqual(command_queue.recover("owner/repo"), 1)
        self.assertIn("source=20", api.call_args.kwargs["fields"]["body"])

    def test_earlier_claim_reply_does_not_complete_later_unclaim_with_same_token(self):
        claim_source = comment(10, "/claim token-shared")
        unclaim_source = comment(20, "/unclaim token-shared")
        comments = [
            claim_source,
            unclaim_source,
            started(claim_source, "claim", 21),
            bot_comment(
                22,
                "🤖 Agent: ClaimBot | Claim granted for `token-shared` (implement) to @agent.\n\n"
                "<!-- agent-claim:implement token-shared agent -->",
            ),
            processed(claim_source, 23),
        ]
        calls = []
        writes = []
        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
             patch.object(command_queue, "_invoke", side_effect=lambda *args: calls.append(args[2]["id"])), \
             patch.object(github_api, "api", side_effect=lambda *args, **kwargs: writes.append(kwargs["fields"]["body"])), \
             patch.object(command_queue, "_current_run_start", return_value=None):
            self.assertEqual(command_queue.recover("owner/repo"), 1)
        self.assertEqual(calls, [20])
        self.assertIn("governance-command-started: source=20", writes[0])

    def test_delayed_old_same_token_reply_cannot_complete_later_claim_after_its_start_marker(self):
        first = comment(10, "/claim token-repeated")
        second = comment(20, "/claim token-repeated")
        comments = [
            first,
            second,
            started(first, "claim", 21),
            bot_comment(22, "<!-- agent-claim-pending:implement token-repeated agent -->"),
            bot_comment(
                23,
                "🤖 Agent: ClaimBot | Claim granted for `token-repeated` (implement) to @agent.\n\n"
                "<!-- agent-claim:implement token-repeated agent -->",
            ),
            processed(first, 24),
            started(second, "claim", 25),
            # A delayed duplicate reply from the first source arrives after
            # the second source's start marker; the reply has no source ID.
            bot_comment(
                26,
                "🤖 Agent: ClaimBot | Claim granted for `token-repeated` (implement) to @agent.\n\n"
                "<!-- agent-claim:implement token-repeated agent -->",
            ),
        ]
        calls = []
        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
             patch.object(command_queue, "_invoke", side_effect=lambda *args: calls.append(args[2]["id"])), \
             patch.object(github_api, "api"), \
             patch.object(command_queue, "_current_run_start", return_value=None):
            self.assertEqual(command_queue.recover("owner/repo"), 1)
        self.assertEqual(calls, [20])

    def test_delayed_claim_denial_cannot_cross_roles_with_the_same_token(self):
        earlier = comment(10, "/claim-review token-shared-role")
        later = comment(20, "/claim-fix token-shared-role")
        comments = [
            earlier,
            started(earlier, "claim-review", 21),
            processed(earlier, 22),
            later,
            started(later, "claim-fix", 23),
            bot_comment(24, "🤖 Agent: ClaimBot | Claim denied for `token-shared-role`: reservation exists"),
        ]
        self.assertFalse(command_queue._terminal_reply(comments, later, "token-shared-role", "claim-fix"))

    def test_delayed_same_command_release_denial_cannot_complete_later_unclaim(self):
        earlier = comment(10, "/unclaim token-repeat-unclaim")
        later = comment(20, "/unclaim token-repeat-unclaim")
        comments = [
            earlier,
            started(earlier, "unclaim", 21),
            processed(earlier, 22),
            later,
            started(later, "unclaim", 23),
            bot_comment(24, "🤖 Agent: ClaimBot | Release denied for `token-repeat-unclaim`: no reservation"),
        ]
        self.assertFalse(command_queue._terminal_reply(comments, later, "token-repeat-unclaim", "unclaim"))

    def test_delayed_same_command_expiry_denial_cannot_complete_later_expiry(self):
        earlier = comment(10, "/expire-claim token-repeat-expiry")
        later = comment(20, "/expire-claim token-repeat-expiry")
        comments = [
            earlier,
            started(earlier, "expire-claim", 21),
            processed(earlier, 22),
            later,
            started(later, "expire-claim", 23),
            bot_comment(24, "🤖 Agent: ClaimBot | Expiration denied for `token-repeat-expiry`: renewed"),
        ]
        self.assertFalse(command_queue._terminal_reply(comments, later, "token-repeat-expiry", "expire-claim"))

    def test_cross_command_denial_does_not_complete_unclaim(self):
        source = comment(20, "/unclaim token-cross-denial")
        comments = [
            source,
            started(source, "unclaim", 21),
            bot_comment(22, "🤖 Agent: ClaimBot | Claim denied for `token-cross-denial`: unrelated claim"),
        ]
        calls = []
        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", return_value=comments), \
             patch.object(command_queue, "_invoke", side_effect=lambda *args: calls.append(args[2]["id"])), \
             patch.object(github_api, "api"), \
             patch.object(command_queue, "_current_run_start", return_value=None):
            self.assertEqual(command_queue.recover("owner/repo"), 1)
        self.assertEqual(calls, [20])

    def test_each_command_accepts_only_its_terminal_reply_type(self):
        cases = (
            ("claim", "Claim denied", "Release denied"),
            ("claim-review", "Claim denied", "Expiration denied"),
            ("claim-fix", "Claim denied", "Release denied"),
            ("unclaim", "Release denied", "Claim denied"),
            ("expire-claim", "Expiration denied", "Release denied"),
        )
        for index, (command, accepted, rejected) in enumerate(cases, start=1):
            with self.subTest(command=command):
                source = comment(index, f"/{command} token-types")
                comments = [started(source, command, index + 10)]
                comments.append(bot_comment(index + 11, f"🤖 Agent: ClaimBot | {accepted} for `token-types`"))
                self.assertTrue(command_queue._terminal_reply(comments, source, "token-types", command))
                comments[-1] = bot_comment(index + 11, f"🤖 Agent: ClaimBot | {rejected} for `token-types`")
                self.assertFalse(command_queue._terminal_reply(comments, source, "token-types", command))

    def test_reply_free_unclaim_and_expiry_replay_after_interruption(self):
        for command in ("unclaim", "expire-claim"):
            with self.subTest(command=command):
                source = comment(10, f"/{command} token-replay", association="OWNER")
                comments = [source]
                calls = []
                next_comment_id = 11
                processed_writes = 0

                def append_bot(body):
                    nonlocal next_comment_id
                    comments.append(bot_comment(next_comment_id, body))
                    next_comment_id += 1

                def invoke(_repo, _number, _source, _match, _mode):
                    calls.append(command)

                def api(_repo, _endpoint, *, method="GET", fields=None, body=None):
                    nonlocal processed_writes
                    marker_body = fields["body"]
                    if "governance-command-processed:" in marker_body:
                        processed_writes += 1
                        if processed_writes == 1:
                            raise github_api.GitHubError("simulated interruption after idempotent release")
                    append_bot(marker_body)
                    return {"id": next_comment_id - 1}

                with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
                     patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
                     patch.object(command_queue, "_invoke", side_effect=invoke), \
                     patch.object(github_api, "api", side_effect=api), \
                     patch.object(command_queue, "_current_run_start", return_value=None):
                    with self.assertRaises(github_api.GitHubError):
                        command_queue.recover("owner/repo")
                    self.assertEqual(command_queue.recover("owner/repo"), 1)
                    self.assertEqual(command_queue.recover("owner/repo"), 0)
                self.assertEqual(calls, [command, command])

    def test_interruption_after_claimbot_pending_receipt_replays_idempotently(self):
        source = comment(10, "/claim token-pending")
        comments = [source]
        calls = []
        next_comment_id = 11
        processed_writes = 0

        def append_bot(body):
            nonlocal next_comment_id
            comments.append(bot_comment(next_comment_id, body))
            next_comment_id += 1

        def invoke(_repo, _number, _source, _match, _mode):
            calls.append("invoke")
            if len(calls) == 1:
                # Simulate the existing ClaimBot having persisted its pending
                # receipt/label but the process stopping before the grant reply.
                append_bot("<!-- agent-claim-pending:implement token-pending agent -->")

        def api(_repo, _endpoint, *, method="GET", fields=None, body=None):
            nonlocal processed_writes
            marker_body = fields["body"]
            if "governance-command-processed:" in marker_body:
                processed_writes += 1
            if "governance-command-processed:" in marker_body and processed_writes == 1:
                raise github_api.GitHubError("simulated interruption before queue marker")
            append_bot(marker_body)
            return {"id": next_comment_id - 1}

        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", side_effect=lambda *_: list(comments)), \
             patch.object(command_queue, "_invoke", side_effect=invoke), \
             patch.object(github_api, "api", side_effect=api), \
             patch.object(command_queue, "_current_run_start", return_value=None):
            with self.assertRaises(github_api.GitHubError):
                command_queue.recover("owner/repo")
            self.assertEqual(command_queue.recover("owner/repo"), 1)
        self.assertEqual(calls, ["invoke", "invoke"])

    def test_pending_receipt_without_label_blocks_a_different_claim_but_allows_exact_retry(self):
        pending = bot_comment(
            11,
            "🤖 Agent: ClaimBot | Claim pending for `token-pending-reservation` (implement).\n\n"
            "<!-- agent-claim-pending:implement token-pending-reservation agent -->",
        )
        comments = [pending]
        self.assertTrue(command_queue._claim_reservation_allows(
            "owner/repo", 1, comments, "claim", "token-pending-reservation", "agent",
        ))
        self.assertFalse(command_queue._claim_reservation_allows(
            "owner/repo", 1, comments, "claim", "token-other-reservation", "other-agent",
        ))
        self.assertFalse(command_queue._claim_reservation_allows(
            "owner/repo", 1, comments, "claim-review", "token-pending-reservation", "agent",
        ))

    def test_malformed_and_legacy_receipts_without_labels_remain_reserved(self):
        malformed = bot_comment(
            11,
            "🤖 Agent: ClaimBot | Claim pending for `token-malformed` (implement).\n\n"
            "<!-- agent-claim-pending:implement malformed -->",
        )
        legacy = bot_comment(12, "🤖 Agent: ClaimBot | Claim granted for `token-legacy` (implement) to @agent.")
        for receipt in (malformed, legacy):
            with self.subTest(receipt=receipt["body"]):
                self.assertFalse(command_queue._claim_reservation_allows(
                    "owner/repo", 1, [receipt], "claim", "token-new", "new-agent",
                ))

    def test_unreleased_grant_blocks_other_sessions_but_bot_unlabeled_event_releases_it(self):
        created = datetime(2026, 11, 30, tzinfo=timezone.utc)
        receipt = bot_comment(
            11,
            "🤖 Agent: ClaimBot | Claim granted for `token-granted` (implement) to @agent.\n\n"
            "<!-- agent-claim:implement token-granted agent -->",
            created=created,
        )
        with patch.object(github_api, "pages", return_value=[]):
            self.assertTrue(command_queue._claim_reservation_allows(
                "owner/repo", 1, [receipt], "claim", "token-granted", "agent",
            ))
            self.assertFalse(command_queue._claim_reservation_allows(
                "owner/repo", 1, [receipt], "claim", "token-new", "new-agent",
            ))
        released = [{
            "event": "unlabeled", "label": {"name": "in-progress"},
            "actor": {"login": github_api.GITHUB_ACTIONS_BOT_LOGIN, "id": github_api.GITHUB_ACTIONS_BOT_ID},
            "created_at": (created + timedelta(seconds=1)).isoformat(),
        }]
        with patch.object(github_api, "pages", return_value=released):
            self.assertTrue(command_queue._claim_reservation_allows(
                "owner/repo", 1, [receipt], "claim", "token-new", "new-agent",
            ))

    def test_recover_leaves_a_new_claim_unprocessed_while_pending_receipt_is_reserved(self):
        source = comment(10, "/claim token-new-session", login="new-agent")
        pending = bot_comment(
            11,
            "🤖 Agent: ClaimBot | Claim pending for `token-old-session` (implement).\n\n"
            "<!-- agent-claim-pending:implement token-old-session old-agent -->",
        )
        match = command_queue.claim_command.COMMAND.fullmatch(source["body"])
        queued = [(command_queue._time(source["created_at"]), source["id"], 1, source, [source, pending], match)]
        with patch.object(command_queue, "pending_commands", return_value=queued), \
             patch.object(command_queue, "_current_run_start", return_value=None), \
             patch.object(github_api, "comment_pages", return_value=[source, pending]), \
             patch.object(command_queue, "_terminal_reply", return_value=False), \
             patch.object(command_queue, "_write_started_marker") as started_marker, \
             patch.object(command_queue, "_invoke") as invoke, \
             patch.object(github_api, "api") as api:
            self.assertEqual(command_queue.recover("owner/repo"), 0)
        started_marker.assert_not_called()
        invoke.assert_not_called()
        api.assert_not_called()

    def test_owner_retirement_barrier_blocks_later_claims_but_not_earlier_claims_or_releases(self):
        roadmap, target = self.retirement_stage()
        sha = "a" * 40
        comments = {12: [], 1: [
            comment(10, "/claim token-before-retirement"),
            comment(15, "/unclaim token-before-retirement"),
            comment(20, f"/retire-stage-item #1 {sha}", login="owner", association="OWNER"),
            comment(30, "/claim token-after-retirement"),
            comment(40, "/unclaim token-release-after-retirement"),
        ]}

        def pages(_repo, endpoint):
            if endpoint == "issues?state=open&per_page=100":
                return [roadmap, target]
            if endpoint == "issues?state=all&milestone=3&per_page=100":
                return [roadmap, target]
            raise AssertionError(endpoint)

        def api(_repo, endpoint, *, method, fields):
            self.assertEqual((endpoint, method), ("issues/1/comments", "POST"))
            comments[1].append(bot_comment(100 + len(comments[1]), fields["body"]))
            return {}

        with patch.object(command_queue, "_pending_retirement_barriers", new=self.pending_retirement_barriers_impl), \
             patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "comment_pages", side_effect=lambda _, number: list(comments[number])), \
             patch.object(github_api, "api", side_effect=api), \
             patch.object(command_queue, "_current_run_start", return_value=None), \
             patch.object(command_queue, "_invoke") as invoke, \
             patch.object(stage_gate, "_retire_item") as retire:
            stage_gate.recover_retirements_only("owner/repo")
            retire.assert_not_called()
            self.assertEqual(command_queue.recover("owner/repo"), 3)
            self.assertEqual([call.args[2]["id"] for call in invoke.call_args_list], [10, 15, 40])
            self.assertEqual([entry[1] for entry in command_queue.pending_commands("owner/repo")], [30])
            stage_gate.recover_retirements_only("owner/repo")
            retire.assert_called_once_with("owner/repo", roadmap, 1, sha, 20)

    @staticmethod
    def retirement_stage():
        milestone = {"number": 3, "state": "open"}
        roadmap = {
            "number": 12, "state": "open", "milestone": milestone,
            "labels": [{"name": "roadmap"}, {"name": "stage:active"}],
            "body": "# Roadmap: v0.1-foundation\n**Stage / Goal Label:** goal:v0.1-foundation",
        }
        target = {"number": 1, "state": "open", "milestone": milestone,
                  "labels": [{"name": "goal:v0.1-foundation"}]}
        return roadmap, target

    def test_pending_retirement_barriers_use_latest_exact_owner_command(self):
        roadmap, target = self.retirement_stage()
        earlier = comment(20, "/retire-stage-item #1 " + "a" * 40, login="owner", association="OWNER")
        latest = comment(30, "/retire-stage-item #1 " + "b" * 40, login="owner", association="OWNER")
        unrelated = comment(40, "/retire-stage-item #2 " + "c" * 40, login="owner", association="OWNER")
        wrong_target = comment(50, "/retire-stage-item #1 " + "d" * 40, login="owner", association="OWNER")
        unauthorized = comment(60, "/retire-stage-item #1 " + "e" * 40)
        edited = comment(70, "/retire-stage-item #1 " + "f" * 40, login="owner", association="OWNER")
        edited["updated_at"] = comment(71, "")["created_at"]
        other = {**target, "number": 2}
        off_stage = {**target, "number": 3, "milestone": {"number": 99}}
        comments = {12: [unrelated], 1: [earlier, latest, unauthorized, edited], 2: [wrong_target], 3: []}
        with patch.object(command_queue, "_pending_retirement_barriers", new=self.pending_retirement_barriers_impl), \
             patch.object(github_api, "pages", return_value=[roadmap, target, other, off_stage]), \
             patch.object(github_api, "comment_pages", side_effect=lambda _, number: comments[number]) as scan:
            barriers = command_queue._pending_retirement_barriers("owner/repo")
        self.assertEqual(barriers, {
            1: command_queue.auto_merge.comment_order(latest),
        })
        self.assertEqual([call.args[1] for call in scan.call_args_list], [1, 2])

    def test_edited_or_untrusted_comments_are_not_commands(self):
        now = datetime(2026, 11, 30, tzinfo=timezone.utc)
        edited = comment(10, "/claim token-edited", created=now, updated=now + timedelta(seconds=1))
        untrusted = comment(11, "/claim token-untrusted", association="CONTRIBUTOR")
        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", return_value=[edited, untrusted]):
            self.assertEqual(command_queue.pending_commands("owner/repo"), [])

    def test_malformed_pagination_fails_closed_before_any_command(self):
        with patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
             patch.object(github_api, "pages", side_effect=github_api.GitHubError("bad page")), \
             patch.object(command_queue, "_invoke", side_effect=AssertionError("must not process")):
            with self.assertRaisesRegex(github_api.GitHubError, "bad page"):
                command_queue.recover("owner/repo")

    def test_recognized_command_with_malformed_source_identity_fails_closed(self):
        malformed = {"id": "10", "body": "/claim token-malformed", "created_at": "2026-11-30T00:00:00Z",
                     "updated_at": "2026-11-30T00:00:00Z", "user": None,
                     "author_association": "OWNER"}
        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", return_value=[malformed]):
            with self.assertRaisesRegex(github_api.GitHubError, "source identity"):
                command_queue.pending_commands("owner/repo")

    def test_commands_created_after_current_run_started_wait_for_the_next_drain(self):
        started = datetime(2026, 11, 30, tzinfo=timezone.utc)
        later = comment(10, "/claim token-after-run", created=started + timedelta(seconds=1))
        with patch.object(github_api, "pages", return_value=[{"number": 1, "state": "open"}]), \
             patch.object(github_api, "comment_pages", return_value=[later]):
            self.assertEqual(command_queue.pending_commands("owner/repo", run_started_at=started), [])

    def test_command_recovery_rejects_non_publisher_workflow_identity(self):
        environment = {
            "GITHUB_ACTIONS": "true", "GITHUB_REPOSITORY": "owner/repo", "GITHUB_REF": "refs/heads/main",
            "GITHUB_WORKFLOW_REF": "owner/repo/.github/workflows/claim-command.yml@refs/heads/main",
            "GITHUB_RUN_ID": "123",
        }
        with patch.dict("os.environ", environment, clear=False):
            with self.assertRaisesRegex(github_api.GitHubError, "consolidated publisher"):
                command_queue._current_run_start("owner/repo")

    def test_trusted_publisher_run_start_is_bound_to_main_workflow_identity(self):
        environment = {
            "GITHUB_ACTIONS": "true", "GITHUB_REPOSITORY": "owner/repo", "GITHUB_REF": "refs/heads/main",
            "GITHUB_WORKFLOW_REF": "owner/repo/.github/workflows/governance-status-publisher.yml@refs/heads/main",
            "GITHUB_RUN_ID": "123",
        }
        run = {"id": 123, "workflow_id": 4321, "path": ".github/workflows/governance-status-publisher.yml",
               "status": "in_progress", "repository": {"full_name": "owner/repo"},
               "head_sha": "a" * 40, "event": "schedule", "run_started_at": "2026-11-30T00:00:00Z"}
        with patch.dict("os.environ", environment, clear=False), \
             patch.object(github_api, "api", return_value=run) as api:
            started = command_queue._current_run_start("owner/repo")
        self.assertEqual(started, datetime(2026, 11, 30, tzinfo=timezone.utc))
        api.assert_called_once_with("owner/repo", "actions/runs/123")

    def test_review_merge_ref_cannot_recover_commands_but_main_relay_can(self):
        environment = {
            "GITHUB_ACTIONS": "true", "GITHUB_REPOSITORY": "owner/repo", "GITHUB_REF": "refs/heads/main",
            "GITHUB_WORKFLOW_REF": "owner/repo/.github/workflows/governance-status-publisher.yml@refs/heads/main",
            "GITHUB_RUN_ID": "123",
        }
        run = {"id": 123, "workflow_id": 4321, "path": ".github/workflows/governance-status-publisher.yml",
               "status": "in_progress", "repository": {"full_name": "owner/repo"},
               "head_sha": "a" * 40, "event": "workflow_run", "run_started_at": "2026-11-30T00:00:00Z"}
        with patch.dict("os.environ", environment, clear=False), \
             patch.object(github_api, "api", return_value=run):
            self.assertEqual(command_queue._current_run_start("owner/repo"), datetime(2026, 11, 30, tzinfo=timezone.utc))
            for event in ("pull_request_review", "pull_request_review_comment"):
                with self.subTest(event=event):
                    run["event"] = event
                    with self.assertRaisesRegex(github_api.GitHubError, "trusted main-branch coordinator"):
                        command_queue._current_run_start("owner/repo")
                    with patch.dict("os.environ", {"GITHUB_REF": "refs/pull/71/merge"}):
                        with self.assertRaisesRegex(github_api.GitHubError, "consolidated publisher"):
                            command_queue._current_run_start("owner/repo")


if __name__ == "__main__":
    unittest.main()
