#!/usr/bin/env python3
"""Durably replay ClaimBot comment commands after replaceable Actions pending runs.

GitHub Actions concurrency retains only one pending run per group. The live
issue/PR comment stream is therefore the durable command log: every run scans
it, processes recognized commands in creation order, writes a source-bound start
marker before invoking ClaimBot, and then writes a processed marker. A scheduled
run recovers work after a workflow run is superseded or interrupted. The ClaimBot
implementation and its grant/release contracts remain untouched.
"""
from __future__ import annotations

import argparse
from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from typing import Any

from scripts.gh_ci import claim_command
from scripts.governance import auto_merge, github_api, pr_evidence

ASSOCIATIONS = {"OWNER", "MEMBER", "COLLABORATOR"}
PROCESSED = re.compile(r"<!-- governance-command-processed: source=(\d+) digest=([0-9a-f]{64}) -->")
TERMINAL_REPLY = re.compile(
    r"(Claim (?:granted|denied)|Release denied|Expiration denied) for `([A-Za-z0-9][A-Za-z0-9-]{7,63})`"
)
TERMINAL_REPLIES = {
    "claim": {"Claim granted", "Claim denied"},
    "claim-review": {"Claim granted", "Claim denied"},
    "claim-fix": {"Claim granted", "Claim denied"},
    "unclaim": {"Release denied"},
    "expire-claim": {"Expiration denied"},
}
CLAIM_ROLES = {"claim": "implement", "claim-review": "review", "claim-fix": "fix"}
CUTOVER_RECORD = Path(__file__).with_name("claim_cutover.json")


def _time(value: Any) -> datetime:
    if not isinstance(value, str):
        raise github_api.GitHubError("ClaimBot command comment omitted its creation timestamp")
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError as error:
        raise github_api.GitHubError("ClaimBot command comment has a malformed timestamp") from error
    if parsed.tzinfo is None:
        raise github_api.GitHubError("ClaimBot command timestamp omitted its timezone")
    return parsed


def _digest(body: str) -> str:
    return hashlib.sha256(body.encode("utf-8")).hexdigest()


def _legacy_cutover(repo: str) -> datetime:
    """Prove the reviewed, repository-specific boundary with the live merged PR.

    The maintainer abandoned all requests from the retired workflow era. This
    is cancellation of old requests, NOT proof they completed. Their original
    grants, denials, release evidence and any live reservation remain intact.
    Never derive a moving boundary from the current run, an environment input,
    a comment, or the latest claim. New commands must survive delayed runs.
    """
    try:
        record = json.loads(CUTOVER_RECORD.read_text(encoding="utf-8"))
        if (not isinstance(record, dict)
                or set(record) != {"repository", "deployment_pr", "merge_sha", "merged_at"}
                or record["repository"].lower() != repo.lower()
                or type(record["deployment_pr"]) is not int or record["deployment_pr"] <= 0
                or not re.fullmatch(r"[0-9a-f]{40}", record["merge_sha"])
                or not re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z", record["merged_at"])):
            raise ValueError("invalid or mismatched legacy ClaimBot cutover record")
        cutoff = _time(record["merged_at"])
    except (OSError, ValueError, TypeError, AttributeError, KeyError) as error:
        raise github_api.GitHubError(f"ClaimBot cutover record cannot be verified: {error}") from error
    pr = github_api.api(repo, f"pulls/{record['deployment_pr']}")
    base = pr.get("base") if isinstance(pr, dict) else None
    base_repo = base.get("repo") if isinstance(base, dict) else None
    if (not isinstance(pr, dict) or not isinstance(base, dict) or not isinstance(base_repo, dict)
            or pr.get("number") != record["deployment_pr"] or pr.get("state") != "closed"
            or pr.get("merged") is not True or pr.get("merge_commit_sha") != record["merge_sha"]
            or pr.get("merged_at") != record["merged_at"] or base.get("ref") != "main"
            or not isinstance(base_repo.get("full_name"), str)
            or base_repo["full_name"].lower() != repo.lower()):
        raise github_api.GitHubError("ClaimBot cutover deployment PR does not match the reviewed record")
    return cutoff


def _processed(comments: list[dict[str, Any]], comment_id: int, digest: str) -> bool:
    marker = f"<!-- governance-command-processed: source={comment_id} digest={digest} -->"
    return any(marker in (comment.get("body") or "") for comment in comments
               if (comment.get("user") or {}).get("login") == github_api.GITHUB_ACTIONS_BOT_LOGIN
               and (comment.get("user") or {}).get("id") == github_api.GITHUB_ACTIONS_BOT_ID
               and comment.get("updated_at") == comment.get("created_at"))


def _bot_authored(comment: dict[str, Any]) -> bool:
    author = comment.get("user")
    return (isinstance(author, dict) and author.get("login") == github_api.GITHUB_ACTIONS_BOT_LOGIN
            and author.get("id") == github_api.GITHUB_ACTIONS_BOT_ID)


def _comment_order(comment: dict[str, Any]) -> tuple[datetime, int]:
    comment_id = comment.get("id")
    if type(comment_id) is not int or comment_id <= 0:
        raise github_api.GitHubError("ClaimBot recovery comment omitted its numeric identity")
    return _time(comment.get("created_at")), comment_id


def _started_marker(source: dict[str, Any], command: str) -> str:
    comment_id = source.get("id")
    body = source.get("body")
    if type(comment_id) is not int or comment_id <= 0 or not isinstance(body, str):
        raise github_api.GitHubError("ClaimBot command omitted its exact source identity")
    if command not in TERMINAL_REPLIES:
        raise github_api.GitHubError("ClaimBot command has an unsupported command type")
    return (f"<!-- governance-command-started: source={comment_id} digest={_digest(body)} "
            f"command={command} -->")


def _claim_grant_receipt_matches(comment: dict[str, Any], source: dict[str, Any], token: str,
                                 command: str) -> bool:
    expected_role = CLAIM_ROLES.get(command)
    source_user = source.get("user")
    source_author = source_user.get("login") if isinstance(source_user, dict) else None
    receipts = list(claim_command.RECEIPT.finditer(comment.get("body") or ""))
    return (
        expected_role is not None
        and isinstance(source_author, str)
        and len(receipts) == 1
        and receipts[0][1] == expected_role
        and receipts[0][2] == token
        and receipts[0][3].lower() == source_author.lower()
    )


def _terminal_reply(comments: list[dict[str, Any]], source: dict[str, Any], token: str,
                    command: str) -> bool:
    """Recognize only a terminal reply after this exact source's start marker."""
    allowed_replies = TERMINAL_REPLIES.get(command)
    if allowed_replies is None:
        raise github_api.GitHubError("ClaimBot command has an unsupported command type")
    source_order = _comment_order(source)
    # ClaimBot replies do not contain the source comment ID. Denials also omit
    # the role, so a prior claim command with the same token is ambiguous across
    # claim roles; release/expiry denials are ambiguous across repeated uses of
    # the same command and token. Reinvoke instead of letting an old reply
    # complete a newer source record.
    claim_commands = {"claim", "claim-review", "claim-fix"}
    for previous in comments:
        if previous.get("id") == source.get("id"):
            continue
        previous_match = claim_command.COMMAND.fullmatch((previous.get("body") or "").strip())
        if (previous_match and previous_match[2] == token
                and ((command in claim_commands and previous_match[1] in claim_commands)
                     or previous_match[1] == command)
                and _comment_order(previous) < source_order):
            return False
    marker = _started_marker(source, command)
    marker_orders = []
    for comment in comments:
        if not _bot_authored(comment) or comment.get("updated_at") != comment.get("created_at"):
            continue
        if marker not in (comment.get("body") or ""):
            continue
        marker_order = _comment_order(comment)
        if marker_order > source_order:
            marker_orders.append(marker_order)
    if not marker_orders:
        return False

    for comment in comments:
        if not _bot_authored(comment) or comment.get("updated_at") != comment.get("created_at"):
            continue
        match = TERMINAL_REPLY.search(comment.get("body") or "")
        if not match or match[1] not in allowed_replies or match[2] != token:
            continue
        if match[1] == "Claim granted" and not _claim_grant_receipt_matches(
            comment, source, token, command,
        ):
            continue
        reply_order = _comment_order(comment)
        if max(marker_orders) < reply_order:
            return True
    return False


def _write_started_marker(repo: str, number: int, source: dict[str, Any], command: str) -> None:
    marker = _started_marker(source, command)
    github_api.api(repo, f"issues/{number}/comments", method="POST", fields={
        "body": f"ClaimBot command comment #{source['id']} started ({command}).\n\n{marker}"
    })


def pending_commands(repo: str, *, run_started_at: datetime | None = None) -> list[
    tuple[datetime, int, int, dict[str, Any], list[dict[str, Any]], re.Match[str]]
]:
    """Return unprocessed, unedited post-cutover commands in deterministic order."""
    cutoff = _legacy_cutover(repo)
    if run_started_at is not None and cutoff > run_started_at:
        raise github_api.GitHubError("ClaimBot cutover is later than the current workflow run")
    items = github_api.pages(repo, "issues?state=open&per_page=100")
    pending = []
    for item in items:
        number = item.get("number")
        if type(number) is not int or number <= 0 or item.get("state") != "open":
            raise github_api.GitHubError("Open issue pagination returned a malformed item identity/state")
        comments = github_api.comment_pages(repo, number)
        for comment in comments:
            if not isinstance(comment, dict):
                raise github_api.GitHubError("ClaimBot comment pagination returned a malformed item")
            comment_id = comment.get("id")
            body = comment.get("body")
            if not isinstance(body, str):
                raise github_api.GitHubError("ClaimBot comment omitted its body")
            match = claim_command.COMMAND.fullmatch(body.strip())
            if not match:
                continue
            author = comment.get("user")
            association = comment.get("author_association")
            if (type(comment_id) is not int or comment_id <= 0 or not isinstance(author, dict)
                    or not isinstance(author.get("login"), str) or not author["login"]
                    or type(author.get("id")) is not int
                    or not isinstance(association, str)):
                raise github_api.GitHubError("Recognized ClaimBot command omitted its exact source identity")
            if association not in ASSOCIATIONS or comment.get("updated_at") != comment.get("created_at"):
                continue
            digest = _digest(body)
            if _processed(comments, comment_id, digest):
                continue
            created = _time(comment.get("created_at"))
            # Requests at/before the reviewed deployment boundary were
            # abandoned by the maintainer. A same-second request has ambiguous
            # ordering and must be submitted afresh. Do not mark them processed,
            # infer a release, or invoke ClaimBot even if they now look eligible.
            if created <= cutoff:
                continue
            # A run that began before a new comment was posted must not claim
            # that it processed that command. Leave it for the next event or
            # scheduled drain so peer evidence can bind to the exact run.
            if run_started_at is not None and created > run_started_at:
                continue
            pending.append((created, comment_id, number, comment, comments, match))
    pending.sort(key=lambda entry: (entry[0], entry[1]))
    return pending


def _refresh_source_comment(repo: str, number: int, source: dict[str, Any]) -> tuple[
    dict[str, Any] | None, list[dict[str, Any]],
]:
    """Re-fetch the issue timeline and prove the queued source is still immutable."""
    comments = github_api.comment_pages(repo, number)
    if any(not isinstance(comment, dict) for comment in comments):
        raise github_api.GitHubError("ClaimBot comment refresh returned a malformed item")
    source_id = source.get("id")
    matches = [comment for comment in comments if comment.get("id") == source_id]
    if len(matches) != 1:
        return None, comments
    fresh = matches[0]
    source_user = source.get("user")
    fresh_user = fresh.get("user")
    if (type(source_id) is not int or type(fresh.get("id")) is not int or fresh.get("id") != source_id
            or fresh.get("body") != source.get("body")
            or fresh.get("author_association") != source.get("author_association")
            or fresh.get("created_at") != source.get("created_at")
            or fresh.get("updated_at") != source.get("updated_at")
            or not isinstance(source_user, dict) or not isinstance(fresh_user, dict)
            or type(source_user.get("id")) is not int or type(fresh_user.get("id")) is not int
            or fresh_user.get("id") != source_user.get("id")
            or fresh_user.get("login") != source_user.get("login")):
        return None, comments
    return fresh, comments


def _current_run_start(repo: str) -> datetime | None:
    if os.environ.get("GITHUB_ACTIONS", "").lower() != "true":
        return None
    expected_ref = f"{repo}/.github/workflows/governance-status-publisher.yml@refs/heads/main"
    if (os.environ.get("GITHUB_WORKFLOW_REF", "").lower() != expected_ref.lower()
            or os.environ.get("GITHUB_REF") != "refs/heads/main"
            or os.environ.get("GITHUB_REPOSITORY", "").lower() != repo.lower()):
        raise github_api.GitHubError("Durable command recovery is restricted to the consolidated publisher on main")
    run_id = os.environ.get("GITHUB_RUN_ID", "")
    if not re.fullmatch(r"[1-9][0-9]*", run_id):
        raise github_api.GitHubError("Consolidated publisher omitted its exact workflow run ID")
    run = github_api.api(repo, f"actions/runs/{int(run_id)}")
    repository = run.get("repository") if isinstance(run.get("repository"), dict) else {}
    head_sha = run.get("head_sha")
    if (run.get("id") != int(run_id) or run.get("path") != ".github/workflows/governance-status-publisher.yml"
            or type(run.get("workflow_id")) is not int or run.get("status") != "in_progress"
            or repository.get("full_name", "").lower() != repo.lower()
            or not isinstance(head_sha, str) or not re.fullmatch(r"[0-9a-f]{40}", head_sha)
            or run.get("event") not in github_api.PUBLISHER_RUN_EVENTS):
        raise github_api.GitHubError("Current workflow run does not match the trusted main-branch coordinator")
    return _time(run.get("run_started_at"))


def _invoke(repo: str, number: int, comment: dict[str, Any], match: re.Match[str], mode: str) -> None:
    environment = os.environ.copy()
    environment.update({
        "REPO": repo,
        "ISSUE": str(number),
        "AUTHOR": comment["user"]["login"],
        "ASSOCIATION": comment["author_association"],
        "BODY": comment["body"],
        "MODE": mode,
        "PYTHONUTF8": "1",
    })
    script = Path(__file__).resolve().parents[1] / "gh_ci" / "claim_command.py"
    result = subprocess.run(
        [sys.executable, "-B", str(script)], cwd=Path(__file__).resolve().parents[2],
        env=environment, capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    if result.returncode:
        raise github_api.GitHubError(
            f"ClaimBot command comment #{comment['id']} failed ({result.returncode}): "
            f"{(result.stderr or result.stdout).strip()}"
        )


def _claim_reservation_allows(repo: str, number: int, comments: list[dict[str, Any]],
                              command: str, token: str, author: str) -> bool:
    """Keep pending, malformed, legacy and unreleased receipts reserved.

    ClaimBot itself checks a role's receipt while its label exists. This queue
    guard also protects an interrupted pending receipt written just before the
    label mutation, without changing ClaimBot's established contract. Only the
    exact same role/token/author may retry its own pending or unreleased claim.
    """
    target_role = CLAIM_ROLES.get(command)
    if target_role is None:
        return True
    timeline: list[dict[str, Any]] | None = None
    for role in ("implement", "review", "fix"):
        state, claim = pr_evidence._latest_claim_record(comments, role)
        if state == "none":
            continue
        if state == "malformed":
            return False
        if state == "pending":
            records = []
            for item in comments:
                user = item.get("user") or {}
                match = pr_evidence.PENDING_RE.search(item.get("body") or "")
                if user.get("login") == github_api.GITHUB_ACTIONS_BOT_LOGIN and match and match[1] == role:
                    records.append((pr_evidence._time(item), match))
            if not records:
                return False
            latest_time = max(entry[0] for entry in records)
            latest = [entry[1] for entry in records if entry[0] == latest_time]
            if (len(latest) != 1 or role != target_role or latest[0][2] != token
                    or latest[0][3].lower() != author.lower()):
                return False
            continue
        if state == "granted":
            if timeline is None:
                timeline = github_api.pages(repo, f"issues/{number}/timeline?per_page=100")
            reservation = pr_evidence.reservation_status(repo, number, comments, role, timeline=timeline)
            if reservation == "released":
                continue
            if (reservation == "unreleased" and claim is not None and role == target_role
                    and claim.token == token and claim.actor.lower() == author.lower()):
                continue
            return False
        return False
    return True


def _pending_retirement_barriers(repo: str, target_number: int | None = None) -> dict[int, tuple]:
    """Use the same target-issue decisions and stage membership as retirement recovery."""
    from scripts.governance import stage_gate

    return {number: order for order, number, *_ in stage_gate.pending_retirements(
        repo, stage_gate.active_roadmap(repo), target_number=target_number,
    )}


def recover(repo: str, *, mode: str | None = None) -> int:
    """Process the durable command log; safe to rerun after any interruption."""
    effective_mode = mode or os.environ.get("MODE", "active")
    if effective_mode not in {"active", "paused"}:
        raise ValueError("MODE must be active or paused")
    completed = 0
    run_started_at = _current_run_start(repo)
    for _, comment_id, number, source, _comments, match in pending_commands(
        repo, run_started_at=run_started_at,
    ):
        token = match[2]
        command = match[1]
        comment, comments = _refresh_source_comment(repo, number, source)
        if comment is None:
            print(f"command-queue: #{number} source comment #{comment_id} changed or disappeared; skipped")
            continue
        if _processed(comments, comment_id, _digest(comment["body"])):
            continue
        # A reply is attributable only to a start marker for this exact source
        # comment, digest, and command type. Reply-free releases remain safely
        # replayable because ClaimBot's release operation is idempotent.
        if _terminal_reply(comments, comment, token, command):
            pass
        else:
            if command in CLAIM_ROLES:
                retirement_order = _pending_retirement_barriers(repo, number).get(number)
                if retirement_order is not None and auto_merge.comment_order(comment) > retirement_order:
                    print(f"command-queue: #{number} {command} {token} deferred by an earlier owner retirement command")
                    continue
            if command in CLAIM_ROLES and not _claim_reservation_allows(
                repo, number, comments, command, token, comment["user"]["login"],
            ):
                print(f"command-queue: #{number} {command} {token} deferred by an unresolved ClaimBot reservation")
                continue
            _write_started_marker(repo, number, comment, command)
            # A second read closes the window between the initial refresh and
            # the start-marker write. If the source changed, leave the marker
            # as an audit trail but never pass stale identity/body to ClaimBot.
            comment, comments = _refresh_source_comment(repo, number, comment)
            if comment is None:
                print(f"command-queue: #{number} source comment #{comment_id} changed after start marker; skipped")
                continue
            if _processed(comments, comment_id, _digest(comment["body"])):
                continue
            if not _terminal_reply(comments, comment, token, command):
                if command in CLAIM_ROLES:
                    retirement_order = _pending_retirement_barriers(repo, number).get(number)
                    if retirement_order is not None and auto_merge.comment_order(comment) > retirement_order:
                        print(f"command-queue: #{number} {command} {token} deferred by an earlier owner retirement command")
                        continue
                if command in CLAIM_ROLES and not _claim_reservation_allows(
                    repo, number, comments, command, token, comment["user"]["login"],
                ):
                    print(f"command-queue: #{number} {command} {token} deferred by an unresolved ClaimBot reservation")
                    continue
                # Reservation checks can make additional API calls. Refresh
                # the source once more after those checks so the exact body
                # and author passed to ClaimBot are current at invocation.
                final_comment, final_comments = _refresh_source_comment(repo, number, comment)
                if final_comment is None:
                    print(f"command-queue: #{number} source comment #{comment_id} changed before invocation; skipped")
                    continue
                comment, comments = final_comment, final_comments
                if _processed(comments, comment_id, _digest(comment["body"])):
                    continue
                if not _terminal_reply(comments, comment, token, command):
                    fresh_match = claim_command.COMMAND.fullmatch(comment["body"].strip())
                    if fresh_match is None:
                        print(f"command-queue: #{number} source comment #{comment_id} is no longer a command; skipped")
                        continue
                    _invoke(repo, number, comment, fresh_match, effective_mode)
        digest = _digest(comment["body"])
        marker = f"<!-- governance-command-processed: source={comment_id} digest={digest} -->"
        github_api.api(repo, f"issues/{number}/comments", method="POST", fields={
            "body": f"ClaimBot command comment #{comment_id} processed.\n\n{marker}"
        })
        completed += 1
    return completed


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--recover", action="store_true", help="scan and replay every unprocessed command comment")
    args = parser.parse_args()
    if not args.recover:
        parser.error("--recover is required; event payloads are not the durable source of truth")
    if os.environ.get("GITHUB_ACTIONS", "").lower() != "true":
        parser.error("command recovery may mutate state only from the trusted hosted coordinator")
    try:
        count = recover(github_api.repository())
    except (ValueError, KeyError, OSError, github_api.GitHubError) as error:
        print(f"command-queue: {error}", file=sys.stderr)
        return 1
    print(f"command-queue: processed {count} durable ClaimBot command(s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
