#!/usr/bin/env python3
"""Fail a PR check until a protected-path disposition is recorded for its exact head."""
from __future__ import annotations

import argparse
import base64
import hashlib
from datetime import datetime
import json
import os
from pathlib import Path
import re
import sys
from typing import Any

from scripts.governance import github_api

APPROVAL = re.compile(r"(?im)^\s*/approve-protected-path\s+([0-9a-f]{40})\s*$")
REVOKE = re.compile(r"(?im)^\s*/revoke-protected-path\s+([0-9a-f]{40})\s*$")
LEGACY_DISPOSITION = re.compile(
    r"(?i)^Maintainer protected-path disposition: I accept the merged PR #(\d+) at head ([0-9a-f]{40})\b"
)
REVOCATION_STATUS = re.compile(r"^Protected-path revocation PR #(\d+) at (\S+)$")
LEGACY_HISTORICAL_PR_NUMBERS = {55, 57}


def parse_codeowners(text: str) -> list[tuple[str, tuple[str, ...]]]:
    entries = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        parts = stripped.split()
        if (len(parts) < 2 or parts[0].startswith("!") or
                any(char in parts[0] for char in "\\[]") or
                any(not owner.startswith("@") or len(owner) == 1 for owner in parts[1:])):
            raise ValueError(f"Malformed CODEOWNERS entry: {line!r}")
        entries.append((parts[0], tuple(parts[1:])))
    if not entries:
        raise ValueError("CODEOWNERS is empty; refusing to infer that no paths are protected")
    return entries


def _glob_regex(pattern: str) -> re.Pattern[str]:
    result = []
    index = 0
    while index < len(pattern):
        char = pattern[index]
        if char == "*":
            if index + 1 < len(pattern) and pattern[index + 1] == "*":
                if index + 2 < len(pattern) and pattern[index + 2] == "/":
                    result.append("(?:.*/)?")
                    index += 3
                else:
                    result.append(".*")
                    index += 2
                continue
            result.append("[^/]*")
        elif char == "?":
            result.append("[^/]")
        elif char == "[":
            end = pattern.find("]", index + 1)
            if end < 0:
                result.append(r"\[")
            else:
                result.append(pattern[index:end + 1])
                index = end
        else:
            result.append(re.escape(char))
        index += 1
    return re.compile("^" + "".join(result) + "$")


def _matches(path: str, pattern: str) -> bool:
    normalized = path
    anchored = pattern.startswith("/")
    candidate = pattern.lstrip("/")
    if candidate.endswith("/"):
        prefix = candidate.rstrip("/") + "/**"
        if not anchored and "/" not in candidate.rstrip("/"):
            prefix = "**/" + prefix
        return _glob_regex(prefix).fullmatch(normalized) is not None
    if not anchored and "/" not in candidate:
        return _glob_regex(candidate).fullmatch(normalized.rsplit("/", 1)[-1]) is not None
    return _glob_regex(candidate).fullmatch(normalized) is not None


def owners_for_paths(paths: list[str], codeowners_text: str) -> dict[str, tuple[str, ...]]:
    """Resolve effective owners per path using GitHub's last-matching-rule-wins semantics."""
    entries = parse_codeowners(codeowners_text)
    result: dict[str, tuple[str, ...]] = {}
    for path in dict.fromkeys(paths):
        owners: tuple[str, ...] = ()
        for pattern, candidates in entries:
            if _matches(path, pattern):
                owners = candidates
        result[path] = owners
    return result


def protected_files(paths: list[str], codeowners_text: str) -> list[str]:
    return sorted(path for path, owners in owners_for_paths(paths, codeowners_text).items() if owners)


def has_exact_disposition(repo: str, pr_number: int, head_sha: str,
                          comments: list[dict[str, Any]] | None = None, *, historical: bool = False,
                          statuses: list[dict[str, Any]] | None = None,
                          producer_identity: dict[str, Any] | None = None) -> bool:
    comments = comments if comments is not None else github_api.comment_pages(repo, pr_number)
    owner = repo.split("/", 1)[0].lower()
    decisions = []
    for comment in comments:
        actor = comment.get("user") or {}
        user = actor.get("login", "").lower()
        if user != owner or comment.get("author_association") != "OWNER":
            continue
        text = comment.get("body") or ""
        approval = APPROVAL.fullmatch(text.strip())
        revoke = REVOKE.fullmatch(text.strip())
        if approval and approval[1].lower() == head_sha:
            decisions.append((_comment_time(comment), comment.get("updated_at") == comment.get("created_at")))
        elif revoke and revoke[1].lower() == head_sha:
            decisions.append((_comment_time(comment), False))
        elif historical and pr_number in LEGACY_HISTORICAL_PR_NUMBERS:
            match = LEGACY_DISPOSITION.match(text)
            if match and int(match[1]) == pr_number and match[2] == head_sha:
                decisions.append((_comment_time(comment), comment.get("updated_at") == comment.get("created_at")))
    for status in statuses or []:
        if status.get("context") != "protected-path-review" or status.get("state") != "failure":
            continue
        marker = REVOCATION_STATUS.fullmatch(status.get("description") or "")
        if marker and int(marker[1]) == pr_number:
            if not github_api.is_trusted_producer_status(status, repo, identity=producer_identity):
                raise ValueError("Protected-path revocation receipt has an untrusted status creator")
            when = datetime.fromisoformat(marker[2].replace("Z", "+00:00"))
            if when.tzinfo is None:
                raise ValueError("Protected-path revocation receipt omitted its timezone")
            decisions.append((when, False))
    if not decisions:
        return False
    latest_time = max(value[0] for value in decisions)
    latest = [value for value in decisions if value[0] == latest_time]
    return len(latest) == 1 and latest[0][1]


def _comment_time(comment: dict[str, Any]):
    value = comment.get("updated_at")
    if not isinstance(value, str):
        raise ValueError("Protected-path owner disposition omitted its timestamp")
    parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        raise ValueError("Protected-path owner disposition timestamp has no timezone")
    return parsed


def _valid_path(path: Any) -> bool:
    return (isinstance(path, str) and bool(path) and "\\" not in path and
            all(part not in {"", ".", ".."} for part in path.split("/")) and "\x00" not in path)


def _snapshot(pr: dict[str, Any]) -> tuple:
    base = pr.get("base") or {}
    return (pr.get("number"), pr.get("state"), pr.get("draft"),
            (pr.get("head") or {}).get("sha"), base.get("ref"), base.get("sha"),
            (base.get("repo") or {}).get("full_name"), pr.get("changed_files"))


def _current_codeowners(repo: str, sha: str) -> str:
    result = github_api.api(repo, f"contents/.github/CODEOWNERS?ref={sha}")
    if (result.get("type") != "file" or result.get("encoding") != "base64" or
            type(result.get("size")) is not int or not 0 < result["size"] < 3_000_000 or
            not isinstance(result.get("content"), str)):
        raise ValueError("Trusted base CODEOWNERS response is missing or malformed")
    try:
        content = base64.b64decode("".join(result["content"].split()), validate=True)
        if len(content) != result["size"]:
            raise ValueError("CODEOWNERS content size differs from GitHub metadata")
        if hashlib.sha1(f"blob {len(content)}\0".encode() + content).hexdigest() != result.get("sha"):
            raise ValueError("CODEOWNERS content hash differs from GitHub metadata")
        return content.decode("utf-8")
    except (ValueError, UnicodeError) as error:
        raise ValueError("Trusted base CODEOWNERS could not be decoded") from error


def evaluate(repo: str, pr: dict[str, Any], *, codeowners_text: str | None = None,
             files: list[dict[str, Any]] | None = None,
             comments: list[dict[str, Any]] | None = None,
             producer_identity: dict[str, Any] | None = None) -> tuple[bool, list[str], str]:
    number = pr.get("number")
    head = (pr.get("head") or {}).get("sha")
    if type(number) is not int or not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head):
        return False, [], "PR identity or exact head SHA is missing"
    live = files is None
    if live:
        fresh = github_api.api(repo, f"pulls/{number}")
        base = fresh.get("base") or {}
        expected_base = pr.get("base") or {}
        if (fresh.get("number") != number or (fresh.get("head") or {}).get("sha") != head
                or fresh.get("state") != pr.get("state") or base.get("ref") != "main"
                or ((base.get("repo") or {}).get("full_name") or "").lower() != repo.lower()
                or (expected_base.get("sha") and base.get("sha") != expected_base["sha"])
                or type(fresh.get("changed_files")) is not int or fresh["changed_files"] <= 0):
            return False, [], "PR snapshot changed or its exact changed-file count/base identity is missing"
        pr = fresh
    policy_sha = None
    if codeowners_text is None:
        policy_sha = (github_api.api(repo, "git/ref/heads/main").get("object") or {}).get("sha")
        if not isinstance(policy_sha, str) or not re.fullmatch(r"[0-9a-f]{40}", policy_sha):
            return False, [], "Trusted main SHA is missing"
        if pr.get("state") == "open" and (pr.get("base") or {}).get("sha") != policy_sha:
            return False, [], "PR base differs from trusted current main"
        codeowners_text = _current_codeowners(repo, policy_sha)
    files = files if files is not None else github_api.pages(repo, f"pulls/{number}/files?per_page=100")
    if not isinstance(files, list) or not files or len(files) >= 3000:
        return False, [], "GitHub changed-files response is empty, malformed or reached the 3,000-file cap"
    if type(pr.get("changed_files")) is int and len(files) != pr["changed_files"]:
        return False, [], "GitHub changed-files response does not match the exact PR file count"
    paths = []
    seen = set()
    for item in files:
        if not isinstance(item, dict) or not _valid_path(item.get("filename")) or item["filename"] in seen:
            return False, [], "GitHub changed-files response is incomplete; refusing to assume no protected paths"
        seen.add(item["filename"])
        paths.append(item["filename"])
        previous = item.get("previous_filename")
        if live and item.get("status") not in {"added", "removed", "modified", "renamed", "copied", "changed", "unchanged"}:
            return False, [], "GitHub changed-file status is missing or unrecognized"
        if item.get("status") in {"renamed", "copied"} and previous is None:
            return False, [], "GitHub rename/copy omitted its original filename"
        if previous is not None:
            if not _valid_path(previous):
                return False, [], "GitHub rename metadata is malformed; refusing to assume no protected paths"
            paths.append(previous)
    protected = protected_files(paths, codeowners_text)
    if live:
        current_comments = github_api.comment_pages(repo, number) if protected else []
        if protected and comments is not None and current_comments != comments:
            return False, protected, "Protected-path comments changed during reconciliation"
        comments = current_comments
        if _snapshot(github_api.api(repo, f"pulls/{number}")) != _snapshot(pr):
            return False, protected, "PR head/base or changed-file count changed during protected-path evaluation"
        if policy_sha and (github_api.api(repo, "git/ref/heads/main").get("object") or {}).get("sha") != policy_sha:
            return False, protected, "Trusted main changed during protected-path evaluation"
    if not protected:
        return True, [], "no CODEOWNERS-protected paths changed"
    statuses = github_api.pages(repo, f"commits/{head}/statuses?per_page=100") if live else []
    if has_exact_disposition(repo, number, head, comments, historical=bool(pr.get("merged_at")),
                             statuses=statuses, producer_identity=producer_identity):
        return True, protected, f"maintainer disposition recorded for exact head {head}"
    return False, protected, f"maintainer must comment /approve-protected-path {head} on this PR"


def _publish_status(repo: str, head_sha: str, state: str, detail: str,
                    producer_identity: dict[str, Any] | None = None) -> None:
    if not isinstance(head_sha, str) or not re.fullmatch(r"[0-9a-f]{40}", head_sha):
        raise ValueError("Protected-path status requires an exact head SHA")
    if state not in {"pending", "success", "failure", "error"}:
        raise ValueError(f"Unsupported protected-path status {state!r}")
    body: dict[str, Any] = {
        "state": state,
        "context": "protected-path-review",
        "description": " ".join(detail.split())[:140],
    }
    server = os.environ.get("GITHUB_SERVER_URL", "https://github.com").rstrip("/")
    run_id = os.environ.get("GITHUB_RUN_ID")
    if run_id:
        body["target_url"] = f"{server}/{repo}/actions/runs/{run_id}"
    identity = producer_identity or github_api.trusted_producer_identity(repo)
    try:
        latest = github_api.latest_status_results(github_api.pages(repo, f"commits/{head_sha}/statuses?per_page=100"))
    except github_api.GitHubError:
        if state != "failure":
            raise
        # A failed read must not stop a best-effort blocking status write.
        latest = {}
    previous = latest.get("protected-path-review")
    if (previous and github_api.is_trusted_producer_status(previous, repo, identity=identity)
            and previous.get("state") == state
            and previous.get("description") == body["description"]):
        return
    token = github_api.installation_access_token(repo, identity)
    github_api.api(repo, f"statuses/{head_sha}", method="POST", body=body, token=token)


def _record_revocations(repo: str, number: int, comments: list[dict[str, Any]],
                        producer_identity: dict[str, Any] | None = None) -> None:
    owner = repo.split("/", 1)[0].lower()
    for comment in comments:
        if ((comment.get("user") or {}).get("login", "").lower() != owner or
                comment.get("author_association") != "OWNER"):
            continue
        match = REVOKE.fullmatch((comment.get("body") or "").strip())
        if not match:
            continue
        head = match[1].lower()
        marker = f"Protected-path revocation PR #{number} at {_comment_time(comment).isoformat()}"
        statuses = github_api.pages(repo, f"commits/{head}/statuses?per_page=100")
        if not any(status.get("context") == "protected-path-review" and status.get("state") == "failure"
                   and status.get("description") == marker
                   and github_api.is_trusted_producer_status(status, repo, identity=producer_identity)
                   for status in statuses):
            _publish_status(repo, head, "failure", marker, producer_identity)


def _open_main_prs(repo: str) -> list[dict[str, Any]]:
    prs = github_api.pages(repo, "pulls?state=open&per_page=100")
    result = []
    for pr in prs:
        base = pr.get("base")
        head = pr.get("head")
        if (pr.get("state") != "open" or type(pr.get("number")) is not int or
                not isinstance(base, dict) or not isinstance(base.get("ref"), str) or
                not isinstance(head, dict) or not isinstance(head.get("sha"), str) or
                not re.fullmatch(r"[0-9a-f]{40}", head["sha"])):
            raise ValueError("Open PR list returned malformed head/base identity")
        if base["ref"] == "main":
            result.append(pr)
    return result


def reconcile_statuses(repo: str, event: dict[str, Any], *, requested: int | None = None,
                       publish_status: bool = True) -> bool:
    """Reconcile SHA-scoped statuses across every open PR targeting main.

    Two PRs can share a commit SHA; one approval cannot clear another's
    missing disposition. Re-fetch the group before any success publication.
    """
    affected = set()
    producer_identity = github_api.trusted_producer_identity(repo) if publish_status else None
    payload_pr = event.get("pull_request") or {}
    payload_head = (payload_pr.get("head") or {}).get("sha")
    for value in (payload_head, event.get("before") if payload_pr else None):
        if isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value):
            affected.add(value)
    issue = event.get("issue") or {}
    event_comment = event.get("comment") or {}
    if publish_status and issue.get("pull_request") and type(issue.get("number")) is int and event_comment:
        # A delayed deleted-comment event can still preserve a real revocation.
        _record_revocations(repo, issue["number"], [event_comment], producer_identity)
        # Removing or editing an approval is not an implicit authorization
        # to restore an older decision for that same SHA.
        original_body = (event.get("changes") or {}).get("body", {}).get("from")
        if event.get("action") == "deleted":
            original_body = event_comment.get("body")
        if isinstance(original_body, str):
            old = APPROVAL.fullmatch(original_body.strip()) or REVOKE.fullmatch(original_body.strip())
            if old:
                _record_revocations(repo, issue["number"], [
                    {**event_comment, "body": f"/revoke-protected-path {old[1]}"}
                ], producer_identity)
    groups: dict[str, list[dict[str, Any]]] = {}
    try:
        for pr in _open_main_prs(repo):
            head = pr["head"]["sha"]
            groups.setdefault(head, []).append(pr)
        if requested is not None:
            pr = github_api.api(repo, f"pulls/{requested}")
            head = (pr.get("head") or {}).get("sha")
            if not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head):
                raise ValueError("Requested PR has no exact head SHA")
            affected.add(head)
        affected.update(groups)
        outcomes = {}
        errors = []
        for head, prs in groups.items():
            passed = True
            for pr in prs:
                try:
                    comments = github_api.comment_pages(repo, pr["number"])
                    if publish_status:
                        _record_revocations(repo, pr["number"], comments, producer_identity)
                    result = evaluate(repo, pr, comments=comments, producer_identity=producer_identity)
                    passed &= result[0]
                    print(f"protected-path-review: {'PASS' if result[0] else 'BLOCKED'} PR #{pr['number']}: {result[2]}")
                except (ValueError, KeyError, TypeError, AttributeError, OSError, github_api.GitHubError) as error:
                    passed = False
                    errors.append(f"PR #{pr['number']}: {error}")
            outcomes[head] = passed
        if publish_status:
            # Clear stale success for removed heads and every blocked group
            # before granting any new successful status.
            for head in sorted(affected):
                if not outcomes.get(head):
                    _publish_status(repo, head, "failure", "Protected-path prerequisites missing or changed",
                                    producer_identity)
            fresh = _open_main_prs(repo)
            fresh_groups: dict[str, set[int]] = {}
            for pr in fresh:
                fresh_groups.setdefault(pr["head"]["sha"], set()).add(pr["number"])
            for head, passed in outcomes.items():
                if not passed:
                    continue
                expected = {pr["number"] for pr in groups[head]}
                if fresh_groups.get(head) != expected:
                    _publish_status(repo, head, "failure", "Open PRs sharing this head changed", producer_identity)
                    outcomes[head] = False
                    continue
                # Reevaluate each live PR, including latest owner comments and
                # main CODEOWNERS, after other groups' failure statuses.
                if not all(evaluate(repo, pr, producer_identity=producer_identity)[0] for pr in groups[head]):
                    _publish_status(repo, head, "failure", "Protected-path prerequisites changed", producer_identity)
                    outcomes[head] = False
                    continue
                _publish_status(repo, head, "success", "Every open main PR sharing this head passed protected-path review",
                                producer_identity)
        if errors:
            raise github_api.GitHubError("; ".join(errors))
        return bool(all(outcomes.values()) and (requested is None or any(
            pr["number"] == requested for prs in groups.values() for pr in prs)))
    except (ValueError, KeyError, TypeError, AttributeError, OSError, github_api.GitHubError):
        if publish_status:
            for head in sorted(affected):
                try:
                    _publish_status(repo, head, "failure", "Protected-path reconciliation could not establish live evidence",
                                    producer_identity)
                except (ValueError, github_api.GitHubError):
                    pass
        raise


def evaluate_and_publish(repo: str, pr: dict[str, Any], *, publish_status: bool) -> tuple[bool, list[str], str]:
    result = evaluate(repo, pr)
    if publish_status and not reconcile_statuses(repo, {}, requested=pr["number"]):
        return False, result[1], "Protected-path status group reconciliation blocked"
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pr", type=int, default=None)
    parser.add_argument("--all-open", action="store_true", help="reconcile exact-head statuses for every open PR")
    parser.add_argument("--publish-status", action="store_true", help="publish the exact-head commit status context")
    args = parser.parse_args()
    try:
        event_path = os.environ.get("GITHUB_EVENT_PATH")
        event = json.loads(Path(event_path).read_text(encoding="utf-8")) if event_path else {}
        repo = github_api.repository()
        if args.all_open:
            passed = reconcile_statuses(repo, event, publish_status=args.publish_status)
            # A normal blocked disposition is expected and is represented by
            # its status, not a workflow infrastructure failure.
            return 0 if args.publish_status or passed else 1
        pr_number = args.pr or int(os.environ.get("PR_NUMBER") or event.get("pull_request", {}).get("number") or
                                   event.get("issue", {}).get("number", 0))
        if not pr_number or (event.get("issue") and not event["issue"].get("pull_request") and not args.pr):
            raise ValueError("event does not identify a pull request")
        if args.publish_status:
            passed = reconcile_statuses(repo, event, requested=pr_number)
            return 0 if passed else 1
        pr = github_api.api(repo, f"pulls/{pr_number}")
        passed, paths, detail = evaluate_and_publish(repo, pr, publish_status=args.publish_status)
        print(f"protected-path-review: {'PASS' if passed else 'BLOCKED'}: {detail}")
        if paths:
            print("protected paths: " + ", ".join(paths))
        return 0 if passed else 1
    except (ValueError, KeyError, TypeError, AttributeError, OSError, github_api.GitHubError) as error:
        print(f"protected-path-review: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
