#!/usr/bin/env python3
"""Identify stale ClaimBot reservations; fail closed until ClaimBot exposes a system principal."""
from __future__ import annotations

import argparse
from datetime import datetime, timedelta, timezone
import os
import sys

from scripts.gh_ci import claim_command
from scripts.governance import command_queue, github_api

LIFETIME = {"implement": timedelta(hours=48), "review": timedelta(hours=3), "fix": timedelta(hours=3)}


def _latest_receipt(repo: str, number: int, role: str):
    """Return the latest unambiguous ClaimBot grant/pending receipt for one role."""
    relevant = []
    for comment in github_api.comment_pages(repo, number):
        author = comment.get("user") or {}
        if author.get("login") != github_api.GITHUB_ACTIONS_BOT_LOGIN:
            continue
        body = comment.get("body") or ""
        if (f"agent-claim:{role}" not in body and f"agent-claim-pending:{role}" not in body
                and not (body.startswith("🤖 Agent: ClaimBot") and f"({role})" in body
                         and ("Claim granted" in body or "Claim pending" in body))):
            continue
        grants = list(claim_command.RECEIPT.finditer(body))
        pending = list(claim_command.PENDING.finditer(body))
        matches = grants + pending
        marker_count = body.count(f"<!-- agent-claim:{role}") + body.count(f"<!-- agent-claim-pending:{role}")
        valid_identity = (
            author.get("id") == github_api.GITHUB_ACTIONS_BOT_ID
            and type(comment.get("id")) is int and comment["id"] > 0
            and comment.get("updated_at") == comment.get("created_at")
        )
        match = matches[0] if len(matches) == 1 and marker_count == 1 and matches[0][1] == role and valid_identity else None
        try:
            created = datetime.fromisoformat(comment["created_at"].replace("Z", "+00:00"))
        except (ValueError, KeyError, AttributeError):
            return None
        if created.tzinfo is None:
            return None
        relevant.append((created, comment, match))
    if not relevant:
        return None
    latest_time = max(value[0] for value in relevant)
    latest = [value for value in relevant if value[0] == latest_time]
    if len(latest) != 1:
        return None
    _, comment, match = latest[0]
    return (comment, match) if match is not None else None


def _pending_same_token(pending: list[tuple], number: int, token: str) -> bool:
    return any(entry[2] == number and entry[5][2] == token for entry in pending)


def eligible_expirations(repo: str, items: list[dict], now: datetime | None = None,
                         *, receipts: dict | None = None,
                         pending: list[tuple] | None = None) -> list[tuple[int, str, str]]:
    current = now or datetime.now(timezone.utc)
    if current.tzinfo is None:
        raise ValueError("Expiry clock must be timezone-aware")
    result: list[tuple[int, str, str]] = []
    for item in items:
        if item.get("state") != "open":
            continue
        number = item.get("number")
        if type(number) is not int:
            raise ValueError("GitHub returned an item without a numeric issue/PR number")
        names = github_api.labels(item)
        active_roles = [role for role, label in claim_command.CLAIM_LABEL.items() if label in names]
        if len(active_roles) != 1:
            continue
        for role, label in claim_command.CLAIM_LABEL.items():
            if label not in names:
                continue
            receipt = _latest_receipt(repo, number, role)
            if receipt is None:
                continue
            comment, match = receipt
            if match.re is claim_command.PENDING:
                continue
            created = datetime.fromisoformat(comment["created_at"].replace("Z", "+00:00"))
            if created.tzinfo is None:
                raise ValueError("ClaimBot receipt timestamp has no timezone")
            if current - created < LIFETIME[role]:
                continue
            if role == "implement" and claim_command.linked_open_pr(repo, str(number)) is not None:
                continue
            if pending is not None and _pending_same_token(pending, number, match[2]):
                continue
            result.append((number, role, match[2]))
            if receipts is not None:
                receipts[(number, role)] = (comment, match.group(0))
    return result


def expire(repo: str, *, dry_run: bool = False) -> list[tuple[int, str, str]]:
    items = github_api.pages(repo, "issues?state=open&per_page=100")
    pending = command_queue.pending_commands(repo)
    receipts: dict = {}
    candidates = eligible_expirations(repo, items, receipts=receipts, pending=pending)
    if dry_run:
        for number, role, token in candidates:
            print(f"would expire #{number} {role} {token}")
        return candidates
    if os.environ.get("GITHUB_ACTIONS", "").lower() != "true" or command_queue._current_run_start(repo) is None:
        raise github_api.GitHubError("Claim expiry is restricted to the trusted governance coordinator on main")
    for number, role, token in candidates:
        current_receipt = _latest_receipt(repo, number, role)
        if (current_receipt is None or current_receipt[1].re is claim_command.PENDING or
                current_receipt[1][2] != token or
                (current_receipt[0], current_receipt[1].group(0)) != receipts[(number, role)]):
            print(f"claim-expiry: #{number} {role} reservation changed or became ambiguous; left untouched")
            continue
        # A renewal reuses the same token. Recheck the latest age, live role
        # label and open-PR reservation rather than relying on token equality.
        refreshed = github_api.api(repo, f"issues/{number}")
        if not isinstance(refreshed, dict):
            raise ValueError(f"GitHub did not return issue/PR #{number}")
        if (refreshed.get("state") != "open" or
                github_api.labels(refreshed) & set(claim_command.CLAIM_LABEL.values()) !=
                {claim_command.CLAIM_LABEL[role]}):
            continue
        created = datetime.fromisoformat(current_receipt[0]["created_at"].replace("Z", "+00:00"))
        if datetime.now(timezone.utc) - created < LIFETIME[role]:
            continue
        if role == "implement" and claim_command.linked_open_pr(repo, str(number)) is not None:
            continue
        # A renewal/release comment can arrive after this workflow started and
        # therefore be deferred by command_queue's run-start cutoff. Re-scan
        # immediately before invoking ClaimBot so expiry cannot beat that command.
        pending = command_queue.pending_commands(repo)
        if _pending_same_token(pending, number, token):
            print(f"claim-expiry: #{number} {role} has a pending ClaimBot command; deferred")
            continue
        print(
            f"claim-expiry: deferred stale reservation #{number} ({role}, {token}); the owner-only "
            "`/expire-claim` contract has no trusted system-expiry principal. No identity was fabricated and "
            "no claim label or receipt was changed; #62 must add an explicit coordinator principal.",
            file=sys.stderr,
        )
    return []


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    try:
        expire(github_api.repository(), dry_run=args.dry_run)
    except (ValueError, KeyError, github_api.GitHubError) as error:
        print(f"claim-expiry: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
