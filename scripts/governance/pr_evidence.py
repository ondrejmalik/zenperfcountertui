#!/usr/bin/env python3
"""Verify exact-head peer/fix evidence and its ClaimBot grant/release lifecycle."""
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timedelta
import hashlib
import re
from typing import Any

from scripts.governance import github_api

TOKEN = r"[a-zA-Z0-9][a-zA-Z0-9-]{7,63}"
IMPLEMENTATION_RE = re.compile(rf"(?im)^[ \t]*Implementation session:[ \t]*({TOKEN})(?:[ \t]+\([^\r\n]*\)\.?)?[ \t]*\r?$")
FIX_SESSION_RE = re.compile(rf"(?im)^[ \t]*(?:Prior[ \t]+)?Fix session:[ \t]*({TOKEN})(?:[ \t]+\([^\r\n]*\)\.?)?[ \t]*\r?$")
PEER_HEAD_RE = re.compile(r"(?im)^\s*Head:\s*([0-9a-f]{40})\s*$")
PEER_SESSION_RE = re.compile(rf"(?im)^\s*Session:\s*({TOKEN})\s*$")
FIX_HEAD_RE = PEER_HEAD_RE
FIX_TOKEN_RE = FIX_SESSION_RE
RELEASE_RE = re.compile(rf"(?m)^\s*(?:🤖 Agent:\s*)?/unclaim\s+({TOKEN})\s*$")
GRANT_RE = re.compile(rf"<!-- agent-claim:(implement|review|fix) ({TOKEN}) ([a-zA-Z0-9-]+) -->")
PENDING_RE = re.compile(rf"<!-- agent-claim-pending:(implement|review|fix) ({TOKEN}) ([a-zA-Z0-9-]+) -->")
PEER_PREFIX = re.compile(r"(?m)^🤖 Agent: Peer Verifier\b")
PASS_RE = re.compile(r"(?im)^\s*Verification:\s*PASS\s*$")
CHANGES_RE = re.compile(r"(?im)^\s*Verification:\s*CHANGES_REQUESTED\s*$")
ELIGIBLE_ASSOCIATIONS = {"OWNER", "MEMBER", "COLLABORATOR"}
COMMAND_PROCESSED_RE = re.compile(
    r"<!-- governance-command-processed: source=(\d+) digest=([0-9a-f]{64}) -->"
)
COMMAND_STARTED_RE = re.compile(
    r"<!-- governance-command-started: source=(\d+) digest=([0-9a-f]{64}) command=([a-z-]+) -->"
)
LEGACY_CLAIM_WORKFLOW = ".github/workflows/claim-command.yml"
GOVERNANCE_WORKFLOW = ".github/workflows/governance-status-publisher.yml"


@dataclass(frozen=True)
class ClaimEvidence:
    token: str
    actor: str
    granted_at: datetime
    grant_comment_id: int


@dataclass(frozen=True)
class PeerEvidence:
    head_sha: str
    token: str
    reviewer: str
    verdict: str
    verdict_comment_id: int
    release_comment_id: int
    release_run_id: int


@dataclass(frozen=True)
class FixEvidence:
    head_sha: str
    token: str
    author: str
    completion_comment_id: int
    release_comment_id: int
    release_run_id: int


def _time(item: dict[str, Any]) -> datetime:
    value = item.get("created_at")
    if not isinstance(value, str):
        raise ValueError("GitHub evidence omitted its creation timestamp")
    parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        raise ValueError("GitHub evidence timestamp has no timezone")
    return parsed


def _latest_claim_record(comments: list[dict[str, Any]], role: str) -> tuple[str, ClaimEvidence | None]:
    if role not in {"implement", "review", "fix"}:
        raise ValueError(f"Unsupported ClaimBot role {role!r}")
    relevant: list[tuple[datetime, dict[str, Any], re.Match[str] | None, str]] = []
    for comment in comments:
        if (comment.get("user") or {}).get("login") != "github-actions[bot]":
            continue
        body = comment.get("body") or ""
        has_role_marker = (f"agent-claim:{role}" in body or f"agent-claim-pending:{role}" in body or
                           (body.startswith("🤖 Agent: ClaimBot") and f"({role})" in body and
                            ("Claim granted" in body or "Claim pending" in body)))
        if not has_role_marker:
            continue
        author = comment.get("user") or {}
        if (author.get("login") != github_api.GITHUB_ACTIONS_BOT_LOGIN
                or author.get("id") != github_api.GITHUB_ACTIONS_BOT_ID
                or type(comment.get("id")) is not int or comment["id"] <= 0
                or comment.get("updated_at") != comment.get("created_at")):
            relevant.append((_time(comment), comment, None, "malformed"))
            continue
        granted = GRANT_RE.findall(body)
        pending = PENDING_RE.findall(body)
        marker_count = body.count(f"<!-- agent-claim:{role}") + body.count(f"<!-- agent-claim-pending:{role}")
        if len(granted) + len(pending) != 1 or marker_count != len(granted) + len(pending):
            relevant.append((_time(comment), comment, None, "malformed"))
            continue
        matches = list(GRANT_RE.finditer(body)) + list(PENDING_RE.finditer(body))
        match = matches[0]
        if match[1] != role:
            relevant.append((_time(comment), comment, None, "malformed"))
        elif pending:
            relevant.append((_time(comment), comment, match, "pending"))
        else:
            relevant.append((_time(comment), comment, match, "granted"))
    if not relevant:
        return "none", None
    latest_time = max(value[0] for value in relevant)
    latest = [value for value in relevant if value[0] == latest_time]
    if len(latest) != 1:
        return "malformed", None
    _, comment, match, state = latest[0]
    if state != "granted" or match is None:
        return state, None
    return state, ClaimEvidence(
        token=match[2], actor=match[3], granted_at=_time(comment),
        grant_comment_id=int(comment.get("id") or 0),
    )


def claim_status(comments: list[dict[str, Any]], role: str) -> str:
    """Return none/granted/pending/malformed for the latest role-specific ClaimBot receipt."""
    return _latest_claim_record(comments, role)[0]


def reservation_status(repo: str, number: int, comments: list[dict[str, Any]],
                       role: str, *, timeline: list[dict[str, Any]] | None = None) -> str:
    """Distinguish a historical grant from a grant whose release is unproved.

    A missing label alone cannot establish release; scheduled expiration and
    explicit unclaim both leave a bot unlabeled event on the item timeline.
    """
    status, claim = _latest_claim_record(comments, role)
    if claim is None:
        return status
    label = "in-progress" if role == "implement" else f"{role}-in-progress"
    events = timeline if timeline is not None else github_api.pages(
        repo, f"issues/{number}/timeline?per_page=100",
    )
    transitions = [
        event for event in events
        if event.get("event") in {"labeled", "unlabeled"}
        and (event.get("label") or {}).get("name") == label
        and _time(event) >= claim.granted_at
    ]
    if not transitions:
        return "unreleased"
    newest_time = max(map(_time, transitions))
    newest = [event for event in transitions if _time(event) == newest_time]
    if len(newest) != 1:
        return "malformed"
    event = newest[0]
    actor = event.get("actor") or {}
    if (event.get("event") != "unlabeled" or
            actor.get("login") != github_api.GITHUB_ACTIONS_BOT_LOGIN or
            actor.get("id") != github_api.GITHUB_ACTIONS_BOT_ID):
        return "unreleased"
    return "released"


def _latest_claim(comments: list[dict[str, Any]], role: str) -> ClaimEvidence | None:
    return _latest_claim_record(comments, role)[1]


def _claim_tokens(comments: list[dict[str, Any]], role: str) -> set[str]:
    if role not in {"review", "fix"}:
        raise ValueError(f"Unsupported ClaimBot role {role!r}")
    tokens: set[str] = set()
    for comment in comments:
        if (comment.get("user") or {}).get("login") != "github-actions[bot]":
            continue
        body = comment.get("body") or ""
        for match in list(GRANT_RE.finditer(body)) + list(PENDING_RE.finditer(body)):
            if match[1] == role:
                tokens.add(match[2])
    return tokens


def _claim_runs(repo: str) -> list[dict[str, Any]]:
    # Keep historical ClaimBot run evidence queryable while new commands are
    # drained by the single durable governance coordinator on any event type.
    legacy = github_api.pages(
        repo, "actions/workflows/claim-command.yml/runs?event=issue_comment&per_page=100",
        collection_key="workflow_runs",
    )
    current = github_api.pages(
        repo, "actions/workflows/governance-status-publisher.yml/runs?per_page=100",
        collection_key="workflow_runs",
    )
    combined = legacy + current
    ids = [run.get("id") for run in combined]
    if any(type(value) is not int or value <= 0 for value in ids) or len(ids) != len(set(ids)):
        raise github_api.GitHubError("ClaimBot workflow run history has malformed or duplicate identities")
    return combined


def _publisher_run_bounds(repo: str, run: dict[str, Any]) -> tuple[datetime, datetime] | None:
    """Validate coordinator identity and bound candidate jobs, including older attempts."""
    repository = run.get("repository")
    actor_info = run.get("actor")
    repository_name = repository.get("full_name") if isinstance(repository, dict) else None
    actor = actor_info.get("login") if isinstance(actor_info, dict) else None
    head_sha = run.get("head_sha")
    event = run.get("event")
    if (run.get("path") != GOVERNANCE_WORKFLOW or
            run.get("conclusion") not in {"success", "failure", "cancelled", "timed_out"} or
            run.get("status", "completed") != "completed" or
            type(run.get("id")) is not int or run["id"] <= 0 or
            type(run.get("workflow_id")) is not int or run["workflow_id"] <= 0 or
            type(run.get("run_attempt")) is not int or run["run_attempt"] <= 0 or
            not isinstance(repository_name, str) or repository_name.lower() != repo.lower() or
            not isinstance(head_sha, str) or not re.fullmatch(r"[0-9a-f]{40}", head_sha) or
            not isinstance(actor, str) or not actor.strip() or
            event not in github_api.PUBLISHER_RUN_EVENTS or
            (event not in {"pull_request_target", "workflow_run"} and run.get("head_branch") != "main")):
        return None
    try:
        created = _time(run)
        started = _time({"created_at": run.get("run_started_at")})
        ended = _time({"created_at": run.get("updated_at")})
    except ValueError:
        return None
    return (created, ended) if created <= started <= ended else None


def _publisher_job_intervals(repo: str, run: dict[str, Any], bounds: tuple[datetime, datetime]
                             ) -> list[tuple[datetime, datetime]]:
    """Use actual serialized command step execution, not overlapping queued run windows.

    Query every attempt because a later rerun must not erase a committed release.
    Skipped event jobs, unrelated steps and non-owner maintenance cannot prove
    writes. An interrupted command step may have committed the exact bot writes.
    """
    jobs = github_api.pages(repo, f"actions/runs/{run['id']}/jobs?filter=all&per_page=100",
                            collection_key="jobs")
    intervals = []
    seen = set()
    step_names = {"reconcile": "Recover every durable ClaimBot command",
                  "maintenance": "Reconcile commands without authorizing any merge"}
    completed = {"success", "failure", "cancelled", "timed_out"}
    for job in jobs:
        if (not isinstance(job, dict) or type(job.get("id")) is not int or job["id"] <= 0
                or job["id"] in seen or job.get("run_id") != run["id"]
                or job.get("head_sha") != run["head_sha"]
                or type(job.get("run_attempt")) is not int or not 0 < job["run_attempt"] <= run["run_attempt"]):
            raise github_api.GitHubError("Malformed or mismatched coordinator job history")
        seen.add(job["id"])
        name = job.get("name")
        if name not in step_names or job.get("status") != "completed" or job.get("conclusion") not in completed:
            continue
        attempt = run
        if job["run_attempt"] != run["run_attempt"]:
            attempt = github_api.api(repo, f"actions/runs/{run['id']}/attempts/{job['run_attempt']}")
            if (attempt.get("id") != run["id"] or attempt.get("workflow_id") != run["workflow_id"]
                    or attempt.get("run_attempt") != job["run_attempt"] or attempt.get("head_sha") != run["head_sha"]
                    or _publisher_run_bounds(repo, attempt) is None):
                raise github_api.GitHubError("Historical coordinator attempt identity does not match the job")
        attempt_bounds = _publisher_run_bounds(repo, attempt)
        if name == "maintenance":
            owner = repo.split("/", 1)[0].lower()
            if (attempt.get("event") != "workflow_dispatch" or attempt.get("head_branch") != "main"
                    or (attempt.get("actor") or {}).get("login", "").lower() != owner
                    or (attempt.get("triggering_actor") or {}).get("login", "").lower() != owner):
                continue
        steps = job.get("steps")
        if not isinstance(steps, list) or any(not isinstance(step, dict) for step in steps):
            raise github_api.GitHubError("Coordinator job omitted command step history")
        matches = [step for step in steps if step.get("name") == step_names[name]]
        if len(matches) > 1:
            raise github_api.GitHubError("Coordinator job contains ambiguous command steps")
        if not matches or matches[0].get("status") != "completed" or matches[0].get("conclusion") not in completed:
            continue
        step = matches[0]
        try:
            job_start = _time({"created_at": job.get("started_at")})
            job_end = _time({"created_at": job.get("completed_at")})
            begin = _time({"created_at": step.get("started_at")})
            end = _time({"created_at": step.get("completed_at")})
        except ValueError:
            continue
        if (attempt_bounds is not None and bounds[0] <= attempt_bounds[0] <= job_start
                <= begin <= end <= job_end <= attempt_bounds[1] <= bounds[1]):
            intervals.append((begin, end))
    return intervals


def _durable_release_run(repo: str, source: dict[str, Any], comments: list[dict[str, Any]],
                         runs: list[dict[str, Any]], timeline: list[dict[str, Any]],
                         claim: ClaimEvidence, role: str) -> dict[str, Any] | None:
    """Bind execution and completion separately to the same immutable command.

    An interrupted run may remove a label before the retry writes its processed
    marker. A later unrelated step may fail after both writes. Neither invalidates
    the committed release, but an unattributed label removal proves nothing.
    """
    source_time = _time(source)
    source_id = source.get("id")
    if type(source_id) is not int or source_id <= 0:
        return None
    identity = (str(source_id), hashlib.sha256(source["body"].encode("utf-8")).hexdigest())
    bot_comments = [c for c in comments
                    if (c.get("user") or {}).get("login") == github_api.GITHUB_ACTIONS_BOT_LOGIN
                    and (c.get("user") or {}).get("id") == github_api.GITHUB_ACTIONS_BOT_ID
                    and c.get("updated_at") == c.get("created_at")]
    receipts = [c for c in bot_comments if COMMAND_PROCESSED_RE.findall(c.get("body") or "") == [identity]]
    if len(receipts) != 1:
        return None
    receipt = receipts[0]
    receipt_time = _time(receipt)
    if type(receipt.get("id")) is not int or receipt["id"] <= source_id or receipt_time < source_time:
        return None

    # A release must explain the latest role transition, not just some earlier
    # bot removal. Reject ambiguous timestamps and manual removals.
    transitions = [e for e in timeline if e.get("event") in {"labeled", "unlabeled"}
                   and (e.get("label") or {}).get("name") == f"{role}-in-progress"
                   and _time(e) >= claim.granted_at]
    if not transitions:
        return None
    removal_time = max(map(_time, transitions))
    latest = [e for e in transitions if _time(e) == removal_time]
    if len(latest) != 1 or not source_time <= removal_time <= receipt_time:
        return None
    removal = latest[0]
    actor = removal.get("actor") or {}
    if (removal.get("event") != "unlabeled" or actor.get("login") != github_api.GITHUB_ACTIONS_BOT_LOGIN
            or actor.get("id") != github_api.GITHUB_ACTIONS_BOT_ID):
        return None

    # The nearest prior command start on this item must be this exact unclaim.
    # Another command's start, or indistinguishable timestamps, is ambiguous.
    starts = [(c, markers[0]) for c in bot_comments
              if len(markers := COMMAND_STARTED_RE.findall(c.get("body") or "")) == 1
              and _time(c) <= removal_time]
    if not starts:
        return None
    start_time = max(_time(c) for c, _ in starts)
    latest_starts = [(c, marker) for c, marker in starts if _time(c) == start_time]
    if len(latest_starts) != 1:
        return None
    start, marker = latest_starts[0]
    if (marker != (*identity, "unclaim") or type(start.get("id")) is not int
            or not source_id < start["id"] < receipt["id"] or start_time < source_time):
        return None

    intervals = []
    for run in runs:
        bounds = _publisher_run_bounds(repo, run)
        if bounds is None or not (bounds[0] <= start_time <= removal_time <= bounds[1]
                                  or bounds[0] <= receipt_time <= bounds[1]):
            continue
        intervals.extend((run, job_bounds) for job_bounds in _publisher_job_intervals(repo, run, bounds)
                         if job_bounds[0] >= source_time)
    execution_runs = [run for run, (begin, end) in intervals if begin <= start_time <= removal_time <= end]
    receipt_runs = [run for run, (begin, end) in intervals if begin <= receipt_time <= end]
    if len(execution_runs) != 1 or len(receipt_runs) != 1:
        return None
    return receipt_runs[0]


def _release_evidence(repo: str, pr: dict[str, Any], comments: list[dict[str, Any]],
                      claim: ClaimEvidence, after: datetime, role: str,
                      claim_runs: list[dict[str, Any]] | None,
                      claim_timeline: list[dict[str, Any]] | None) -> tuple[dict[str, Any], dict[str, Any]] | None:
    releases = []
    for comment in comments:
        created = _time(comment)
        if created <= after:
            continue
        match = RELEASE_RE.fullmatch((comment.get("body") or "").strip())
        user = (comment.get("user") or {}).get("login", "")
        if (match and match[1] == claim.token and user.lower() == claim.actor.lower() and
                comment.get("updated_at", comment.get("created_at")) == comment.get("created_at") and
                comment.get("author_association") in ELIGIBLE_ASSOCIATIONS):
            releases.append((created, comment))
    if not releases:
        return None
    runs = claim_runs if claim_runs is not None else _claim_runs(repo)
    timeline = claim_timeline if claim_timeline is not None else github_api.pages(
        repo, f"issues/{pr['number']}/timeline?per_page=100",
    )
    matching = []
    ordered = sorted(releases, key=lambda value: value[0])
    for index, (release_time, release_comment) in enumerate(ordered):
        next_time = ordered[index + 1][0] if index + 1 < len(ordered) else None
        if next_time == release_time:
            return None
        source_id = release_comment.get("id")
        if type(source_id) is not int or source_id <= 0:
            continue
        durable = _durable_release_run(repo, release_comment, comments, runs, timeline, claim, role)
        if durable is not None:
            matching.append((release_comment, durable))
        for run in runs:
            if (run.get("path") != LEGACY_CLAIM_WORKFLOW or run.get("conclusion") != "success" or
                    type(run.get("id")) is not int):
                continue
            try:
                started = _time({"created_at": run.get("run_started_at")})
                ended = _time({"created_at": run.get("updated_at")})
            except ValueError:
                continue
            if started < release_time or started > ended:
                continue
            if next_time is not None and started >= next_time:
                continue
            # Preserve the historical direct ClaimBot actor/run contract.
            actor = (run.get("actor") or {}).get("login")
            try:
                run_created = _time(run)
            except ValueError:
                continue
            if (run.get("event") != "issue_comment" or
                    run.get("head_branch") != "main" or
                    run.get("display_title") != pr.get("title") or
                    not isinstance(actor, str) or actor.lower() != claim.actor.lower() or
                    not release_time <= run_created <= release_time + timedelta(minutes=2)):
                continue
            # The existing ClaimBot does not post a positive unclaim receipt.
            # A successful run by itself is insufficient (denials also exit 0).
            # Require the actual bot removal on this item's own timeline.
            removals = []
            for event in timeline:
                label_info = event.get("label") if isinstance(event.get("label"), dict) else {}
                actor_info = event.get("actor") if isinstance(event.get("actor"), dict) else {}
                if (event.get("event") != "unlabeled"
                        or label_info.get("name") != f"{role}-in-progress"
                        or actor_info.get("login") != github_api.GITHUB_ACTIONS_BOT_LOGIN
                        or actor_info.get("id") != github_api.GITHUB_ACTIONS_BOT_ID):
                    continue
                try:
                    removal_time = _time(event)
                except ValueError:
                    continue
                if not started <= removal_time <= ended:
                    continue
                removals.append(event)
            if len(removals) == 1:
                matching.append((release_comment, run))
    if len(matching) != 1:
        return None
    return matching[0]


def _verdict(repo: str, pr: dict[str, Any], *, expected: str,
             comments: list[dict[str, Any]] | None = None,
             claim_runs: list[dict[str, Any]] | None = None,
             claim_timeline: list[dict[str, Any]] | None = None) -> PeerEvidence | None:
    number = pr.get("number")
    head = (pr.get("head") or {}).get("sha")
    if type(number) is not int or not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head):
        return None
    implementation = IMPLEMENTATION_RE.findall(pr.get("body") or "")
    fixes = FIX_SESSION_RE.findall(pr.get("body") or "")
    if len(implementation) != 1:
        return None
    comments = comments if comments is not None else github_api.comment_pages(repo, number)
    if any(claim_status(comments, role) in {"pending", "malformed"} for role in ("review", "fix")):
        return None
    claim = _latest_claim(comments, "review")
    if claim is None or claim.token in set(implementation + fixes) | _claim_tokens(comments, "fix"):
        return None

    verdicts: list[tuple[datetime, dict[str, Any], str]] = []
    malformed_times = []
    for comment in comments:
        text = comment.get("body") or ""
        if not PEER_PREFIX.search(text):
            continue
        heads = PEER_HEAD_RE.findall(text)
        sessions = PEER_SESSION_RE.findall(text)
        passes = PASS_RE.findall(text)
        changes = CHANGES_RE.findall(text)
        if heads == [head] and len(sessions) == 1 and len(passes) + len(changes) == 1:
            if comment.get("updated_at", comment.get("created_at")) != comment.get("created_at"):
                malformed_times.append(_time({"created_at": comment.get("updated_at")}))
            else:
                verdicts.append((_time(comment), comment, "PASS" if passes else "CHANGES_REQUESTED"))
        elif head in heads:
            malformed_times.append(_time(comment))
    matching = [item for item in verdicts if PEER_SESSION_RE.findall(item[1].get("body") or "") == [claim.token]]
    if not matching:
        return None
    verdict_time, verdict_comment, verdict = max(matching, key=lambda value: value[0])
    if sum(created == verdict_time for created, _, _ in matching) != 1:
        return None
    if verdict != expected or verdict_time < claim.granted_at:
        return None
    if any(created >= verdict_time for created in malformed_times):
        return None
    reviewer = (verdict_comment.get("user") or {}).get("login")
    if (not isinstance(reviewer, str) or reviewer.lower() != claim.actor.lower() or
            verdict_comment.get("author_association") not in ELIGIBLE_ASSOCIATIONS):
        return None
    if any(created >= verdict_time and status != verdict
           for created, _, status in verdicts):
        return None
    # A subsequent fix grant or completion invalidates any earlier review of
    # the same SHA, even if a branch has been reset to an older reviewed head.
    fix_claim = _latest_claim(comments, "fix")
    if fix_claim is not None and fix_claim.granted_at >= claim.granted_at:
        return None
    release = _release_evidence(repo, pr, comments, claim, verdict_time, "review", claim_runs, claim_timeline)
    if release is None:
        return None
    labels = github_api.labels(pr)
    if labels & {"review-in-progress", "fix-in-progress"}:
        return None
    release_comment, run = release
    return PeerEvidence(
        head_sha=head, token=claim.token, reviewer=reviewer, verdict=verdict,
        verdict_comment_id=int(verdict_comment.get("id") or 0),
        release_comment_id=int(release_comment.get("id") or 0),
        release_run_id=int(run.get("id") or 0),
    )


def peer_verification(repo: str, pr: dict[str, Any], *, comments: list[dict[str, Any]] | None = None,
                      claim_runs: list[dict[str, Any]] | None = None,
                      claim_timeline: list[dict[str, Any]] | None = None) -> PeerEvidence | None:
    """Return PASS only when the latest matching review claim was granted, released and processed."""
    return _verdict(repo, pr, expected="PASS", comments=comments, claim_runs=claim_runs, claim_timeline=claim_timeline)


def peer_changes_requested(repo: str, pr: dict[str, Any], *, comments: list[dict[str, Any]] | None = None,
                           claim_runs: list[dict[str, Any]] | None = None,
                           claim_timeline: list[dict[str, Any]] | None = None) -> PeerEvidence | None:
    """Return a released, structured CHANGES_REQUESTED verdict for the exact current head."""
    return _verdict(repo, pr, expected="CHANGES_REQUESTED", comments=comments, claim_runs=claim_runs, claim_timeline=claim_timeline)


def fix_completion(repo: str, pr: dict[str, Any], *, comments: list[dict[str, Any]] | None = None,
                   claim_runs: list[dict[str, Any]] | None = None,
                   claim_timeline: list[dict[str, Any]] | None = None) -> FixEvidence | None:
    """Prove the current PR head was produced by the latest ClaimBot fix session and released."""
    number = pr.get("number")
    head = (pr.get("head") or {}).get("sha")
    if type(number) is not int or not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head):
        return None
    body_tokens = set(FIX_SESSION_RE.findall(pr.get("body") or ""))
    if not body_tokens:
        return None
    comments = comments if comments is not None else github_api.comment_pages(repo, number)
    if claim_status(comments, "review") in {"pending", "malformed"}:
        return None
    claim = _latest_claim(comments, "fix")
    if claim is None or claim.token not in body_tokens:
        return None

    completions = []
    for comment in comments:
        text = comment.get("body") or ""
        tokens = FIX_TOKEN_RE.findall(text)
        heads = FIX_HEAD_RE.findall(text)
        if (tokens == [claim.token] and heads == [head] and
                (comment.get("user") or {}).get("login", "").lower() == claim.actor.lower() and
                comment.get("author_association") in ELIGIBLE_ASSOCIATIONS and
                _time(comment) >= claim.granted_at):
            completions.append(comment)
    if not completions:
        return None
    completion = max(completions, key=_time)
    completion_time = _time(completion)
    release = _release_evidence(repo, pr, comments, claim, completion_time, "fix", claim_runs, claim_timeline)
    if release is None:
        return None
    labels = github_api.labels(pr)
    if labels & {"review-in-progress", "fix-in-progress"}:
        return None
    release_comment, run = release
    return FixEvidence(
        head_sha=head, token=claim.token, author=claim.actor,
        completion_comment_id=int(completion.get("id") or 0),
        release_comment_id=int(release_comment.get("id") or 0),
        release_run_id=int(run.get("id") or 0),
    )
