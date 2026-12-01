#!/usr/bin/env python3
"""Reconcile issue triage labels from live GitHub state in the governance queue.

This replaces the event-payload-driven issue-lint workflow. The consolidated
publisher scans live open issues on every event and scheduled drain, validates
goal references against the active definitions in GOALS.md, and makes only
idempotent triage-label/comment changes.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import re
import sys
from typing import Any
from urllib.parse import quote

from scripts.governance import github_api

META_LABELS = frozenset({"meta", "roadmap", "stage-gate", "tracker", "proposal", "not claimable"})
READY_LABEL = "ready"
TRIAGE_LABEL = "needs-triage"
MAX_LABEL_MUTATIONS = 4

_ACTIVE_GOALS_SECTION = re.compile(
    r"(?ms)^## Active Goals\b[^\n]*\n(?P<body>.*?)(?=^## |\Z)"
)
_GOAL_DEFINITION = re.compile(r"(?m)^\s*-\s+\*\*`(G-\d+)`\s+—\s+.+$")
_GOAL_REFERENCE = re.compile(r"\bG-\d+\b")
_CHECKBOX_CRITERION = re.compile(r"(?m)^\s*-\s+\[ \]\s+\S.*$")
_EXPECTED_CRITERION = re.compile(r"(?m)^\s*Expected:\s*\S.*$")
_ACTUAL_CRITERION = re.compile(r"(?m)^\s*Actual:\s*\S.*$")
_CHECKBOX_TEMPLATE = re.compile(
    r"(?im)^\s*-\s*\[\s\]\s*(?:Behavior|Criterion)\s+\d+\s*:\s*(?:tbd|todo|n/?a|placeholder|\.\.\.)?\s*$"
)
_ACCEPTANCE_PLACEHOLDER = re.compile(
    r"(?i)(?:^\s*(?:Expected|Actual):\s*(?:<[^>]*>|\.\.\.|tbd|todo|n/?a|placeholder|behavior|result)\s*$"
    r"|^\s*-\s*\[\s\]\s*(?:tbd|todo|n/?a|placeholder)\s*$)"
)


@dataclass(frozen=True)
class LintResult:
    referenced_goals: frozenset[str]
    goal_reference_valid: bool
    acceptance_criteria_valid: bool

    @property
    def valid(self) -> bool:
        return self.goal_reference_valid and self.acceptance_criteria_valid


@dataclass(frozen=True)
class IssueSnapshot:
    number: int
    state: str
    body: str
    labels: frozenset[str]
    is_pull_request: bool


def active_goal_ids(goals_text: str) -> frozenset[str]:
    """Return only goal IDs actually defined in GOALS.md's Active Goals section."""
    if not isinstance(goals_text, str):
        raise ValueError("GOALS.md content must be text")
    section = _ACTIVE_GOALS_SECTION.search(goals_text)
    if section is None:
        raise ValueError("GOALS.md omitted its Active Goals section")
    definitions = _GOAL_DEFINITION.findall(section["body"])
    if not definitions or len(definitions) != len(set(definitions)):
        raise ValueError("GOALS.md Active Goals definitions are missing or duplicated")
    return frozenset(definitions)


def evaluate_body(body: str, goal_ids: frozenset[str] | set[str]) -> LintResult:
    """Pure issue-body validation against real active goal definitions."""
    if not isinstance(body, str):
        raise ValueError("Issue body must be text")
    if not isinstance(goal_ids, (set, frozenset)) or not goal_ids or any(
        not isinstance(value, str) or not re.fullmatch(r"G-\d+", value) for value in goal_ids
    ):
        raise ValueError("Active goal ID set is malformed or empty")
    references = frozenset(_GOAL_REFERENCE.findall(body))
    goal_valid = bool(references) and references.issubset(goal_ids)
    checkbox = _CHECKBOX_CRITERION.search(body) is not None
    checkbox_placeholder = _CHECKBOX_TEMPLATE.search(body) is not None or any(
        _ACCEPTANCE_PLACEHOLDER.fullmatch(line.strip()) for line in body.splitlines()
    )
    expected_actual = (
        _EXPECTED_CRITERION.search(body) is not None
        and _ACTUAL_CRITERION.search(body) is not None
        and not any(_ACCEPTANCE_PLACEHOLDER.fullmatch(line.strip()) for line in body.splitlines())
    )
    return LintResult(references, goal_valid, (checkbox and not checkbox_placeholder) or expected_actual)


def _body_digest(body: str) -> str:
    return hashlib.sha256(body.encode("utf-8")).hexdigest()


def _explanation_marker(digest: str) -> str:
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise ValueError("Issue-lint body digest is malformed")
    return f"<!-- issue-lint-explanation: sha256={digest} -->"


def _snapshot(value: Any, *, expected_number: int | None = None) -> IssueSnapshot:
    if not isinstance(value, dict):
        raise github_api.GitHubError("Issue-lint received a malformed issue object")
    number = value.get("number")
    database_id = value.get("id")
    state = value.get("state")
    if (type(number) is not int or number <= 0 or
            (expected_number is not None and number != expected_number) or
            type(database_id) is not int or database_id <= 0 or
            state not in {"open", "closed"}):
        raise github_api.GitHubError("Issue-lint received a malformed issue identity or state")
    is_pull_request = "pull_request" in value
    if is_pull_request and not isinstance(value.get("pull_request"), dict):
        raise github_api.GitHubError("Issue-lint received a malformed pull-request marker")
    if state != "open" or is_pull_request:
        return IssueSnapshot(number, state, "", frozenset(), is_pull_request)

    body = value.get("body")
    if body is None:
        body = ""
    elif not isinstance(body, str):
        raise github_api.GitHubError(f"Issue #{number} omitted a valid body")
    labels_value = value.get("labels")
    labels = github_api.labels(value)
    if len(labels) != len(labels_value):
        raise github_api.GitHubError(f"Issue #{number} returned duplicate labels")
    return IssueSnapshot(number, state, body, frozenset(labels), False)


def _open_issue_numbers(repo: str) -> list[int]:
    values = github_api.pages(repo, "issues?state=open&per_page=100")
    if not isinstance(values, list):
        raise github_api.GitHubError("Issue-lint pagination did not return a list")
    numbers: list[int] = []
    seen: set[int] = set()
    for value in values:
        snapshot = _snapshot(value)
        if snapshot.number in seen:
            raise github_api.GitHubError("Issue-lint pagination returned duplicate issue numbers")
        seen.add(snapshot.number)
        if snapshot.state == "open" and not snapshot.is_pull_request:
            numbers.append(snapshot.number)
    return sorted(numbers)


def _fetch_issue(repo: str, number: int) -> IssueSnapshot:
    return _snapshot(github_api.api(repo, f"issues/{number}"), expected_number=number)


def _is_skipped(snapshot: IssueSnapshot) -> bool:
    return snapshot.state != "open" or snapshot.is_pull_request or bool(
        snapshot.labels & META_LABELS
    )


def _next_label_action(snapshot: IssueSnapshot, result: LintResult) -> tuple[str, str] | None:
    if result.valid:
        if TRIAGE_LABEL in snapshot.labels:
            return "remove", TRIAGE_LABEL
        return None
    # Remove readiness first. A retry after interruption then adds triage.
    if READY_LABEL in snapshot.labels:
        return "remove", READY_LABEL
    if TRIAGE_LABEL not in snapshot.labels:
        return "add", TRIAGE_LABEL
    return None


def _mutate_label(repo: str, number: int, action: str, label: str) -> None:
    if action == "add":
        github_api.gh(
            "api", "--method", "POST", f"repos/{repo}/issues/{number}/labels",
            "--input", "-", input_text=json.dumps({"labels": [label]}),
        )
    elif action == "remove":
        github_api.gh(
            "api", "--method", "DELETE",
            f"repos/{repo}/issues/{number}/labels/{quote(label, safe='')}",
        )
    else:
        raise ValueError("Unsupported issue-lint label mutation")


def _validated_comments(values: Any, number: int) -> list[dict[str, Any]]:
    if not isinstance(values, list):
        raise github_api.GitHubError(f"Issue #{number} comment pagination did not return a list")
    seen: set[int] = set()
    for comment in values:
        if not isinstance(comment, dict):
            raise github_api.GitHubError(f"Issue #{number} returned a malformed comment")
        comment_id = comment.get("id")
        body = comment.get("body")
        author = comment.get("user")
        if (type(comment_id) is not int or comment_id <= 0 or comment_id in seen
                or (body is not None and not isinstance(body, str))):
            raise github_api.GitHubError(f"Issue #{number} returned a malformed comment identity/body")
        seen.add(comment_id)
        if author is not None and (
            not isinstance(author, dict) or not isinstance(author.get("login"), str)
            or not author["login"] or type(author.get("id")) is not int or author["id"] <= 0
        ):
            raise github_api.GitHubError(f"Issue #{number} returned a malformed comment author")
    return values


def _has_explanation(comments: list[dict[str, Any]], digest: str) -> bool:
    marker = _explanation_marker(digest)
    return any(
        isinstance(comment.get("user"), dict)
        and comment["user"].get("login") == github_api.GITHUB_ACTIONS_BOT_LOGIN
        and comment["user"].get("id") == github_api.GITHUB_ACTIONS_BOT_ID
        and marker in (comment.get("body") or "")
        for comment in comments
    )


def _explanation(result: LintResult, digest: str) -> str:
    reasons = []
    if not result.goal_reference_valid:
        reasons.append("add a reference to an active Goal ID actually defined in `GOALS.md`")
    if not result.acceptance_criteria_valid:
        reasons.append("add acceptance criteria using `- [ ]` or both `Expected:` and `Actual:`")
    return (
        "🤖 Agent: IssueLint | Please " + " and ".join(reasons)
        + ". The issue remains in `needs-triage` until corrected.\n\n"
        + _explanation_marker(digest)
    )


def _post_explanation(repo: str, number: int, body: str) -> None:
    result = github_api.api(
        repo, f"issues/{number}/comments", method="POST", fields={"body": body},
    )
    author = result.get("user") if isinstance(result, dict) else None
    if (not isinstance(result, dict) or type(result.get("id")) is not int or result["id"] <= 0
            or result.get("body") != body or not isinstance(author, dict)
            or author.get("login") != github_api.GITHUB_ACTIONS_BOT_LOGIN
            or author.get("id") != github_api.GITHUB_ACTIONS_BOT_ID):
        raise github_api.GitHubError(f"Issue #{number} explanation comment was not confirmed as bot-authored")


def reconcile_issue(repo: str, number: int, goal_ids: frozenset[str] | set[str]) -> str:
    """Reconcile one issue, fetching live state immediately before each mutation."""
    for _ in range(MAX_LABEL_MUTATIONS):
        current = _fetch_issue(repo, number)
        if _is_skipped(current):
            return "skipped"
        result = evaluate_body(current.body, goal_ids)
        action = _next_label_action(current, result)
        if action is None:
            break
        # Each iteration re-fetches the issue before applying exactly one label
        # operation. If a body/label change races a prior mutation, the next
        # iteration recomputes from the new live state.
        _mutate_label(repo, number, *action)
    else:
        raise github_api.GitHubError(f"Issue #{number} triage labels did not converge")

    current = _fetch_issue(repo, number)
    if _is_skipped(current):
        return "skipped"
    result = evaluate_body(current.body, goal_ids)
    if result.valid:
        return "valid"

    comments = _validated_comments(github_api.comment_pages(repo, number), number)
    # Re-fetch after comment pagination so an edit during the read cannot make
    # us explain or label an obsolete body digest.
    current = _fetch_issue(repo, number)
    if _is_skipped(current):
        return "skipped"
    result = evaluate_body(current.body, goal_ids)
    if result.valid:
        return "valid"
    digest = _body_digest(current.body)
    if _has_explanation(comments, digest):
        return "invalid"
    _post_explanation(repo, number, _explanation(result, digest))
    return "invalid"


def reconcile(repo: str, *, goals_text: str | None = None) -> dict[str, int]:
    """Scan paginated live open issues and reconcile each one deterministically."""
    if goals_text is None:
        goals_text = (Path(__file__).resolve().parents[2] / "GOALS.md").read_text(encoding="utf-8")
    goal_ids = active_goal_ids(goals_text)
    totals = {"valid": 0, "invalid": 0, "skipped": 0}
    for number in _open_issue_numbers(repo):
        outcome = reconcile_issue(repo, number, goal_ids)
        totals[outcome] += 1
    return totals


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reconcile", action="store_true", help="reconcile live open issues from GOALS.md")
    args = parser.parse_args()
    if not args.reconcile:
        parser.error("--reconcile is required; event payloads are not authoritative")
    try:
        totals = reconcile(github_api.repository())
    except (OSError, ValueError, github_api.GitHubError) as error:
        print(f"issue-lint: {error}", file=sys.stderr)
        return 1
    print(
        "issue-lint: reconciled "
        f"{totals['valid']} valid, {totals['invalid']} invalid and {totals['skipped']} skipped issue(s)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
