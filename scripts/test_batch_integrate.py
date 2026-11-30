"""Regression oracles for the combined integration preview."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts import batch_integrate  # noqa: E402

BASE = "1" * 40
HEAD = "2" * 40
OTHER_HEAD = "3" * 40
REPO = "owner/repo"
GOAL = "goal:test"
SESSION = "review-session-01"
OTHER_SESSION = "review-session-02"


def timestamp(second):
    return f"2026-01-01T00:00:{second:02d}Z"


def comment(number, second, body, author="github-actions[bot]"):
    return {"id": number, "created_at": timestamp(second), "updated_at": timestamp(second),
            "user": {"login": author}, "body": body}


def grant(number=2, second=3, session=SESSION, head=HEAD):
    return comment(number, second, f"🤖 Agent: ClaimBot | Claim granted for `{session}` (review) to @shared.\n\n"
                   f"<!-- agent-claim:review {session} shared 12 {head} -->")


def release(number=4, second=8, session=SESSION, head=HEAD, grant_id=2):
    return comment(number, second, f"🤖 Agent: ClaimBot | Released `{session}` (review) at {timestamp(second)}.\n\n"
                   f"<!-- agent-claim-release:review {session} shared 12 {head} {grant_id} -->")


def decision(number=3, second=5, session=SESSION, head=HEAD, author="shared", verdict="PASS"):
    return comment(number, second, f"🤖 Agent: Peer Verifier | model via tool: reviewed\n"
                   f"Verification: {verdict}\nHead: {head}\nSession: {session}\n\nEvidence.", author)


def label_event(number, second, kind, actor="github-actions[bot]", label="review-in-progress"):
    return {"id": number, "created_at": timestamp(second), "event": kind,
            "label": {"name": label}, "actor": {"login": actor}}


def workflow_run(number, workflow="pr-check", status="completed", conclusion="success", head=HEAD, attempt=1):
    path = "ci.yml" if workflow == "checks" else f"{workflow}.yml"
    return {"id": number, "run_number": number, "run_attempt": attempt,
            "name": workflow, "path": f".github/workflows/{path}",
            "event": "pull_request_target" if workflow == "pr-labels" else "pull_request",
            "head_sha": head, "status": status, "conclusion": conclusion,
            "created_at": timestamp(1), "updated_at": timestamp(20)}


def job(run, name):
    return {"name": name, "run_id": run["id"], "run_attempt": run["run_attempt"],
            "head_sha": run["head_sha"], "status": "completed", "conclusion": "success"}


class PreviewState:
    def __init__(self):
        self.pr = {"number": 12, "headRefOid": HEAD, "isDraft": False,
                   "labels": [{"name": "agent-verified"}, {"name": GOAL}],
                   "files": [{"path": "crates/core/src/lib.rs"}]}
        self.comments = [comment(1, 1, f"🤖 Agent: ClaimBot | Claim pending for `{SESSION}` (review).\n\n"
                                 f"<!-- agent-claim-pending:review {SESSION} shared 12 {HEAD} -->"),
                         grant(), decision(), release()]
        self.events = [label_event(101, 2, "labeled"), label_event(102, 7, "unlabeled")]
        ci = workflow_run(10, "checks")
        pr_check = workflow_run(21)
        self.runs = {"ci.yml": [ci], "pr-check.yml": [pr_check], "overlap-note.yml": [], "pr-labels.yml": []}
        self.jobs = {(10, 1): [job(ci, "verify")], (21, 1): [job(pr_check, "pr-check")]}

    def run(self, cmd):
        if cmd == ["gh", "repo", "view", "--json", "nameWithOwner"]:
            result = {"nameWithOwner": REPO}
        elif cmd[:3] == ["gh", "pr", "list"]:
            self.assert_read_only_list(cmd)
            result = [self.pr]
        else:
            assert cmd[:4] == ["gh", "api", "--paginate", "--slurp"], cmd
            endpoint = cmd[4].removeprefix(f"repos/{REPO}/")
            if endpoint == "issues/12/comments?per_page=100":
                result = [self.comments[:2], self.comments[2:]]
            elif endpoint == "issues/12/events?per_page=100":
                result = [self.events[:1], self.events[1:]]
            elif endpoint.startswith("actions/workflows/"):
                workflow, query = endpoint.split("/")[2:]
                event = "pull_request_target" if workflow == "pr-labels.yml" else "pull_request"
                assert query == f"runs?head_sha={self.pr['headRefOid']}&event={event}&per_page=100"
                rows = self.runs[workflow]
                result = [{"workflow_runs": rows[:1]}, {"workflow_runs": rows[1:]}]
            elif endpoint.startswith("actions/runs/"):
                parts = endpoint.split("/")
                assert parts[3] == "attempts" and parts[5] == "jobs?per_page=100"
                result = [{"jobs": self.jobs[(int(parts[2]), int(parts[4]))]}]
            else:
                raise AssertionError(cmd)
        return SimpleNamespace(stdout=json.dumps(result))

    def assert_read_only_list(self, cmd):
        assert "--repo" in cmd and REPO in cmd and GOAL in cmd and "agent-verified" in cmd

    def eligible(self):
        with patch.object(batch_integrate, "run", side_effect=self.run), redirect_stdout(StringIO()):
            return batch_integrate.fetch_eligible_prs(GOAL)


class EligibilityTests(unittest.TestCase):
    def test_valid_published_review_survives_normal_release_and_old_failed_checks(self):
        state = PreviewState()
        state.runs["pr-check.yml"] += [workflow_run(19, conclusion="failure"),
                                      workflow_run(20, conclusion="cancelled")]
        self.assertEqual(state.eligible(), [state.pr])

    def test_same_session_renewal_preserves_publication(self):
        state = PreviewState()
        state.comments.insert(3, grant(5, 6))
        state.comments[-1] = release(6, grant_id=5)
        self.assertEqual(state.eligible(), [state.pr])

    def test_invalid_review_lifecycle_never_authorizes_labelled_pr(self):
        for case in ("before grant", "before release receipt but after removal", "after release", "wrong token",
                     "wrong author", "wrong head", "wrong receipt PR", "wrong release grant", "wrong release head",
                     "superseded", "removed and readded", "manual removal", "no release", "no grant", "no label events",
                     "withdrawn", "deleted", "edited after release", "edited same second as removal", "stale head",
                     "label alone", "legacy grant", "forged bot", "pending only", "later negative decision"):
            with self.subTest(case=case):
                state = PreviewState()
                if case == "before grant":
                    state.comments[2] = decision(second=2)
                elif case == "before release receipt but after removal":
                    state.events[-1]["created_at"] = timestamp(6)
                    state.comments[2] = decision(second=7)
                elif case == "after release":
                    state.comments[2] = decision(second=9)
                elif case == "wrong token":
                    state.comments[2] = decision(session=OTHER_SESSION)
                elif case == "wrong author":
                    state.comments[2] = decision(author="other")
                elif case == "wrong head":
                    state.comments[2] = decision(head=OTHER_HEAD)
                elif case == "wrong receipt PR":
                    for item in (state.comments[1], state.comments[3]):
                        item["body"] = item["body"].replace(" 12 ", " 13 ")
                elif case == "wrong release grant":
                    state.comments[3] = release(grant_id=1)
                elif case == "wrong release head":
                    state.comments[3] = release(head=OTHER_HEAD)
                elif case == "superseded":
                    state.comments.insert(2, grant(5, 4, OTHER_SESSION))
                    state.comments[-1] = release(6, session=OTHER_SESSION, grant_id=5)
                elif case == "removed and readded":
                    state.events += [label_event(103, 4, "unlabeled"), label_event(104, 6, "labeled")]
                elif case == "manual removal":
                    state.events[-1]["actor"]["login"] = "shared"
                elif case == "no release":
                    state.comments.pop()
                elif case == "no grant":
                    del state.comments[1]
                elif case == "no label events":
                    state.events = []
                elif case == "withdrawn":
                    state.comments[2]["body"] = "WITHDRAWN — no approval"
                elif case == "deleted":
                    del state.comments[2]
                elif case in {"edited after release", "edited same second as removal"}:
                    state.comments[2]["updated_at"] = timestamp(9 if case == "edited after release" else 7)
                elif case == "stale head":
                    state.pr["headRefOid"] = OTHER_HEAD
                    for rows in (*state.runs.values(), *state.jobs.values()):
                        for row in rows:
                            row["head_sha"] = OTHER_HEAD
                elif case == "label alone":
                    state.comments = []
                elif case == "legacy grant":
                    state.comments[1]["body"] = state.comments[1]["body"].replace(f" 12 {HEAD}", "")
                elif case == "forged bot":
                    state.comments[1]["user"]["login"] = "shared"
                elif case == "pending only":
                    state.comments[1]["body"] = state.comments[0]["body"]
                elif case == "later negative decision":
                    state.comments.insert(3, decision(5, 6, verdict="CHANGES_REQUESTED"))
                self.assertEqual(state.eligible(), [])

    def test_fresh_claim_and_attestation_recover_after_an_invalid_older_review(self):
        state = PreviewState()
        state.comments[2]["updated_at"] = timestamp(9)
        state.comments += [grant(5, 12, OTHER_SESSION), decision(6, 13, OTHER_SESSION),
                           release(7, 16, OTHER_SESSION, grant_id=5)]
        state.events += [label_event(103, 11, "labeled"), label_event(104, 15, "unlabeled")]
        self.assertEqual(state.eligible(), [state.pr])

    def test_latest_required_check_must_succeed_on_exact_head_and_attempt(self):
        for case in ("newer failure", "newer cancelled", "newer queued", "newer running", "other head",
                     "other workflow", "other job", "job wrong head", "job wrong attempt", "job wrong run",
                     "latest attempt failed", "missing job"):
            with self.subTest(case=case):
                state = PreviewState()
                if case.startswith("newer"):
                    status = {"newer queued": "queued", "newer running": "in_progress"}.get(case, "completed")
                    conclusion = {"newer failure": "failure", "newer cancelled": "cancelled"}.get(case)
                    newer = workflow_run(22, status=status, conclusion=conclusion)
                    newer["updated_at"] = timestamp(10)  # Older success may finish later.
                    state.runs["pr-check.yml"].append(newer)
                elif case == "other head":
                    state.runs["pr-check.yml"] = [workflow_run(21, head=OTHER_HEAD)]
                elif case == "other workflow":
                    state.runs["pr-check.yml"] = [workflow_run(21, "checks")]
                elif case == "other job":
                    state.jobs[(21, 1)][0]["name"] = "verify"
                elif case == "job wrong head":
                    state.jobs[(21, 1)][0]["head_sha"] = OTHER_HEAD
                elif case == "job wrong attempt":
                    state.jobs[(21, 1)][0]["run_attempt"] = 2
                elif case == "job wrong run":
                    state.jobs[(21, 1)][0]["run_id"] = 20
                elif case == "latest attempt failed":
                    state.runs["pr-check.yml"].append(workflow_run(21, attempt=2, conclusion="failure"))
                elif case == "missing job":
                    state.jobs[(21, 1)] = []
                self.assertEqual(state.eligible(), [])

    def test_optional_pr_checks_preserve_latest_failure_policy(self):
        state = PreviewState()
        state.runs["pr-labels.yml"] = [workflow_run(31, "pr-labels"),
                                      workflow_run(30, "pr-labels", conclusion="cancelled")]
        self.assertEqual(state.eligible(), [state.pr])
        state.runs["pr-labels.yml"].append(workflow_run(32, "pr-labels", conclusion="failure"))
        self.assertEqual(state.eligible(), [])

    def test_protected_path_and_human_gates_still_block_valid_evidence(self):
        for gate in ("protected", "draft", "needs-human-review", "perf-override-needed", "review-in-progress"):
            with self.subTest(gate=gate):
                state = PreviewState()
                if gate == "protected":
                    state.pr["files"] = [{"path": "scripts/batch_integrate.py"}]
                elif gate == "draft":
                    state.pr["isDraft"] = True
                else:
                    state.pr["labels"].append({"name": gate})
                self.assertEqual(state.eligible(), [])


class BatchIntegrationTests(unittest.TestCase):
    def check_subset(self, numbers, passing_sets, expected):
        candidates = [{"number": n} for n in numbers]
        calls = []

        def oracle(prs, base_sha):
            self.assertEqual(base_sha, BASE)
            key = tuple(pr["number"] for pr in prs)
            calls.append(key)
            return key in passing_sets, "synthetic integration failure"

        with patch.object(batch_integrate, "test_subset", side_effect=oracle):
            with redirect_stdout(StringIO()):
                result = batch_integrate.isolate_passing_subset(candidates, BASE)
        actual = tuple(pr["number"] for pr in result)
        self.assertEqual(actual, expected)
        if actual:
            self.assertIn(actual, passing_sets)
            self.assertIn(actual, calls)
        return calls

    def test_combined_failure_is_not_reclassified_when_both_halves_pass(self):
        calls = self.check_subset((1, 2), {(1,), (2,)}, (1,))
        self.assertEqual(calls.count((1, 2)), 1)

    def test_recombines_only_after_smaller_combined_oracle_passes(self):
        calls = self.check_subset((1, 2, 3), {(1,), (3,), (1, 3)}, (1, 3))
        self.assertIn((1, 3), calls)
        self.check_subset((1, 2, 3), {(1,), (3,)}, (1,))

    def test_preserves_verified_right_when_left_fails(self):
        self.check_subset((1, 2), {(2,)}, (2,))

    def test_empty_or_fully_failed_batch(self):
        self.assertEqual(self.check_subset((), set(), ()), [])
        self.check_subset((1, 2), set(), ())

    def test_successful_full_batch(self):
        self.assertEqual(self.check_subset((1, 2), {(1, 2)}, (1, 2)), [(1, 2)])

    def test_integrates_the_checked_commit_not_a_mutable_ref(self):
        pr = {"number": 1, "headRefOid": HEAD}
        calls = []

        def git(cmd, check=True):
            calls.append(cmd)
            stdout = HEAD + "\n" if cmd == ["git", "rev-parse", "refs/batch/pr-1"] else ""
            return SimpleNamespace(stdout=stdout, stderr="", returncode=0)

        with patch.object(batch_integrate, "run", side_effect=git):
            self.assertEqual(batch_integrate.test_subset([pr], BASE), (True, "ok"))
        self.assertEqual(calls[0], ["git", "checkout", "-B", "agent-batch-integration", BASE])
        self.assertIn(["git", "merge", "--no-ff", "--no-edit", HEAD], calls)

    def test_main_status_reports_combined_failure(self):
        prs = [{"number": 1, "headRefOid": HEAD}, {"number": 2, "headRefOid": "3" * 40}]
        for combined_passes in (False, True):
            with self.subTest(combined_passes=combined_passes):
                def oracle(candidate, base_sha):
                    self.assertEqual(base_sha, BASE)
                    return len(candidate) == 1 or combined_passes, "combined CI failure"

                def git(cmd):
                    if cmd == ["git", "rev-parse", "--verify", "origin/main^{commit}"]:
                        return SimpleNamespace(stdout=BASE + "\n")
                    return SimpleNamespace(stdout="")
                out = StringIO()
                with (
                    patch("sys.argv", ["batch_integrate.py", "--goal-label", "goal:test", "--dry-run"]),
                    patch.object(batch_integrate, "run", side_effect=git),
                    patch.object(batch_integrate, "fetch_eligible_prs", return_value=prs),
                    patch.object(batch_integrate, "test_subset", side_effect=oracle),
                    redirect_stdout(out),
                ):
                    status = batch_integrate.main()
                self.assertEqual(status, 0 if combined_passes else 1)
                self.assertIn(f"on {BASE}", out.getvalue())
                expected = "[1, 2]" if combined_passes else "[1]"
                self.assertIn(f"verified passing subset = {expected}", out.getvalue())
                self.assertIn(f"PR #1: {HEAD}", out.getvalue())


if __name__ == "__main__":
    unittest.main()
