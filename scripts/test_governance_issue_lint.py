from __future__ import annotations

import copy
import hashlib
import json
from pathlib import Path
import re
import sys
import unittest
from unittest.mock import patch

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from scripts.governance import github_api, issue_lint

ROOT = Path(__file__).resolve().parents[1]
REPO = "owner/repo"
GOALS_TEXT = (ROOT / "GOALS.md").read_text(encoding="utf-8")
GOAL_IDS = issue_lint.active_goal_ids(GOALS_TEXT)
VALID_BODY = "Implements the config behavior for G-01.\n\n- [ ] Reject an empty preset."
INVALID_BODY = "This references G-99 but has no verifiable acceptance criteria."
BOT = {"login": github_api.GITHUB_ACTIONS_BOT_LOGIN, "id": github_api.GITHUB_ACTIONS_BOT_ID}


def make_issue(number: int = 17, *, body: str = INVALID_BODY, labels: tuple[str, ...] = ("ready",),
               state: str = "open", pull_request: bool = False) -> dict:
    value = {
        "id": number + 1000,
        "number": number,
        "state": state,
        "body": body,
        "labels": [{"name": name} for name in labels],
    }
    if pull_request:
        value["pull_request"] = {"url": f"https://api.github.com/repos/{REPO}/pulls/{number}"}
    return value


def explanation_comment(number: int, body: str, *, bot: bool = True) -> dict:
    return {
        "id": number,
        "body": body,
        "user": BOT if bot else {"login": "human", "id": 1234},
    }


class IssueLintPureTests(unittest.TestCase):
    def test_active_goal_ids_are_loaded_from_actual_active_definitions(self):
        source = GOALS_TEXT + "\n## Other Notes\n- **`G-99` — Not an active goal.**\n"
        self.assertEqual(issue_lint.active_goal_ids(source), {"G-01", "G-02", "G-03", "G-04", "G-05", "G-06"})
        with self.assertRaisesRegex(ValueError, "Active Goals"):
            issue_lint.active_goal_ids("# No goal definitions\n")

    def test_goal_reference_must_match_an_actual_active_id(self):
        valid = issue_lint.evaluate_body(VALID_BODY, GOAL_IDS)
        self.assertTrue(valid.goal_reference_valid)
        self.assertTrue(valid.valid)
        for body in (
            "G-99\n\n- [ ] Criterion",
            "G-01 and G-99\n\n- [ ] Criterion",
            "NG-01\n\n- [ ] Criterion",
            "No goal reference\n\n- [ ] Criterion",
        ):
            with self.subTest(body=body):
                self.assertFalse(issue_lint.evaluate_body(body, GOAL_IDS).goal_reference_valid)

    def test_acceptance_criteria_requires_one_of_the_existing_nonempty_forms(self):
        self.assertTrue(issue_lint.evaluate_body("G-01\n\n- [ ] A testable outcome", GOAL_IDS).acceptance_criteria_valid)
        self.assertTrue(issue_lint.evaluate_body(
            "G-01\n\nExpected: old behavior\nActual: corrected behavior", GOAL_IDS,
        ).acceptance_criteria_valid)
        self.assertFalse(issue_lint.evaluate_body("G-01\n\n- [ ]", GOAL_IDS).acceptance_criteria_valid)
        self.assertFalse(issue_lint.evaluate_body("G-01\n\nExpected: behavior", GOAL_IDS).acceptance_criteria_valid)
        for body in (
            "G-01\n\n- [ ] Behavior 1:\n- [ ] Behavior 2:",
            "G-01\n\n- [ ] Behavior 1:\n- [ ] Behavior 2:",
            "G-01\n\n- [ ] Behavior 1: TBD",
            "G-01\n\n- [ ] Behavior 1:\n- [ ] Reject an empty preset",
            "G-01\n\n- [ ] TODO",
            "G-01\n\nExpected: <expected>\nActual: <actual>",
            "G-01\n\nExpected: TBD\nActual: corrected behavior",
        ):
            with self.subTest(body=body):
                self.assertFalse(issue_lint.evaluate_body(body, GOAL_IDS).acceptance_criteria_valid)


class IssueLintIntegrationTests(unittest.TestCase):
    def run_reconcile(self, current: dict, *, listed: dict | None = None,
                      comments: list[dict] | None = None):
        state = copy.deepcopy(current)
        listed_issue = copy.deepcopy(listed if listed is not None else current)
        stored_comments = copy.deepcopy(comments or [])
        mutations: list[tuple[str, str, str | None]] = []
        posted: list[str] = []

        def gh(*args, input_text=None, token=None):
            method = args[args.index("--method") + 1]
            endpoint = args[args.index("--method") + 2]
            if method == "POST":
                payload = json.loads(input_text or "{}")
                labels = payload.get("labels")
                if not isinstance(labels, list) or labels != ["needs-triage"]:
                    raise AssertionError(payload)
                state["labels"].append({"name": "needs-triage"})
                mutations.append((method, endpoint, labels[0]))
            elif method == "DELETE":
                label = endpoint.rsplit("/", 1)[1]
                state["labels"] = [entry for entry in state["labels"] if entry["name"] != label]
                mutations.append((method, endpoint, label))
            else:
                raise AssertionError(method)
            return "[]"

        def api(_repo, endpoint, *, method="GET", fields=None, body=None, token=None):
            if endpoint == f"issues/{state['number']}" and method == "GET":
                return copy.deepcopy(state)
            if endpoint == f"issues/{state['number']}/comments" and method == "POST":
                posted_body = (fields or {}).get("body")
                posted.append(posted_body)
                value = explanation_comment(9000 + len(posted), posted_body)
                stored_comments.append(value)
                return value
            raise AssertionError((endpoint, method, fields, body))

        with patch.object(github_api, "pages", return_value=[listed_issue]), \
             patch.object(github_api, "api", side_effect=api), \
             patch.object(github_api, "gh", side_effect=gh), \
             patch.object(github_api, "comment_pages", side_effect=lambda *_args: copy.deepcopy(stored_comments)):
            totals = issue_lint.reconcile(REPO, goals_text=GOALS_TEXT)
        return totals, state, mutations, posted, stored_comments

    def test_invalid_issue_removes_ready_adds_triage_and_posts_one_digest_explanation(self):
        totals, state, mutations, posted, comments = self.run_reconcile(make_issue())
        self.assertEqual(totals, {"valid": 0, "invalid": 1, "skipped": 0})
        self.assertEqual({label["name"] for label in state["labels"]}, {"needs-triage"})
        self.assertEqual([entry[0] for entry in mutations], ["DELETE", "POST"])
        self.assertTrue(mutations[0][1].endswith("/labels/ready"))
        self.assertTrue(mutations[1][1].endswith("/labels"))
        digest = hashlib.sha256(INVALID_BODY.encode("utf-8")).hexdigest()
        marker = issue_lint._explanation_marker(digest)
        self.assertEqual(len(posted), 1)
        self.assertIn(marker, posted[0])
        self.assertEqual(sum(marker in (item.get("body") or "") for item in comments), 1)

    def test_previously_ready_issue_edited_to_template_placeholders_loses_claimability(self):
        body = "G-01\n\n- [ ] Behavior 1:\n- [ ] Behavior 2:"
        totals, state, mutations, posted, _comments = self.run_reconcile(
            make_issue(body=body, labels=("ready",)),
        )
        self.assertEqual(totals, {"valid": 0, "invalid": 1, "skipped": 0})
        self.assertEqual({label["name"] for label in state["labels"]}, {"needs-triage"})
        self.assertTrue(any(method == "DELETE" and endpoint.endswith("/labels/ready")
                            for method, endpoint, _ in mutations))
        self.assertTrue(any(method == "POST" and label == "needs-triage"
                            for method, _endpoint, label in mutations))
        self.assertEqual(len(posted), 1)

    def test_existing_bot_explanation_prevents_duplicate_for_unchanged_body(self):
        digest = hashlib.sha256(INVALID_BODY.encode("utf-8")).hexdigest()
        marker = issue_lint._explanation_marker(digest)
        existing = [explanation_comment(44, f"Prior triage explanation\n{marker}")]
        totals, _state, mutations, posted, _comments = self.run_reconcile(
            make_issue(labels=("needs-triage",)), comments=existing,
        )
        self.assertEqual(totals["invalid"], 1)
        self.assertEqual(mutations, [])
        self.assertEqual(posted, [])

    def test_human_spoofed_marker_does_not_count_as_bot_explanation(self):
        digest = hashlib.sha256(INVALID_BODY.encode("utf-8")).hexdigest()
        marker = issue_lint._explanation_marker(digest)
        existing = [explanation_comment(44, marker, bot=False)]
        _totals, _state, _mutations, posted, _comments = self.run_reconcile(
            make_issue(labels=("needs-triage",)), comments=existing,
        )
        self.assertEqual(len(posted), 1)

    def test_valid_issue_removes_triage_without_adding_ready(self):
        totals, state, mutations, posted, _comments = self.run_reconcile(
            make_issue(body=VALID_BODY, labels=("needs-triage",)),
        )
        self.assertEqual(totals, {"valid": 1, "invalid": 0, "skipped": 0})
        self.assertEqual(state["labels"], [])
        self.assertEqual(len(mutations), 1)
        self.assertEqual(mutations[0][0], "DELETE")
        self.assertTrue(mutations[0][1].endswith("/labels/needs-triage"))
        self.assertEqual(posted, [])

    def test_live_refetch_wins_over_stale_list_body_and_labels(self):
        stale = make_issue(body=INVALID_BODY, labels=("ready",))
        live = make_issue(body=VALID_BODY, labels=("needs-triage",))
        totals, state, mutations, posted, _comments = self.run_reconcile(live, listed=stale)
        self.assertEqual(totals["valid"], 1)
        self.assertEqual(state["labels"], [])
        self.assertEqual(len(mutations), 1)
        self.assertTrue(mutations[0][1].endswith("/labels/needs-triage"))
        self.assertFalse(any("/labels/ready" in entry[1] for entry in mutations))
        self.assertEqual(posted, [])

    def test_meta_issues_and_pull_requests_are_skipped(self):
        meta = make_issue(18, labels=("roadmap", "ready"))
        pull = make_issue(19, pull_request=True)
        calls = []

        def api(_repo, endpoint, **_kwargs):
            calls.append(endpoint)
            return copy.deepcopy(meta)

        with patch.object(github_api, "pages", return_value=[pull, meta]), \
             patch.object(github_api, "api", side_effect=api), \
             patch.object(github_api, "gh") as gh, \
             patch.object(github_api, "comment_pages") as comments:
            totals = issue_lint.reconcile(REPO, goals_text=GOALS_TEXT)
        self.assertEqual(totals, {"valid": 0, "invalid": 0, "skipped": 1})
        self.assertEqual(calls, ["issues/18"])
        gh.assert_not_called()
        comments.assert_not_called()

    def test_malformed_pagination_or_issue_data_fails_closed_before_mutation(self):
        with patch.object(github_api, "pages", return_value=["not-an-issue"]), \
             patch.object(github_api, "gh") as gh:
            with self.assertRaises(github_api.GitHubError):
                issue_lint.reconcile(REPO, goals_text=GOALS_TEXT)
            gh.assert_not_called()

        malformed = make_issue()
        malformed.pop("labels")
        with patch.object(github_api, "pages", return_value=[make_issue()]), \
             patch.object(github_api, "api", return_value=malformed), \
             patch.object(github_api, "gh") as gh:
            with self.assertRaises(github_api.GitHubError):
                issue_lint.reconcile(REPO, goals_text=GOALS_TEXT)
            gh.assert_not_called()

        with patch.object(github_api, "pages", return_value=[make_issue()]), \
             patch.object(github_api, "api", side_effect=github_api.GitHubError("issue API unavailable")), \
             patch.object(github_api, "gh") as gh:
            with self.assertRaisesRegex(github_api.GitHubError, "issue API unavailable"):
                issue_lint.reconcile(REPO, goals_text=GOALS_TEXT)
            gh.assert_not_called()

    def test_malformed_comment_pagination_prevents_explanation(self):
        current = make_issue(labels=("needs-triage",))
        def api(_repo, endpoint, **_kwargs):
            if endpoint == "issues/17":
                return copy.deepcopy(current)
            raise AssertionError(endpoint)

        with patch.object(github_api, "pages", return_value=[current]), \
             patch.object(github_api, "api", side_effect=api) as api_mock, \
             patch.object(github_api, "comment_pages", return_value=[{"id": 3, "body": "bad", "user": "bad"}]), \
             patch.object(github_api, "gh") as gh:
            with self.assertRaises(github_api.GitHubError):
                issue_lint.reconcile(REPO, goals_text=GOALS_TEXT)
            gh.assert_not_called()
            self.assertFalse(any(call.kwargs.get("method") == "POST" for call in api_mock.call_args_list))


class IssueLintWorkflowContractTests(unittest.TestCase):
    def test_live_lint_runs_inside_the_shared_five_minute_coordinator_before_claim_recovery(self):
        source = (ROOT / ".github/workflows/governance-status-publisher.yml").read_text(encoding="utf-8")
        self.assertIn("issues:\n    types: [opened, edited", source)
        self.assertIn('cron: "*/5 * * * *"', source)
        normal, maintenance = source.split("\n  maintenance:\n", 1)
        for job in (normal, maintenance):
            self.assertEqual(job.count("group: agent-queue-claims"), 1)
            self.assertIn("cancel-in-progress: false", job)
        self.assertLess(maintenance.index("issue_lint --reconcile"), maintenance.index("command_queue --recover"))
        retirement = source.index("Complete pending stage retirements before ClaimBot commands")
        lint = source.index("Reconcile issue triage labels from live issue state")
        queue = source.index("Recover every durable ClaimBot command")
        self.assertLess(retirement, lint)
        self.assertLess(lint, queue)
        self.assertIn("python -m scripts.governance.issue_lint --reconcile", source)
        self.assertNotRegex(source, r"(?m)^\s+BODY:")
        self.assertNotRegex(source, r"(?m)^\s+LABELS_JSON:")

    def test_independent_issue_lint_workflow_is_retired_and_has_no_active_job(self):
        source = (ROOT / ".github/workflows/issue-lint.yml").read_text(encoding="utf-8")
        self.assertRegex(source, r"(?m)^on:\n  workflow_call:\s*$")
        self.assertNotRegex(source, r"(?m)^  (?:issues|schedule|push|pull_request):")
        self.assertIn("jobs:\n  retired:\n    if: false", source)
        self.assertNotRegex(source, r"(?m)^\s+issues:\s*write\s*$")
        self.assertNotIn("github.event.issue.body", source)
        self.assertNotIn("LABELS_JSON", source)

    def test_publisher_failure_fallback_also_catches_auto_merge_step_failure(self):
        source = (ROOT / ".github/workflows/governance-status-publisher.yml").read_text(encoding="utf-8")
        auto_merge = source.index("- name: Revalidate batch with the trusted publisher workflow")
        self.assertIn("id: auto-merge", source[auto_merge:auto_merge + 180])
        fallback = source.index("- name: Fail closed and clear pending native requests after publisher failure")
        tail = source[fallback:]
        self.assertIn("always()", tail)
        self.assertIn("steps.protected-path.outcome != 'success'", tail)
        self.assertIn("steps.auto-merge.outcome != 'success'", tail)
        self.assertLess(tail.index("protected_path_status=$?"), tail.index("auto_merge_status=$?"))
        self.assertIn("python -m scripts.governance.protected_path_review --all-open --publish-status", tail)
        self.assertIn("python -m scripts.governance.auto_merge --disable-batch", tail)

    def test_new_suite_is_required_by_ci_hygiene(self):
        source = (ROOT / "scripts/ci.py").read_text(encoding="utf-8")
        self.assertIn('"test_governance_issue_lint"', source)


if __name__ == "__main__":
    unittest.main()
