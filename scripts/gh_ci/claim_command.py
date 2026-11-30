#!/usr/bin/env python3
"""Serialize workflow claims from GitHub issue/PR comments.

GitHub Actions concurrency permits one running and one pending job; a third
can cancel the pending job even with cancel-in-progress disabled. A missing
reply therefore requires checking live state and retrying the same token.
Never authorize work from a label or a pending receipt alone. A retry after
a failed grant rechecks eligibility; if denied, only its pending reservation
is released. A second missing reply requires maintainer reconciliation.
"""
from __future__ import annotations

from datetime import datetime, timedelta, timezone
import json
import os
import re
import subprocess
import sys

CLAIM_LABEL = {"implement": "in-progress", "review": "review-in-progress", "fix": "fix-in-progress"}
QUEUE = {"implement": 3, "review": 1, "fix": 2}
BLOCKED = {"blocked", "needs-human", "needs-human-review", "needs-triage", "off-goal", "anti-goal"}
TOKEN = r"[a-zA-Z0-9][a-zA-Z0-9-]{7,63}"
COMMAND = re.compile(rf"(?:🤖\s*Agent:\s*)?/(claim(?:-review|-fix)?|unclaim|expire-claim) ({TOKEN})")
# Old receipts remain readable for releasing existing reservations. Only PR
# receipts carrying a number and head can establish exact-head peer evidence.
IDENTITY = rf"(\w+) ({TOKEN}) ([a-zA-Z0-9-]+)(?: ([0-9]+) ([0-9a-f]{{40}}))?"
RECEIPT = re.compile(rf"<!-- agent-claim:{IDENTITY} -->")
PENDING = re.compile(rf"<!-- agent-claim-pending:{IDENTITY} -->")
RELEASE = re.compile(rf"<!-- agent-claim-release:{IDENTITY} ([0-9]+) -->")
SCOPE_SECTION = re.compile(r"(?im)^#{2,3} Touch Scope\s*\n(.*?)(?=^#|\Z)", re.DOTALL)
NATIVE_LINK_QUERY = """
query($owner: String!, $name: String!, $number: Int!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      closingIssuesReferences(first: 100, after: $cursor) {
        nodes { number repository { nameWithOwner } }
        pageInfo { hasNextPage endCursor }
      }
    }
  }
}
"""


def gh(*args: str) -> str:
    try:
        return subprocess.run(
            ["gh", *args], capture_output=True, check=True, encoding="utf-8", errors="replace",
        ).stdout
    except subprocess.CalledProcessError as error:
        for line in (error.stderr or "").splitlines():
            # Legacy Actions commands can also appear in the middle of a line.
            line = line.replace("##[", r"##\[")
            print(f"claim_command: {line}", file=sys.stderr)
        raise


def api(repo: str, suffix: str) -> list | dict:
    return json.loads(gh("api", f"repos/{repo}/{suffix}"))


def pages(repo: str, suffix: str) -> list[dict]:
    result = json.loads(gh("api", "--paginate", "--slurp", f"repos/{repo}/{suffix}"))
    return [entry for page in result for entry in page]


def label_names(item: dict) -> set[str]:
    return {label["name"] for label in item["labels"]}


def touch_scope(body: str) -> set[str]:
    section = SCOPE_SECTION.search(body)
    if not section:
        return set()
    return set(re.findall(r"(?m)^- `([a-zA-Z0-9_./-]+)`\s*$", section.group(1)))


def overlaps(left: set[str], right: set[str]) -> bool:
    return any(
        a == b or a.startswith(b.rstrip("/") + "/") or b.startswith(a.rstrip("/") + "/")
        for a in left for b in right
    )


def queue_contains(body: str, role: str, number: str) -> bool:
    section = re.search(rf"(?ms)^## {QUEUE[role]}\. [^\n]+\n(.*?)(?=^## |\Z)", body)
    return bool(section and re.search(rf"(?m)^\|\s*#{number}\s*\|", section.group(1)))


def live_scope_conflict(repo: str, number: str, scope: set[str]) -> str | None:
    for label in ("in-progress", "in progress"):
        for item in pages(repo, f"issues?state=open&labels={label.replace(' ', '%20')}&per_page=100"):
            if "pull_request" in item or str(item["number"]) == number:
                continue
            reserved = touch_scope(item["body"] or "")
            if not reserved or overlaps(scope, reserved):
                return f"reserved or unknown scope on #{item['number']}"
    for pr in pages(repo, "pulls?state=open&per_page=100"):
        files = pages(repo, f"pulls/{pr['number']}/files?per_page=100")
        paths = {file[key] for file in files for key in ("filename", "previous_filename") if key in file}
        if len(files) >= 3000 or overlaps(scope, paths):
            return f"overlaps the open PR #{pr['number']}"
    return None


def native_closing_link(repo: str, pr_number: int, issue_number: str) -> bool:
    """Check native GitHub closing references, failing closed on incomplete data.

    gh uses the workflow's existing GH_TOKEN. Each PR's issue connection is
    paginated separately; an unavailable connection is not an empty connection.
    """
    owner, name = repo.split("/", 1)
    cursors: set[str] = set()
    cursor_args: list[str] = []
    while True:
        result = json.loads(gh(
            "api", "graphql", "-f", f"query={NATIVE_LINK_QUERY}",
            "-f", f"owner={owner}", "-f", f"name={name}",
            "-F", f"number={pr_number}", *cursor_args,
        ))
        try:
            if result.get("errors"):
                raise ValueError("GraphQL returned errors")
            connection = result["data"]["repository"]["pullRequest"]["closingIssuesReferences"]
            nodes = connection["nodes"]
            info = connection["pageInfo"]
            more = info["hasNextPage"]
            if not isinstance(nodes, list) or type(more) is not bool:
                raise ValueError("invalid connection or pageInfo")
            for node in nodes:
                linked_repo = node["repository"]["nameWithOwner"]
                linked_issue = node["number"]
                if not isinstance(linked_repo, str) or type(linked_issue) is not int:
                    raise ValueError("invalid linked issue identity")
                if linked_repo.lower() == repo.lower() and str(linked_issue) == issue_number:
                    return True
            if not more:
                return False
            cursor = info["endCursor"]
            if not isinstance(cursor, str) or not cursor or cursor in cursors:
                raise ValueError("missing or repeated pagination cursor")
            cursors.add(cursor)
            cursor_args = ["-f", f"cursor={cursor}"]
        except (AttributeError, KeyError, TypeError, ValueError) as error:
            raise RuntimeError(f"cannot verify native closing links for PR #{pr_number}: {error}") from error


def linked_open_pr(repo: str, number: str) -> int | None:
    """Recognize delivery links required by the repository's PR contract.

    Include partial deliveries, drafts and fully qualified references; don't
    mistake references to another repository or issue #123 for issue #12.
    """
    reference = rf"(?:#|{re.escape(repo)}#|https://github\.com/{re.escape(repo)}/issues/){number}\b"
    delivery_link = re.compile(
        rf"\b(?:close[sd]?|fix(?:es|ed)?|resolve[sd]?|part\s+of)\s+{reference}",
        re.IGNORECASE,
    )
    open_prs = pages(repo, "pulls?state=open&per_page=100")
    for pr in open_prs:
        if delivery_link.search(pr.get("body") or ""):
            return pr["number"]
    for pr in open_prs:
        if native_closing_link(repo, pr["number"], number):
            return pr["number"]
    return None


def claim_receipt(body: str) -> re.Match | None:
    """Recognize the ClaimBot comment envelope, not markers quoted by other bots."""
    lines = body.splitlines()
    if len(lines) != 3 or not lines[0].startswith("🤖 Agent: ClaimBot | ") or lines[1]:
        return None
    return RELEASE.fullmatch(lines[2]) or RECEIPT.fullmatch(lines[2]) or PENDING.fullmatch(lines[2])


def latest_claim(repo: str, number: str, role: str) -> tuple[dict, re.Match] | None:
    for comment in reversed(pages(repo, f"issues/{number}/comments?per_page=100")):
        if comment["user"]["login"] != "github-actions[bot]":
            continue
        match = claim_receipt(comment["body"])
        if match and match[1] == role:
            if match.re is RELEASE:
                return None
            return comment, match
    return None


def release_if_unchanged(repo: str, number: str, role: str, expected: tuple[dict, re.Match]) -> bool:
    """Re-read ownership before removal; the workflow lock serializes bot jobs.

    Maintainer edits are outside that lock. GitHub has no conditional label
    deletion based on a comment, so avoid deletion if either read changed.
    """
    label = CLAIM_LABEL[role]
    if label not in label_names(api(repo, f"issues/{number}")):
        return False
    latest = latest_claim(repo, number, role)
    if not latest or latest[0] != expected[0] or latest[1].group(0) != expected[1].group(0):
        return False
    gh("api", "--method", "DELETE", f"repos/{repo}/issues/{number}/labels/{label}")
    if role != "implement":
        # A failed write after removal leaves no successful receipt. Preview
        # must then refuse approval; it must not infer a release from a label.
        comment, match = expected
        identity = " ".join(value for value in match.groups() if value is not None)
        released = datetime.now(timezone.utc).isoformat(timespec="seconds")
        gh("api", "--method", "POST", f"repos/{repo}/issues/{number}/comments",
           "-f", f"body=🤖 Agent: ClaimBot | Released `{match[2]}` ({role}) at {released}.\n\n"
           f"<!-- agent-claim-release:{identity} {comment['id']} -->")
    return True


def main() -> int:
    match = COMMAND.fullmatch(os.environ["BODY"].strip())
    if not match or os.environ["ASSOCIATION"] not in {"OWNER", "MEMBER", "COLLABORATOR"}:
        return 0
    command, token = match.groups()
    repo, number, author = (os.environ[key] for key in ("REPO", "ISSUE", "AUTHOR"))
    def reply(message: str) -> None:
        gh("api", "--method", "POST", f"repos/{repo}/issues/{number}/comments",
           "-f", f"body=🤖 Agent: ClaimBot | {message}")

    item = api(repo, f"issues/{number}")
    labels = label_names(item)
    if command in {"unclaim", "expire-claim"}:
        if item["state"] != "open":
            return 0
        if command == "expire-claim" and os.environ["ASSOCIATION"] != "OWNER":
            return 0
        for role, label in CLAIM_LABEL.items():
            if label not in labels:
                continue
            receipt = latest_claim(repo, number, role)
            if not receipt or token != receipt[1][2]:
                continue
            if command == "unclaim" and author.lower() != receipt[1][3].lower():
                continue
            if command == "expire-claim":
                claimed = datetime.fromisoformat(receipt[0]["created_at"].replace("Z", "+00:00"))
                lifetime = timedelta(hours=48 if role == "implement" else 3)
                if datetime.now(timezone.utc) - claimed < lifetime:
                    continue
                if role == "implement" and (pr := linked_open_pr(repo, number)) is not None:
                    reply(f"Expiration denied for `{token}`: linked open PR #{pr}.")
                    continue
            if not release_if_unchanged(repo, number, role, receipt):
                reply(f"Release denied for `{token}`: reservation changed; recheck live state.")
        return 0

    role = {"claim": "implement", "claim-review": "review", "claim-fix": "fix"}[command]
    label = CLAIM_LABEL[role]
    pending = False
    if label in labels:
        receipt = latest_claim(repo, number, role)
        if not receipt or (token, author.lower()) != (receipt[1][2], receipt[1][3].lower()):
            reply(f"Claim denied for `{token}`: another session owns this item.")
            return 0
        pending = receipt[1].re is PENDING

    def deny(reason: str) -> int:
        # Only an exact matching pending reservation can be revoked on denial.
        # Established grants require explicit unclaim or authorized expiration.
        if pending:
            if not release_if_unchanged(repo, number, role, receipt):
                reason += "; reservation changed, recheck live state"
        reply(f"Claim denied for `{token}`: {reason}.")
        return 0

    if os.environ["MODE"] == "paused":
        return deny("claim queue is paused")

    is_pr = "pull_request" in item
    if item["state"] != "open" or is_pr != (role != "implement") or labels & BLOCKED:
        return deny("item closed, item type or blocking labels")

    boards = [board for board in pages(repo, "issues?state=open&labels=roadmap,stage%3Aactive&per_page=100")
              if "pull_request" not in board]
    if len(boards) != 1:
        return deny("expected one active Roadmap")
    body = boards[0]["body"] or ""
    if not re.search(r"(?m)^\*\*Stage Gate:\*\* `active`\s*$", body) or not queue_contains(body, role, number):
        return deny("Roadmap gate or queue changed")

    if labels & (set(CLAIM_LABEL.values()) - {label} | {"in progress"}):
        return deny("another role or legacy session owns this item")
    binding = ""
    if role == "implement":
        scope = touch_scope(item["body"] or "")
        if "ready" not in labels or not scope:
            return deny("missing readiness or exact Touch Scope")
        if (pr := linked_open_pr(repo, number)) is not None:
            # Once a delivery PR exists, the issue reservation is protected
            # independently of renewal. Do not grant a fresh implementation.
            return deny(f"linked open PR #{pr}")
        if conflict := live_scope_conflict(repo, number, scope):
            return deny(conflict)
    else:
        pr = api(repo, f"pulls/{number}")
        required = "needs-review" if role == "review" else "changes-requested"
        if pr["draft"] or required not in labels or (role == "review" and "changes-requested" in labels):
            return deny("PR is draft or its queue state changed")
        head = pr["head"]["sha"]
        if not re.fullmatch(r"[0-9a-f]{40}", head):
            return deny("PR head cannot be established")
        binding = f" {number} {head}"
        if label in labels and receipt[1].groups()[3:] != (number, head):
            return deny("reservation is not bound to this PR head; use a fresh session")

    # Persist the session identity before changing the label. A pending receipt
    # never authorizes work, but lets the same token retry if the grant fails.
    # The workflow serializes these transitions across issues and PRs.
    if label not in labels:
        reply(f"Claim pending for `{token}` ({role}).\n\n<!-- agent-claim-pending:{role} {token} {author}{binding} -->")
        gh("api", "--method", "POST", f"repos/{repo}/issues/{number}/labels", "-F", f"labels[]={label}")
    reply(f"Claim granted for `{token}` ({role}) to @{author}.\n\n<!-- agent-claim:{role} {token} {author}{binding} -->")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
