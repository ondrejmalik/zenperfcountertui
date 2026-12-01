#!/usr/bin/env python3
"""Machine-evaluate stage eligibility and process exact-head maintainer commands."""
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

from scripts.governance import auto_merge, github_api, protected_path_review
from scripts.gh_ci import claim_command
from scripts.governance.pr_evidence import peer_verification, reservation_status
from scripts.governance.roadmap_sync import (
    BLOCKED_LABELS, META_LABELS, closing_issue_numbers, goals_stage_identity, linked_issue_numbers,
    marker_pair, milestone_number, replace_region, stage_identity, validate_stage_membership,
)

TICK = chr(96)
REVIEW_META_START = "<!-- stage-review-metadata:start -->"
REVIEW_META_END = "<!-- stage-review-metadata:end -->"
REVIEW_CHECKLIST_START = "<!-- stage-review-checklist:start -->"
REVIEW_CHECKLIST_END = "<!-- stage-review-checklist:end -->"
SHA_RE = re.compile(r"[0-9a-f]{40}")
CANDIDATE_SHA_RE = re.compile(r"(?im)^\*\*Integration Candidate SHA:\*\*\s*" + TICK + r"([0-9a-f]{40})" + TICK + r"\s*$")
CANDIDATE_BASE_RE = re.compile(r"(?im)^\*\*Integration Candidate Base SHA:\*\*\s*" + TICK + r"([0-9a-f]{40})" + TICK + r"\s*$")
CANDIDATE_BRANCH_RE = re.compile(r"(?im)^\*\*Integration Candidate Branch:\*\*\s*" + TICK + r"([A-Za-z0-9._/-]+)" + TICK + r"\s*$")
CANDIDATE_RUN_RE = re.compile(r"(?im)^\*\*Integration Candidate Workflow Run:\*\*\s*`?(\d+)`?\s*$")
CANDIDATE_PR_RE = re.compile(r"(?m)^\s*-\s*#(\d+)\s+([0-9a-f]{40})\s*$")
BATCH_COMMAND = re.compile(r"\s*/authorize-batch\s+([0-9a-f]{40})\s*")
APPROVE_COMMAND = re.compile(r"\s*/approve-stage\s+([0-9a-f]{40})\s*")
RETIREMENT_RE = re.compile(r"(?im)^\s*/retire-stage-item\s+#?(\d+)\s+([0-9a-f]{40})\s*$")
REVOKE_BATCH = re.compile(r"\s*/revoke-batch\s+([0-9a-f]{40})\s*")
CLAIM_LABELS = {"in-progress", "review-in-progress", "fix-in-progress", "in progress"}
AUDIT_REQUIREMENTS = (
    "Review the complete baseline-to-final-main range and every active G-01..G-06 criterion",
    "Reconcile historical governance exceptions and retained independent review evidence",
    "Reconcile performance regression evidence and required BAAB dispositions",
    "Verify G-10/G-12 readiness contracts and release blockers",
    "Record findings and set Audit State to `awaiting-approval` only after review is complete",
)
AUDIT_HEADINGS = (
    "Current audit findings and dispositions",
    "Current historical exception dispositions",
    "Performance and release dispositions",
)
INVALIDATION = re.compile(r"<!-- stage-(?:audit|approval)-invalidated:(?:[0-9a-f]{40})(?: after=\d+)? -->")
AUDIT_READY = re.compile(r"<!-- stage-audit-ready: sha=([0-9a-f]{40}) audit=([0-9a-f]{64}) generation=(\d+) -->")
STAGE_APPROVAL = re.compile(r"<!-- stage-approval: ([0-9a-f]{40}) command=(\d+) audit=([0-9a-f]{64}) generation=(\d+) -->")
BLOCKERS = {
    "blocked", "needs-human", "needs-human-review", "needs-triage", "off-goal", "anti-goal",
    "do-not-merge", "changes-requested", "needs-review", "needs-rebase", "merge-conflict", "perf-override-needed",
}
HISTORICAL_EVIDENCE_EXCEPTION_PRS = frozenset({55, 57})


def _record_evidence_gap(number: int, message: str, blockers: list[str], warnings: list[str]) -> None:
    """Only the two explicitly recorded pre-governance PRs may be dispositioned as historical gaps."""
    if number in HISTORICAL_EVIDENCE_EXCEPTION_PRS:
        warnings.append(message)
    else:
        blockers.append(message)


def _git(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args], capture_output=True, text=True, encoding="utf-8", errors="replace", check=check
    )


def _owner(repo: str) -> str:
    return repo.split("/", 1)[0].lower()


def _main_sha(repo: str) -> str:
    result = github_api.api(repo, "git/ref/heads/main")
    sha = (result.get("object") or {}).get("sha")
    if not isinstance(sha, str) or not SHA_RE.fullmatch(sha):
        raise ValueError("GitHub did not return the exact current main SHA")
    return sha


def _baseline_sha(body: str) -> str:
    match = re.search(r"(?im)^\*\*Baseline Commit / Tag:\*\*\s*(.+?)\s*$", body)
    if not match:
        raise ValueError("Roadmap baseline is missing")
    value = match.group(1).strip().strip(TICK)
    resolved = _git("rev-parse", "--verify", "--end-of-options", f"{value}^{{commit}}", check=False)
    if resolved.returncode != 0 or not SHA_RE.fullmatch(resolved.stdout.strip()):
        raise ValueError(f"Roadmap baseline {value!r} cannot be resolved to a commit")
    return resolved.stdout.strip()


def _is_ancestor(ancestor: str, descendant: str) -> bool:
    return _git("merge-base", "--is-ancestor", ancestor, descendant, check=False).returncode == 0


def _check_success(repo: str, sha: str, name: str) -> bool:
    latest = github_api.latest_check_results(github_api.check_runs(repo, sha))
    run = latest.get(name)
    return bool(run and (run.get("app") or {}).get("id") == github_api.GITHUB_ACTIONS_APP_ID
                and run.get("status") == "completed" and run.get("conclusion") == "success")


def active_roadmap(repo: str) -> dict[str, Any]:
    boards = [item for item in github_api.pages(repo, "issues?state=open&per_page=100")
              if "pull_request" not in item and {"roadmap", "stage:active"} <= github_api.labels(item)]
    if len(boards) != 1:
        raise ValueError(f"Expected exactly one open active Roadmap, found {len(boards)}")
    return boards[0]


def _stage_items(repo: str, roadmap: dict[str, Any]) -> tuple[dict[str, Any], list[dict[str, Any]], list[dict[str, Any]]]:
    milestone = roadmap.get("milestone")
    if not isinstance(milestone, dict) or milestone.get("state") != "open":
        raise ValueError("Active Roadmap must be assigned to one open GitHub milestone")
    issues = [item for item in github_api.pages(repo, "issues?state=all&per_page=100")
              if "pull_request" not in item and milestone_number(item) == milestone["number"]]
    prs = [item for item in github_api.pages(repo, "pulls?state=all&per_page=100")
           if milestone_number(item) == milestone["number"]]
    return milestone, issues, prs


def _retirement_marker(number: int, sha: str, command_id: int) -> str:
    return f"<!-- stage-retirement: issue={number} sha={sha} command={command_id} -->"


def _retirement_receipt(comments: list[dict[str, Any]], number: int, sha: str,
                        command: dict[str, Any]) -> bool:
    marker = _retirement_marker(number, sha, command["id"])
    return any(auto_merge.trusted_bot(c) and marker in (c.get("body") or "")
               and c.get("updated_at") == c.get("created_at")
               and auto_merge.comment_order(c) > auto_merge.comment_order(command)
               for c in comments)


def _retirement_receipt_is_pending(repo: str, number: int, sha: str, command_id: int) -> bool:
    issue = github_api.api(repo, f"issues/{number}")
    comments = github_api.comment_pages(repo, number)
    marker = _retirement_marker(number, sha, command_id)
    receipt_exists = any(auto_merge.trusted_bot(c) and marker in (c.get("body") or "")
                         and c.get("updated_at") == c.get("created_at") for c in comments)
    completed = (issue.get("state") == "closed"
                 and "retired-by-maintainer" in github_api.labels(issue))
    return receipt_exists and not completed


def _is_retired(repo: str, issue: dict[str, Any], current_main: str) -> bool:
    if issue.get("state") != "closed" or "retired-by-maintainer" not in github_api.labels(issue):
        return False
    comments = github_api.comment_pages(repo, issue["number"])
    decisions = []
    for comment in comments:
        if not auto_merge.owner_command(repo, comment):
            continue
        match = RETIREMENT_RE.fullmatch((comment.get("body") or "").strip())
        if match and int(match[1]) == issue["number"]:
            decisions.append((auto_merge.comment_order(comment), match[2], comment))
    if not decisions:
        return False
    _, sha, command = max(decisions, key=lambda decision: decision[0])
    return (_is_ancestor(sha, current_main) and
            _retirement_receipt(comments, issue["number"], sha, command))


def evaluate_stage(repo: str, roadmap: dict[str, Any] | None = None) -> dict[str, Any]:
    roadmap = roadmap or active_roadmap(repo)
    milestone, issues, prs = _stage_items(repo, roadmap)
    main_sha = _main_sha(repo)
    baseline = _baseline_sha(roadmap.get("body") or "")
    _, goal_label = stage_identity(roadmap.get("body") or "")
    if goals_stage_identity() != stage_identity(roadmap.get("body") or ""):
        raise ValueError("Active Roadmap stage identity does not match GOALS.md")
    all_issues = github_api.pages(repo, "issues?state=all&per_page=100")
    all_prs = github_api.pages(repo, "pulls?state=all&per_page=100")
    validate_stage_membership(repo, milestone, goal_label, all_issues, all_prs)
    stage_issue_numbers = {issue["number"] for issue in issues}
    stage_issues_by_number = {issue["number"]: issue for issue in issues}
    blockers: list[str] = []
    warnings: list[str] = []
    if not _is_ancestor(baseline, main_sha):
        blockers.append("stage baseline is not an ancestor of current main")
    if not _check_success(repo, main_sha, "verify"):
        blockers.append("latest aggregate verify check on current main is not successful")

    merged_deliveries: dict[int, list[dict[str, Any]]] = {}
    closed_unmerged = []
    for pr in prs:
        names = github_api.labels(pr)
        if pr.get("state") == "open":
            blockers.append(f"open stage PR #{pr['number']}")
            if names & CLAIM_LABELS:
                blockers.append(f"active ClaimBot reservation on PR #{pr['number']}")
        elif not pr.get("merged_at"):
            closed_unmerged.append(pr)
        else:
            head = (pr.get("head") or {}).get("sha")
            merge_sha = pr.get("merge_commit_sha")
            if not isinstance(head, str) or not SHA_RE.fullmatch(head):
                blockers.append(f"merged stage PR #{pr['number']} has no exact source head")
            if not isinstance(merge_sha, str) or not SHA_RE.fullmatch(merge_sha):
                blockers.append(f"merged stage PR #{pr['number']} has no exact merge commit")
            elif not _is_ancestor(merge_sha, main_sha):
                blockers.append(f"merged stage PR #{pr['number']} merge commit is not on current main")
            elif not _is_ancestor(baseline, merge_sha):
                blockers.append(f"merged stage PR #{pr['number']} merge commit is outside the stage baseline range")
            linked = linked_issue_numbers(pr.get("body") or "")
            closing = closing_issue_numbers(pr.get("body") or "")
            if not linked:
                blockers.append(f"merged PR #{pr['number']} has no linked stage delivery issue")
            elif len(linked) != 1 or len(closing) > 1 or (closing and closing[0] != linked[0]):
                blockers.append(
                    f"merged stage PR #{pr['number']} must link exactly one stage issue and close at most that issue"
                )
            elif linked[0] not in stage_issue_numbers:
                blockers.append(f"merged stage PR #{pr['number']} links issue #{linked[0]} outside the active milestone")
            elif (linked_issue := stage_issues_by_number[linked[0]]) and (
                    github_api.labels(linked_issue) & META_LABELS or goal_label not in github_api.labels(linked_issue)):
                blockers.append(f"merged stage PR #{pr['number']} links a meta or non-stage issue #{linked[0]}")
            elif closing:
                merged_deliveries.setdefault(closing[0], []).append(pr)
            if names & CLAIM_LABELS:
                blockers.append(f"merged PR #{pr['number']} retains an active ClaimBot label")
            if names & BLOCKERS:
                _record_evidence_gap(
                    pr["number"],
                    f"merged PR #{pr['number']} retains historical blocker labels: " +
                    ", ".join(sorted(names & BLOCKERS)),
                    blockers, warnings,
                )
            if isinstance(head, str) and SHA_RE.fullmatch(head):
                comments = github_api.comment_pages(repo, pr["number"])
                for role in ("review", "fix"):
                    if reservation_status(repo, pr["number"], comments, role) not in {"none", "released"}:
                        blockers.append(f"merged PR #{pr['number']} has an unresolved {role} reservation")
                if peer_verification(repo, pr, comments=comments) is None:
                    _record_evidence_gap(
                        pr["number"],
                        f"merged PR #{pr['number']} lacks retained exact-head independent PASS/release evidence",
                        blockers, warnings,
                    )
                for check in ("verify", "pr-check"):
                    if not _check_success(repo, head, check):
                        _record_evidence_gap(
                            pr["number"],
                            f"merged PR #{pr['number']} lacks retained successful exact-head {check} evidence",
                            blockers, warnings,
                        )
                protected_ok, _, protected_detail = protected_path_review.evaluate(repo, pr, comments=comments)
                if not protected_ok:
                    _record_evidence_gap(
                        pr["number"],
                        f"merged PR #{pr['number']} has a historical protected-path exception: {protected_detail}",
                        blockers, warnings,
                    )

    for pr in closed_unmerged:
        linked = linked_issue_numbers(pr.get("body") or "")
        if len(linked) == 1 and merged_deliveries.get(linked[0]):
            warnings.append(f"closed unmerged PR #{pr['number']} was superseded by merged delivery for issue #{linked[0]}")
        else:
            blockers.append(f"closed but unmerged stage PR #{pr['number']} lacks a canonical merged delivery")
        if github_api.labels(pr) & CLAIM_LABELS:
            blockers.append(f"closed PR #{pr['number']} retains an active ClaimBot label")

    for issue in issues:
        names = github_api.labels(issue)
        if names & META_LABELS:
            continue
        if goal_label not in names:
            blockers.append(f"stage issue #{issue['number']} lacks matching goal label {goal_label}")
        if names & CLAIM_LABELS:
            blockers.append(f"active ClaimBot reservation on issue #{issue['number']}")
        if issue.get("state") == "closed":
            comments = github_api.comment_pages(repo, issue["number"])
            if reservation_status(repo, issue["number"], comments, "implement") not in {"none", "released"}:
                blockers.append(f"unresolved implementation reservation on issue #{issue['number']}")
        retired = _is_retired(repo, issue, main_sha)
        if "retired-by-maintainer" in names and not retired:
            blockers.append(f"stage issue #{issue['number']} retirement lacks an exact current-main owner record")
        elif retired:
            continue
        elif issue.get("state") == "open":
            blockers.append(f"open stage issue #{issue['number']}")
        elif issue.get("state") == "closed" and not merged_deliveries.get(issue["number"]):
            blockers.append(f"closed stage issue #{issue['number']} has no merged delivery PR or maintainer retirement")
        if issue.get("state") == "open" and names & BLOCKERS:
            blockers.append(f"blocking label on issue #{issue['number']}: {', '.join(sorted(names & BLOCKERS))}")

    if _main_sha(repo) != main_sha:
        blockers.append("main advanced while stage eligibility was being evaluated; retry against the new exact head")

    return {
        "eligible": not blockers, "blockers": blockers, "warnings": warnings,
        "milestone": milestone, "goal_label": goal_label, "baseline": baseline,
        "main_sha": main_sha, "issues": issues, "prs": prs,
    }


def _stage_review_number(body: str) -> int | None:
    start, end = marker_pair("stage-review")
    if body.count(start) != 1 or body.count(end) != 1 or body.index(start) >= body.index(end):
        raise ValueError("Roadmap stage-review marker is missing or ambiguous")
    region = body[body.index(start) + len(start):body.index(end)]
    match = re.search(r"(?m)^\*\*Human Stage Review Issue:\*\*\s*#(\d+)(?:\s+\(Audit State: [a-z-]+\))?\s*$", region)
    return int(match.group(1)) if match else None


def _gate(body: str) -> str:
    start, end = marker_pair("gate")
    if body.count(start) != 1 or body.count(end) != 1 or body.index(start) >= body.index(end):
        raise ValueError("Roadmap gate marker is missing or ambiguous")
    region = body[body.index(start) + len(start):body.index(end)]
    match = re.fullmatch(r"\s*\*\*Stage Gate:\*\*\s*" + TICK +
                         r"(active|awaiting-human-review|approved-for-next-stage)" + TICK + r"\s*", region)
    if not match:
        raise ValueError("Roadmap gate marker does not contain a valid stage gate")
    return match.group(1)


def _set_roadmap_fields(repo: str, roadmap: dict[str, Any], *, gate: str | None = None,
                        review_number: int | None = None) -> None:
    fresh = github_api.api(repo, f"issues/{roadmap['number']}")
    body = fresh.get("body") or ""
    previous = roadmap.get("body") or ""
    if (_gate(body) != _gate(previous) or _stage_review_number(body) != _stage_review_number(previous)
            or stage_identity(body) != stage_identity(previous)
            or milestone_number(fresh) != milestone_number(roadmap)
            or _baseline_sha(body) != _baseline_sha(previous)):
        raise ValueError("Roadmap identity, milestone, baseline, gate or Stage Review link changed during reconciliation")
    updated = body
    if gate is not None:
        if gate not in {"active", "awaiting-human-review", "approved-for-next-stage"}:
            raise ValueError("Refusing unknown Stage Gate value")
        updated = replace_region(updated, "gate", f"**Stage Gate:** {TICK}{gate}{TICK}")
    if review_number is not None:
        updated = replace_region(updated, "stage-review", f"**Human Stage Review Issue:** #{review_number}")
    if updated == body:
        return
    path = _write_temp(updated, "zen2top-roadmap-gate.md")
    github_api.gh("issue", "edit", str(roadmap["number"]), "-R", repo, "--body-file", path)


def _write_temp(body: str, filename: str) -> str:
    import tempfile
    path = Path(tempfile.gettempdir()) / filename
    path.write_text(body, encoding="utf-8", newline="")
    return str(path)


def _review_fields(body: str) -> tuple[str | None, str | None, str | None]:
    if body.count(REVIEW_META_START) == 1 and body.count(REVIEW_META_END) == 1:
        if body.index(REVIEW_META_START) >= body.index(REVIEW_META_END):
            raise ValueError("Stage Review automation metadata markers are reversed")
        region = body[body.index(REVIEW_META_START) + len(REVIEW_META_START):body.index(REVIEW_META_END)]
        state = re.findall(r"(?im)^\*\*Audit State:\*\*\s*" + TICK + r"?([a-z-]+)" + TICK + r"?\s*$", region)
        audited = re.findall(r"(?im)^\*\*Audited Main SHA:\*\*\s*(.+?)\s*$", region)
        audit_range = re.findall(r"(?im)^\*\*Audit Range:\*\*\s*" + TICK + r"?([0-9a-f]{40}\.\.[0-9a-f]{40})" + TICK + r"?\s*$", region)
        if len(state) != 1 or len(audited) != 1 or len(audit_range) != 1:
            raise ValueError("Stage Review automation metadata must contain one state, audited SHA and range")
        audited_sha = re.fullmatch(TICK + r"?([0-9a-f]{40})" + TICK + r"?", audited[0])
        audited_value = audited_sha[1] if audited_sha else None
        return state[0], audited_value, audit_range[0]

    # Read the legacy Stage Review #27 format without rewriting its historical prose.
    state = re.search(r"(?im)^Audit State:\s*`?([a-z-]+)`?\s*$", body)
    audited = re.search(r"(?im)^-\s*Audited\s+`?main`?\s+`([0-9a-f]{40})`\s*$", body)
    baseline = re.search(r"(?im)^-\s*Baseline\s+`([0-9a-f]{40})`\s*$", body)
    audit_range = f"{baseline[1]}..{audited[1]}" if baseline and audited else None
    return (state.group(1) if state else None, audited.group(1) if audited else None, audit_range)


def _ensure_review_metadata(repo: str, review: dict[str, Any], baseline: str, main_sha: str) -> dict[str, Any]:
    body = review.get("body") or ""
    if body.count(REVIEW_META_START) not in {0, 1} or body.count(REVIEW_META_END) not in {0, 1}:
        raise ValueError("Stage Review has duplicate automation metadata markers")
    if body.count(REVIEW_META_START) != body.count(REVIEW_META_END):
        raise ValueError("Stage Review has partial automation metadata markers")
    if body.count(REVIEW_META_START) == 0:
        state, audited, audit_range = _review_fields(body)
        state = state or "awaiting-audit"
        audit_range = audit_range or f"{baseline}..{main_sha}"
        audited_value = TICK + audited + TICK if audited else "not yet audited"
        metadata = (
            f"{REVIEW_META_START}\n**Audit State:** {TICK}{state}{TICK}\n"
            f"**Audited Main SHA:** {audited_value}\n**Audit Range:** {TICK}{audit_range}{TICK}\n"
            f"{REVIEW_META_END}"
        )
        body = _append_block(body, metadata)
    else:
        state, audited, audit_range = _review_fields(body)
        if state not in {"awaiting-audit", "awaiting-approval", "invalidated", "approved"}:
            raise ValueError("Stage Review automation metadata has an unknown Audit State")
        if not audit_range or (state in {"awaiting-approval", "approved"} and audited is None):
            raise ValueError("Stage Review automation metadata has an incomplete audited SHA/range")
    if body.count(REVIEW_CHECKLIST_START) == 0 and body.count(REVIEW_CHECKLIST_END) == 0:
        checklist = _audit_checklist()
        body = _append_block(body, checklist)
    elif body.count(REVIEW_CHECKLIST_START) != 1 or body.count(REVIEW_CHECKLIST_END) != 1:
        raise ValueError("Stage Review has partial or duplicate human checklist markers")
    present = [body.count("## " + heading) for heading in AUDIT_HEADINGS]
    if not any(present):
        body = _append_block(
            body,
            "## Current audit findings and dispositions\nNot yet recorded.\n\n"
            "## Current historical exception dispositions\nNot yet reconciled.\n\n"
            "## Performance and release dispositions\nNot yet recorded.",
        )
    elif any(count != 1 for count in present):
        raise ValueError("Stage Review current audit disposition sections are partial or duplicated")
    if body != (review.get("body") or ""):
        fresh = github_api.api(repo, f"issues/{review['number']}")
        if (fresh.get("body") or "") != (review.get("body") or ""):
            raise ValueError("Stage Review changed while initializing automation metadata")
        path = _write_temp(body, "zen2top-stage-review.md")
        github_api.gh("issue", "edit", str(review["number"]), "-R", repo, "--body-file", path)
        review = {**review, "body": body}
    return review


def _audit_checklist() -> str:
    return (f"{REVIEW_CHECKLIST_START}\n### Current whole-stage audit checklist\n" +
            "\n".join(f"- [ ] {requirement}" for requirement in AUDIT_REQUIREMENTS) +
            f"\n{REVIEW_CHECKLIST_END}")


def _audit_checklist_complete(body: str) -> bool:
    if body.count(REVIEW_CHECKLIST_START) != 1 or body.count(REVIEW_CHECKLIST_END) != 1:
        return False
    region = body[body.index(REVIEW_CHECKLIST_START) + len(REVIEW_CHECKLIST_START):body.index(REVIEW_CHECKLIST_END)]
    checks = re.findall(r"(?m)^[ \t]*-[ \t]*\[([ xX])\][ \t]+([^\r\n]+)", region)
    return (len(checks) == len(AUDIT_REQUIREMENTS)
            and all(value.lower() == "x" for value, _ in checks)
            and {text.strip() for _, text in checks} == set(AUDIT_REQUIREMENTS))


def _substantive_disposition(content: str) -> bool:
    # Explicit findings such as "No unresolved findings." are valid. Template
    # placeholders, bare assertions and automation markers are not evidence.
    content = re.sub(r"<!--.*?-->", "", content, flags=re.DOTALL).strip()
    if not content:
        return False
    placeholder = re.compile(
        r"(?i)(?:<[^>]+>|\b(?:not yet (?:recorded|reconciled|reviewed)|"
        r"to be (?:determined|completed|recorded|reviewed)|tbd|todo|placeholder|pending review)\b)"
    )
    if placeholder.search(content):
        return False
    return any(len(re.findall(r"[A-Za-z0-9]+", line)) >= 3
               for line in content.splitlines())


def _audit_sections_complete(body: str) -> bool:
    # The final section may be followed by appended automation metadata and
    # checklist blocks, which must not count as human-authored dispositions.
    for start, end in ((REVIEW_META_START, REVIEW_META_END), (REVIEW_CHECKLIST_START, REVIEW_CHECKLIST_END)):
        if body.count(start) != body.count(end) or body.count(start) > 1:
            return False
        if body.count(start) == body.count(end) == 1:
            left, right = body.index(start), body.index(end)
            if left >= right:
                return False
            body = body[:left] + body[right + len(end):]
    for heading in AUDIT_HEADINGS:
        pattern = re.compile(r"(?m)^## " + re.escape(heading) + r"\s*\n(.*?)(?=^## |\Z)", re.DOTALL)
        matches = list(pattern.finditer(body))
        if len(matches) != 1:
            return False
        content = matches[0].group(1).strip()
        if not _substantive_disposition(content):
            return False
    return True


def _historical_dispositions_complete(body: str, warnings: list[str]) -> bool:
    section = re.search(r"(?ms)^## Current historical exception dispositions[^\S\n]*\n(.*?)(?=^## |\Z)", body)
    if not section:
        return False
    for warning in warnings:
        # A checked, exact warning followed by an explicit human disposition
        # prevents a generic historical-exceptions checkbox from waiving it.
        prefix = f"- [x] {warning} — "
        matches = [line[len(prefix):] for line in section[1].splitlines() if line.startswith(prefix)]
        if len(matches) != 1 or not _substantive_disposition(matches[0]):
            return False
    return True


def _append_block(body: str, block: str) -> str:
    separator = "" if not body or body.endswith("\n") else "\n"
    if body and not body.endswith("\n\n"):
        separator += "\n"
    return body + separator + block + "\n"


def _set_review_state(repo: str, review: dict[str, Any], state: str) -> dict[str, Any]:
    if state not in {"awaiting-audit", "awaiting-approval", "invalidated", "approved"}:
        raise ValueError(f"Refusing unknown Stage Review audit state {state!r}")
    body = review.get("body") or ""
    if body.count(REVIEW_META_START) != 1 or body.count(REVIEW_META_END) != 1:
        raise ValueError("Stage Review automation metadata must be initialized before changing audit state")
    region_start = body.index(REVIEW_META_START) + len(REVIEW_META_START)
    region_end = body.index(REVIEW_META_END)
    region = body[region_start:region_end]
    pattern = re.compile(r"(?im)^\*\*Audit State:\*\*[ \t]*" + TICK + r"?[a-z-]+" + TICK + r"?[ \t]*$")
    matches = list(pattern.finditer(region))
    if len(matches) != 1:
        raise ValueError("Stage Review must contain exactly one Audit State field")
    updated_region = region[:matches[0].start()] + f"**Audit State:** {TICK}{state}{TICK}" + region[matches[0].end():]
    updated = body[:region_start] + updated_region + body[region_end:]
    if updated != body:
        fresh = github_api.api(repo, f"issues/{review['number']}")
        if (fresh.get("body") or "") != body:
            raise ValueError("Stage Review changed while updating audit state")
        path = _write_temp(updated, "zen2top-stage-review.md")
        github_api.gh("issue", "edit", str(review["number"]), "-R", repo, "--body-file", path)
        review = {**review, "body": updated}
    return review


def _review_issue(repo: str, roadmap: dict[str, Any], eligibility: dict[str, Any]) -> dict[str, Any] | None:
    number = _stage_review_number(roadmap.get("body") or "")
    if number is not None:
        review = github_api.api(repo, f"issues/{number}")
        if review.get("state") != "open":
            raise ValueError("Roadmap points to a closed Stage Review issue")
        if "stage-gate" not in github_api.labels(review):
            raise ValueError("Roadmap links an issue that is not a Stage Review")
        current = milestone_number(review)
        if current is not None and current != eligibility["milestone"]["number"]:
            raise ValueError("Stage Review belongs to another milestone")
        if current is None:
            github_api.gh("issue", "edit", str(number), "-R", repo, "--milestone", eligibility["milestone"]["title"])
            review = github_api.api(repo, f"issues/{number}")
        return review
    stage = stage_identity(roadmap.get("body") or "")[0]
    title = f"[Stage Review] {stage} at {eligibility['main_sha'][:7]}"
    candidates = [item for item in github_api.pages(repo, "issues?state=open&per_page=100")
                  if "pull_request" not in item and "stage-gate" in github_api.labels(item)
                  and (milestone_number(item) == eligibility["milestone"]["number"] or
                       (milestone_number(item) is None and item.get("title") == title))]
    if len(candidates) > 1:
        raise ValueError("Multiple open Stage Review issues exist for the active milestone")
    if not candidates:
        return None
    review = candidates[0]
    if milestone_number(review) is None:
        github_api.gh("issue", "edit", str(review["number"]), "-R", repo, "--milestone", eligibility["milestone"]["title"])
        review = github_api.api(repo, f"issues/{review['number']}")
    return review


def _ensure_label(repo: str, name: str, color: str, description: str) -> None:
    labels = github_api.pages(repo, "labels?per_page=100")
    if any(item.get("name") == name for item in labels):
        return
    github_api.gh("label", "create", name, "-R", repo, "--color", color, "--description", description)


def _post_once(repo: str, issue_number: int, marker: str, body: str) -> None:
    comments = github_api.comment_pages(repo, issue_number)
    if any(auto_merge.trusted_bot(comment) and marker in (comment.get("body") or "") for comment in comments):
        return
    github_api.api(repo, f"issues/{issue_number}/comments", method="POST", fields={"body": body})


def _audit_digest(body: str) -> str:
    # The state is the only audit field automation changes at approval.
    start = body.index(REVIEW_META_START) + len(REVIEW_META_START)
    end = body.index(REVIEW_META_END)
    normalized = re.sub(r"(?m)^\*\*Audit State:\*\*[^\r\n]*",
                        "**Audit State:** awaiting-approval", body[start:end])
    return hashlib.sha256((body[:start] + normalized + body[end:]).encode()).hexdigest()


def _live_owner_command(repo: str, number: int, pattern: re.Pattern, *, command_id: int | None = None,
                        comments: list[dict[str, Any]] | None = None):
    comments = comments if comments is not None else github_api.comment_pages(repo, number)
    matches = [(comment, pattern.fullmatch((comment.get("body") or "").strip()))
               for comment in comments if auto_merge.owner_command(repo, comment)]
    matches = [pair for pair in matches if pair[1] is not None]
    if not matches:
        return None
    latest = max(matches, key=lambda pair: auto_merge.comment_order(pair[0]))
    if command_id is not None and latest[0]["id"] != command_id:
        return None
    return latest


def _same_owner_command(current, expected) -> bool:
    """Require the original immutable owner comment, not merely a matching token or ID."""
    if current is None or expected is None:
        return False
    current_comment, current_match = current
    expected_comment, expected_match = expected
    current_user = (current_comment.get("user") or {}).get("login")
    expected_user = (expected_comment.get("user") or {}).get("login")
    return (
        current_comment.get("id") == expected_comment.get("id")
        and isinstance(current_user, str) and isinstance(expected_user, str)
        and current_user.lower() == expected_user.lower()
        and current_comment.get("body") == expected_comment.get("body")
        and current_comment.get("author_association") == expected_comment.get("author_association") == "OWNER"
        and current_comment.get("created_at") == expected_comment.get("created_at")
        and current_comment.get("updated_at") == expected_comment.get("updated_at")
        and current_comment.get("created_at") == current_comment.get("updated_at")
        and current_match.group(0) == expected_match.group(0)
    )


def _audit_generation(comments: list[dict[str, Any]]) -> tuple[int, dict[str, Any] | None]:
    """Return latest invalidation ID and latest trusted readiness in that generation."""
    invalidations = [c for c in comments if auto_merge.trusted_bot(c)
                     and INVALIDATION.search(c.get("body") or "")]
    invalidation = max(invalidations, key=auto_merge.comment_order, default=None)
    generation = invalidation["id"] if invalidation else 0
    ready = [c for c in comments if auto_merge.trusted_bot(c)
             and "<!-- stage-audit-ready:" in (c.get("body") or "")
             and (invalidation is None or auto_merge.comment_order(c) > auto_merge.comment_order(invalidation))]
    latest = max(ready, key=auto_merge.comment_order, default=None)
    if latest is not None:
        markers = AUDIT_READY.findall(latest.get("body") or "")
        if len(markers) != 1 or int(markers[0][2]) != generation:
            latest = None
    return generation, latest


def _invalidate_audit(repo: str, review: dict[str, Any], sha: str, reason: str,
                      *, change_state: bool = True) -> dict[str, Any]:
    comments = github_api.comment_pages(repo, review["number"])
    generation, ready = _audit_generation(comments)
    # Post the new invalidation before changing state. A failed state write
    # cannot leave the old approval usable, and retries do not duplicate it.
    if ready is not None or generation == 0:
        previous = ready["id"] if ready is not None else generation
        marker = f"<!-- stage-audit-invalidated:{sha} after={previous} -->"
        _post_once(repo, review["number"], marker, f"{reason}\n\n{marker}")
    if change_state:
        review = _set_review_state(repo, review, "invalidated")
    return review


def _ready_for_command(comments: list[dict[str, Any]], sha: str, digest: str,
                       command: dict[str, Any]) -> int | None:
    generation, ready = _audit_generation(comments)
    if ready is None or auto_merge.comment_order(ready) >= auto_merge.comment_order(command):
        return None
    if AUDIT_READY.findall(ready.get("body") or "") != [(sha, digest, str(generation))]:
        return None
    return generation


def _stage_approval_recorded(
    repo: str,
    issue_number: int,
    sha: str,
    review_body: str | None = None,
    *,
    command_id: int | None = None,
) -> bool:
    if review_body is None:
        review_body = github_api.api(repo, f"issues/{issue_number}").get("body") or ""
    digest = _audit_digest(review_body)
    comments = github_api.comment_pages(repo, issue_number)
    command = _live_owner_command(repo, issue_number, APPROVE_COMMAND, command_id=command_id)
    if command is None or command[1][1] != sha:
        return False
    c = command[0]
    generation = _ready_for_command(comments, sha, digest, c)
    if generation is None:
        return False
    return any(auto_merge.trusted_bot(comment) and
               STAGE_APPROVAL.findall(comment.get("body") or "") ==
               [(sha, str(c["id"]), digest, str(generation))]
               and auto_merge.comment_order(comment) > auto_merge.comment_order(c)
               for comment in comments)


def _audit_ready_before_command(repo: str, number: int, sha: str, digest: str, command: dict[str, Any]) -> bool:
    return _ready_for_command(github_api.comment_pages(repo, number), sha, digest, command) is not None


def refresh_stage(repo: str) -> dict[str, Any]:
    roadmap = active_roadmap(repo)
    eligibility = evaluate_stage(repo, roadmap)
    review = _review_issue(repo, roadmap, eligibility)
    gate = _gate(roadmap.get("body") or "")
    if review:
        review = _ensure_review_metadata(repo, review, eligibility["baseline"], eligibility["main_sha"])
    audit_state, audited_sha, audit_range = _review_fields(review.get("body") or "") if review else (None, None, None)
    if not eligibility["eligible"]:
        if review:
            review = _invalidate_audit(repo, review, eligibility["main_sha"],
                                       "Stage audit invalidated: current stage prerequisites changed.")
        if gate in {"awaiting-human-review", "approved-for-next-stage"}:
            _set_roadmap_fields(repo, roadmap, gate="active")
        print("stage-gate: not eligible: " + "; ".join(eligibility["blockers"]))
        return eligibility

    if review is not None and _stage_review_number(roadmap.get("body") or "") is None:
        _set_roadmap_fields(repo, roadmap, review_number=review["number"])
        roadmap = active_roadmap(repo)
    if review is None:
        stage, goal_label = stage_identity(roadmap.get("body") or "")
        _ensure_label(repo, "stage-gate", "5319e7", "Non-claimable whole-stage review issue")
        _ensure_label(repo, "not claimable", "d4c5f9", "Meta/tracker/blocked issue; Workers must ignore")
        baseline = eligibility["baseline"]
        main_sha = eligibility["main_sha"]
        body = (
            f"## Stage identity\n\nStage: {TICK}{stage}{TICK}\nGoal: {TICK}{goal_label}{TICK}\n"
            f"Baseline SHA: {TICK}{baseline}{TICK}\nFinal Main SHA: {TICK}{main_sha}{TICK}\n"
            f"Audit Range: {TICK}{baseline}..{main_sha}{TICK}\n\n"
            f"{REVIEW_META_START}\n**Audit State:** {TICK}awaiting-audit{TICK}\n"
            "**Audited Main SHA:** not yet audited\n"
            f"**Audit Range:** {TICK}{baseline}..{main_sha}{TICK}\n{REVIEW_META_END}\n\n"
            "## Machine eligibility\n\nAll milestone work is closed/merged, the baseline is an ancestor of main, "
            "and the latest aggregate main verify check passed. This is eligibility to begin the substantive "
            "human whole-stage review, not approval or stage promotion.\n\n"
            "## Historical evidence requiring audit disposition\n\n"
            + ("\n".join(f"- {warning}" for warning in eligibility["warnings"])
               if eligibility["warnings"] else "- No machine-detected historical evidence exceptions.") + "\n\n"
            + _audit_checklist() + "\n\n"
            "## Current audit findings and dispositions\nNot yet recorded.\n\n"
            "## Current historical exception dispositions\nNot yet reconciled.\n\n"
            "## Performance and release dispositions\nNot yet recorded.\n\n"
            "## Approval instructions\n\n"
            "- [ ] Record the exact audited main SHA and range; any later main change invalidates this review\n\n"
            "Only the repository owner may issue /approve-stage <final-main-sha> after the audit is complete. "
            "This issue never authorizes merges or activates a milestone."
        )
        created = github_api.gh("issue", "create", "-R", repo, "--title", f"[Stage Review] {stage} at {main_sha[:7]}",
                                "--body", body, "--label", "stage-gate,not claimable")
        match = re.search(r"/issues/(\d+)", created)
        if not match:
            raise ValueError("Could not identify the created Stage Review issue")
        review_number = int(match.group(1))
        github_api.gh("issue", "edit", str(review_number), "-R", repo, "--milestone", eligibility["milestone"]["title"])
        _set_roadmap_fields(repo, roadmap, review_number=review_number)
        review = github_api.api(repo, f"issues/{review_number}")

    review_body = review.get("body") or ""
    audit_state, audited_sha, audit_range = _review_fields(review_body)
    expected_range = f"{eligibility['baseline']}..{eligibility['main_sha']}"
    audit_matches = audited_sha == eligibility["main_sha"] and audit_range == expected_range
    checklist_complete = _audit_checklist_complete(review_body)
    audit_content_complete = (_audit_sections_complete(review_body) and
                              _historical_dispositions_complete(review_body, eligibility["warnings"]))
    audit_complete = audit_matches and checklist_complete and audit_content_complete
    approval_recorded = (
        _stage_approval_recorded(repo, review["number"], eligibility["main_sha"], review_body)
        if audit_state == "approved" and audited_sha == eligibility["main_sha"] else False
    )
    if audit_state in {"awaiting-approval", "approved"} and not audit_complete:
        review = _invalidate_audit(repo, review, eligibility["main_sha"],
                                  "Stage audit invalidated: audited SHA/range or human audit evidence changed.")
        if gate != "active":
            _set_roadmap_fields(repo, roadmap, gate="active")
        audit_state = "invalidated"
    elif audit_state == "approved" and not approval_recorded:
        review = _invalidate_audit(repo, review, eligibility["main_sha"],
                                  "Stage approval invalidated: current owner command and receipt do not match.")
        if gate != "active":
            _set_roadmap_fields(repo, roadmap, gate="active")
        audit_state = "invalidated"
    elif audit_state == "awaiting-approval" and audit_complete:
        if gate != "awaiting-human-review":
            _set_roadmap_fields(repo, roadmap, gate="awaiting-human-review")
        digest = _audit_digest(review_body)
        generation, previous_ready = _audit_generation(github_api.comment_pages(repo, review["number"]))
        if previous_ready is not None and AUDIT_READY.findall(previous_ready.get("body") or "") != [
                (eligibility["main_sha"], digest, str(generation))]:
            _invalidate_audit(repo, review, eligibility["main_sha"],
                              "Stage audit contents changed; previous owner commands are no longer valid.",
                              change_state=False)
            generation, _ = _audit_generation(github_api.comment_pages(repo, review["number"]))
        ready_marker = f"<!-- stage-audit-ready: sha={eligibility['main_sha']} audit={digest} generation={generation} -->"
        _post_once(repo, review["number"], ready_marker,
                   f"Exact audited Stage Review is ready for the owner command "
                   f"/approve-stage {eligibility['main_sha']}.\n\n{ready_marker}")
    elif audit_state == "approved" and approval_recorded:
        if gate != "approved-for-next-stage":
            _set_roadmap_fields(repo, roadmap, gate="approved-for-next-stage")
    else:
        _invalidate_audit(repo, review, eligibility["main_sha"],
                          "Stage audit is not awaiting approval; previous readiness is invalid.",
                          change_state=False)
        if gate in {"awaiting-human-review", "approved-for-next-stage"}:
            _set_roadmap_fields(repo, roadmap, gate="active")

    warning_text = "\n".join(f"- [ ] {warning} — <human disposition>" for warning in eligibility["warnings"])
    warning_digest = hashlib.sha256(warning_text.encode()).hexdigest()
    marker = f"<!-- stage-machine-eligibility:{eligibility['main_sha']} warnings={warning_digest} -->"
    _post_once(
        repo, review["number"], marker,
        f"Machine eligibility rechecked: PASS for {TICK}{eligibility['main_sha']}{TICK} over "
        f"{TICK}{expected_range}{TICK}. This does not complete the substantive audit or approve the stage.\n\n"
        "Copy each current historical exception below into the review's historical disposition section, "
        "add its specific human disposition, and check it only when resolved.\n\n"
        f"{warning_text or 'No machine-detected historical exceptions.'}\n\n{marker}",
    )
    print(f"stage-gate: machine eligibility PASS at {eligibility['main_sha']}; "
          f"audit state={audit_state}; checklist complete={checklist_complete}; "
          f"audit content complete={audit_content_complete}")
    return eligibility


def _candidate_manifest(body: str) -> tuple[str, str, str, int, dict[int, str]]:
    start = "<!-- zen2top-integration-candidate:start -->"
    end = "<!-- zen2top-integration-candidate:end -->"
    if body.count(start) != 1 or body.count(end) != 1 or body.index(start) >= body.index(end):
        raise ValueError("Roadmap must contain one bounded integration-candidate manifest")
    region = body[body.index(start) + len(start):body.index(end)]
    sha = CANDIDATE_SHA_RE.findall(region)
    base = CANDIDATE_BASE_RE.findall(region)
    branch = CANDIDATE_BRANCH_RE.findall(region)
    run = CANDIDATE_RUN_RE.findall(region)
    if len(sha) != 1 or len(base) != 1 or len(branch) != 1 or len(run) != 1:
        raise ValueError("Candidate manifest must declare one exact SHA, base SHA, branch and hosted workflow run")
    if not re.fullmatch(r"candidate/[A-Za-z0-9._/-]+", branch[0]):
        raise ValueError("Integration Candidate Branch is not a candidate/* ref")
    pairs = [(int(number), head) for number, head in CANDIDATE_PR_RE.findall(region)]
    manifest = dict(pairs)
    if not manifest or len(manifest) != len(pairs):
        raise ValueError("Roadmap has no exact PR/head manifest")
    patterns = (CANDIDATE_SHA_RE, CANDIDATE_BASE_RE, CANDIDATE_BRANCH_RE, CANDIDATE_RUN_RE, CANDIDATE_PR_RE)
    if any(line.strip() and not any(pattern.fullmatch(line) for pattern in patterns)
           for line in region.splitlines()):
        raise ValueError("Integration candidate manifest contains an unrecognized or malformed line")
    return sha[0], base[0], branch[0], int(run[0]), manifest


def _candidate_run_passes(repo: str, run_id: int, candidate: str, branch: str) -> bool:
    run, workflow = github_api.workflow_run(repo, run_id)
    return bool(
        run and run.get("id") == run_id and run.get("status") == "completed" and
        run.get("conclusion") == "success" and run.get("head_sha") == candidate and
        run.get("head_branch") == branch and run.get("event") == "workflow_dispatch" and
        (run.get("repository") or {}).get("full_name", "").lower() == repo.lower() and
        (run.get("head_repository") or {}).get("full_name", "").lower() == repo.lower() and
        run.get("name") == "checks" and workflow.get("name") == "checks" and
        workflow.get("path") == ".github/workflows/ci.yml" and workflow.get("state") == "active"
    )


def _validate_batch_pr(repo: str, pr: dict[str, Any], manifest_head: str, candidate: str,
                       base_sha: str, milestone_id: int, goal_label: str) -> str:
    if pr.get("state") != "open":
        raise ValueError(f"PR #{pr['number']} is not open")
    passed, detail = auto_merge._validate_pr(
        repo, pr, manifest_head, {"candidate": candidate}, base_sha, [], {"number": milestone_id}, goal_label,
    )
    if not passed:
        raise ValueError(detail)
    return detail


def authorize_batch(repo: str, roadmap: dict[str, Any], candidate_arg: str,
                    command_id: int | None = None) -> None:
    body = roadmap.get("body") or ""
    if _gate(body) != "active":
        raise ValueError("Batch authorization is allowed only while the stage gate is active")
    candidate, base_sha, branch, candidate_run, manifest = _candidate_manifest(body)
    if candidate != candidate_arg:
        raise ValueError("Command candidate SHA does not match the Roadmap's exact candidate")
    command = auto_merge.current_batch_command(repo, github_api.comment_pages(repo, roadmap["number"]), candidate)
    if command is None or (command_id is not None and command["id"] != command_id):
        raise ValueError("No current original owner command authorizes this candidate; it may be revoked or superseded")
    command_id = command["id"]
    if goals_stage_identity() != stage_identity(body):
        raise ValueError("Active Roadmap stage identity does not match GOALS.md")
    if _git("check-ref-format", "--branch", branch, check=False).returncode != 0:
        raise ValueError("Integration Candidate Branch is not a valid Git branch name")
    if _main_sha(repo) != base_sha:
        raise ValueError("Candidate base SHA is no longer current main; rebuild integration candidate")
    if not _candidate_run_passes(repo, candidate_run, candidate, branch):
        raise ValueError("Candidate hosted workflow_dispatch run is not successful for the exact candidate SHA")
    fetched = _git("fetch", "--no-tags", "origin", branch, check=False)
    if fetched.returncode != 0 or _git("rev-parse", "FETCH_HEAD", check=False).stdout.strip() != candidate:
        raise ValueError("Candidate branch is missing or does not resolve to the declared SHA")
    if not _is_ancestor(base_sha, candidate):
        raise ValueError("Integration candidate does not descend from its declared base SHA")
    if not auto_merge.candidate_tree_matches(candidate, base_sha, manifest):
        raise ValueError("Candidate tree or trusted workflow differs from the exact declared PR manifest")

    milestone, issues, prs = _stage_items(repo, roadmap)
    all_issues = github_api.pages(repo, "issues?state=all&per_page=100")
    all_prs = auto_merge.fetch_prs(repo)
    validate_stage_membership(repo, milestone, stage_identity(body)[1], all_issues, all_prs)
    open_prs = {pr["number"]: pr for pr in all_prs
                if pr.get("state") == "open" and milestone_number(pr) == milestone["number"]}
    if not set(manifest) <= set(open_prs):
        extra = sorted(set(manifest) - set(open_prs))
        raise ValueError(f"Candidate manifest contains PRs outside the open active stage: {extra}")
    issue_to_prs: dict[int, list[int]] = {}
    details = []
    for number in sorted(manifest):
        pr = open_prs[number]
        details.append(_validate_batch_pr(
            repo, pr, manifest[number], candidate, base_sha, milestone["number"],
            stage_identity(body)[1],
        ))
        closing = closing_issue_numbers(pr.get("body") or "")
        if closing:
            issue_number = closing[0]
            if issue_number in issue_to_prs:
                raise ValueError(f"Multiple candidate PRs claim to close stage issue #{issue_number}")
            issue_to_prs[issue_number] = [number]

    # Recheck both the base and candidate ref after the live PR/issue evidence
    # has been fetched; an authorization must not race a main push or branch move.
    if _main_sha(repo) != base_sha:
        raise ValueError("Main advanced while validating the candidate; rebuild against the new exact head")
    fetched = _git("fetch", "--no-tags", "origin", branch, check=False)
    if fetched.returncode != 0 or _git("rev-parse", "FETCH_HEAD", check=False).stdout.strip() != candidate:
        raise ValueError("Candidate branch changed while validating the batch")

    canonical = "\n".join(f"{number}:{manifest[number]}" for number in sorted(manifest))
    digest = hashlib.sha256(canonical.encode()).hexdigest()
    marker = (f"<!-- zen2top-stage-batch: candidate={candidate} base={base_sha} branch={branch} "
              f"run={candidate_run} manifest={digest} command={command_id} -->")
    comments = github_api.comment_pages(repo, roadmap["number"])
    current = auto_merge.current_batch_command(repo, comments, candidate)
    if current is None or current["id"] != command_id:
        raise ValueError("Owner command changed, was superseded or revoked during candidate validation")
    fresh_roadmap = active_roadmap(repo)
    if (fresh_roadmap["number"] != roadmap["number"] or _gate(fresh_roadmap.get("body") or "") != "active"
            or _candidate_manifest(fresh_roadmap.get("body") or "") != (candidate, base_sha, branch, candidate_run, manifest)):
        raise ValueError("Roadmap candidate changed during validation")
    existing = [comment for comment in comments
                if auto_merge.trusted_bot(comment) and marker in (comment.get("body") or "")]
    if existing:
        print("stage-gate: this exact batch authorization is already recorded; reconciling its labels")
    else:
        report = (
            f"Maintainer batch authorization validated for candidate {TICK}{candidate}{TICK} based on {TICK}{base_sha}{TICK}; "
            f"hosted candidate run #{candidate_run} passed.\n\n"
            + "\n".join(f"PR #{number} {TICK}{manifest[number]}{TICK}" for number in sorted(manifest))
            + "\n\n" + "\n".join(details) + "\n\n" + marker
        )
        github_api.api(repo, f"issues/{roadmap['number']}/comments", method="POST", fields={"body": report})
    _ensure_label(repo, "stage-batch-authorized", "0e8a16", "Exact PR head included in owner-authorized stage candidate")
    for number in sorted(manifest):
        github_api.gh("pr", "edit", str(number), "-R", repo, "--add-label", "stage-batch-authorized")
    print(f"stage-gate: authorized {len(manifest)} exact PR heads; Native Auto-Merge checks will revalidate each")


def _ensure_label(repo: str, name: str, color: str, description: str) -> None:
    labels = github_api.pages(repo, "labels?per_page=100")
    if any(item.get("name") == name for item in labels):
        return
    github_api.gh("label", "create", name, "-R", repo, "--color", color, "--description", description)


def _prepare_next_milestone_proposal(repo: str, approved_sha: str) -> int | None:
    goals_path = Path("GOALS.md")
    if not goals_path.is_file():
        raise ValueError("GOALS.md is unavailable; cannot prepare the next milestone proposal")
    goals = goals_path.read_text(encoding="utf-8")
    active = re.search(r"(?im)^## Active Milestone:\s*" + TICK + r"([^\x60]+)" + TICK, goals)
    planned = re.search(r"(?im)^## Planned Roadmap Milestones.*?\n(.*?)(?=^## |\Z)", goals, re.DOTALL)
    if not active or not planned:
        raise ValueError("GOALS.md active/planned milestone sections are malformed")
    roadmap = active_roadmap(repo)
    stage, goal_label = stage_identity(roadmap.get("body") or "")
    if active.group(1).strip() != stage or goals_stage_identity() != (stage, goal_label):
        raise ValueError("GOALS.md active milestone, active Roadmap and stage goal label disagree")
    next_item = re.search(
        r"(?m)^-\s*\*\*" + TICK + r"(goal:[a-z0-9.-]+)" + TICK + r"\s*—\s*(.+?)\*\*:\s*(.+)$",
        planned.group(1),
    )
    if not next_item:
        return None
    goal, title, description = next_item.groups()
    slug = goal.removeprefix("goal:")
    issue_title = f"[Stage Proposal] {slug}"
    existing = [item for item in github_api.pages(repo, "issues?state=open&per_page=100")
                if "pull_request" not in item and item.get("title") == issue_title]
    if len(existing) > 1:
        raise ValueError("Multiple open next-milestone proposals exist; manual reconciliation required")
    if existing:
        proposal = github_api.api(repo, f"issues/{existing[0]['number']}")
        old_body = proposal.get("body") or ""
        if not {"proposal", "not claimable"} <= github_api.labels(proposal):
            raise ValueError("Existing next-milestone proposal is not marked non-claimable")
        if not re.search(r"(?m)^Next milestone: " + TICK + re.escape(goal) + TICK + r"$", old_body):
            raise ValueError("Existing next-milestone proposal has a conflicting goal identity")
        pattern = re.compile(r"(?m)^Previous stage approved at exact main SHA: " + TICK + r"[0-9a-f]{40}" + TICK + r"$")
        if len(pattern.findall(old_body)) != 1:
            raise ValueError("Existing next-milestone proposal has missing or ambiguous approval provenance")
        updated = pattern.sub(f"Previous stage approved at exact main SHA: {TICK}{approved_sha}{TICK}", old_body)
        if updated != old_body:
            github_api.api(repo, f"issues/{proposal['number']}", method="PATCH", body={"body": updated})
        return proposal["number"]
    _ensure_label(repo, "proposal", "5319e7", "Non-claimable next-stage proposal")
    _ensure_label(repo, "not claimable", "d4c5f9", "Meta/tracker/blocked issue; Workers must ignore")
    body = (
        f"## Proposal identity\n\nNext milestone: {TICK}{goal}{TICK}\nDescription: {description}\n"
        f"Previous stage approved at exact main SHA: {TICK}{approved_sha}{TICK}\n\n"
        "## Planning boundary\n\nThis is a proposal only. It does not create or activate a GitHub milestone, "
        "change GOALS.md, close the previous Roadmap, or authorize implementation.\n\n"
        "## One-time planning prompt\n\n"
        f"Read GOALS.md for {TICK}{goal}{TICK} and the description above. Create the exact minimal set of ready "
        "implementation issues needed for this milestone, with explicit Goal IDs, bounded Touch Scope, "
        "dependencies, measurable acceptance criteria, verification oracles, and anti-goal checks. "
        "Assign the new issues to the proposed milestone and prepare one empty Roadmap issue. "
        "Preserve the previous stage's evidence and human decisions. Stop before activating the milestone "
        "or changing GOALS.md; the maintainer must approve the promotion separately."
    )
    created = github_api.gh("issue", "create", "-R", repo, "--title", issue_title, "--body", body,
                            "--label", "proposal,not claimable")
    match = re.search(r"/issues/(\d+)", created)
    if not match:
        raise ValueError("Next-milestone proposal creation did not return an issue number")
    return int(match.group(1))


def _revalidate_stage_approval_after_proposal(
    repo: str,
    expected_roadmap: dict[str, Any],
    review_number: int,
    sha: str,
    baseline: str,
    audit_range: str,
    digest: str,
    generation: int,
    command_id: int,
    expected_command=None,
) -> tuple[dict[str, Any], dict[str, Any], str]:
    """Re-read every approval input after proposal or review-state writes, before advancing the gate."""
    roadmap = active_roadmap(repo)
    previous_body = expected_roadmap.get("body") or ""
    current_body = roadmap.get("body") or ""
    if (roadmap.get("number") != expected_roadmap.get("number")
            or _stage_review_number(current_body) != review_number
            or stage_identity(current_body) != stage_identity(previous_body)
            or milestone_number(roadmap) != milestone_number(expected_roadmap)
            or _baseline_sha(current_body) != baseline
            or _gate(current_body) not in {"awaiting-human-review", "approved-for-next-stage"}):
        raise ValueError("Roadmap identity, milestone, baseline, gate or Stage Review link changed during approval finalization")

    eligibility = evaluate_stage(repo, roadmap)
    if (not eligibility["eligible"] or eligibility["main_sha"] != sha
            or eligibility["baseline"] != baseline
            or milestone_number(eligibility["milestone"]) != milestone_number(roadmap)):
        raise ValueError(
            "Stage eligibility, milestone, baseline or exact main SHA changed during approval finalization"
            + (": " + "; ".join(eligibility["blockers"]) if eligibility.get("blockers") else "")
        )

    review = github_api.api(repo, f"issues/{review_number}")
    if review.get("state") != "open" or milestone_number(review) != milestone_number(roadmap):
        raise ValueError("Stage Review state or milestone changed during approval finalization")
    body = review.get("body") or ""
    state, audited_sha, current_range = _review_fields(body)
    if (state not in {"awaiting-approval", "approved"} or audited_sha != sha or current_range != audit_range
            or not _audit_checklist_complete(body) or not _audit_sections_complete(body)
            or not _historical_dispositions_complete(body, eligibility["warnings"])
            or _audit_digest(body) != digest):
        raise ValueError("Stage Review audit body or human dispositions changed during approval finalization")

    command = _live_owner_command(repo, review_number, APPROVE_COMMAND, command_id=command_id)
    if (command is None or command[1][1] != sha
            or expected_command is not None and not _same_owner_command(command, expected_command)):
        raise ValueError("Owner approval command changed during approval finalization")
    comments = github_api.comment_pages(repo, review_number)
    if (_ready_for_command(comments, sha, digest, command[0]) != generation
            or not _stage_approval_recorded(repo, review_number, sha, body, command_id=command_id)):
        raise ValueError("Audit generation or approval receipt changed during approval finalization")
    if _main_sha(repo) != sha:
        raise ValueError("Main advanced during final stage-approval revalidation")
    return roadmap, review, state


def approve_stage(repo: str, review: dict[str, Any], sha_arg: str, command_id: int | None = None) -> None:
    roadmap = active_roadmap(repo)
    if _stage_review_number(roadmap.get("body") or "") != review["number"]:
        raise ValueError("This is not the Stage Review linked from the active Roadmap")
    if review.get("state") != "open":
        raise ValueError("Stage Review must remain open until the owner approval command is processed")
    command = _live_owner_command(repo, review["number"], APPROVE_COMMAND, command_id=command_id)
    if command is None or command[1][1] != sha_arg:
        raise ValueError("No current original owner /approve-stage command matches this exact final SHA")
    command_id = command[0]["id"]
    if milestone_number(review) != milestone_number(roadmap):
        raise ValueError("Stage Review is not assigned to the active Roadmap milestone")
    gate = _gate(roadmap.get("body") or "")
    if gate not in {"awaiting-human-review", "approved-for-next-stage"}:
        raise ValueError("Roadmap is not awaiting human stage approval")
    eligibility = evaluate_stage(repo, roadmap)
    if not eligibility["eligible"]:
        raise ValueError("Stage is no longer eligible: " + "; ".join(eligibility["blockers"]))
    if sha_arg != eligibility["main_sha"]:
        raise ValueError("Approval SHA does not equal current final main")
    review = _ensure_review_metadata(repo, review, eligibility["baseline"], eligibility["main_sha"])
    state, audited_sha, audit_range = _review_fields(review.get("body") or "")
    expected_range = f"{eligibility['baseline']}..{eligibility['main_sha']}"
    if state not in {"awaiting-approval", "approved"} or audited_sha != sha_arg or audit_range != expected_range:
        raise ValueError("Stage Review audit is not complete and bound to this exact main SHA/range")
    if not _audit_checklist_complete(review.get("body") or ""):
        raise ValueError("Stage Review human audit checklist is incomplete")
    if not _audit_sections_complete(review.get("body") or ""):
        raise ValueError("Stage Review findings, historical exceptions or performance dispositions are incomplete")
    if not _historical_dispositions_complete(review.get("body") or "", eligibility["warnings"]):
        raise ValueError("Every machine-detected historical exception requires a specific human disposition")
    digest = _audit_digest(review.get("body") or "")
    generation = _ready_for_command(github_api.comment_pages(repo, review["number"]), sha_arg, digest, command[0])
    if generation is None:
        raise ValueError("Owner command predates the exact audit-ready record; repost after the audit is ready")
    marker = f"<!-- stage-approval: {sha_arg} command={command_id} audit={digest} generation={generation} -->"
    if state == "approved" and not _stage_approval_recorded(
            repo, review["number"], sha_arg, review.get("body") or "", command_id=command_id):
        raise ValueError("Stage Review says approved but has no matching approval record")
    # Approval is a privileged state transition. Re-fetch the Roadmap, review,
    # full stage eligibility and main SHA so a new
    # issue, changed audit body, or main push cannot slip through the earlier
    # snapshot.
    fresh_roadmap = active_roadmap(repo)
    if _stage_review_number(fresh_roadmap.get("body") or "") != review["number"]:
        raise ValueError("Active Roadmap changed its Stage Review link during approval")
    fresh_eligibility = evaluate_stage(repo, fresh_roadmap)
    if not fresh_eligibility["eligible"] or fresh_eligibility["main_sha"] != sha_arg:
        raise ValueError("Stage eligibility or exact main SHA changed during approval")
    review = github_api.api(repo, f"issues/{review['number']}")
    if review.get("state") != "open" or milestone_number(review) != milestone_number(fresh_roadmap):
        raise ValueError("Stage Review changed state or milestone during approval")
    fresh_state, fresh_audited_sha, fresh_audit_range = _review_fields(review.get("body") or "")
    if (fresh_state not in {"awaiting-approval", "approved"} or fresh_audited_sha != sha_arg or
            fresh_audit_range != expected_range or not _audit_checklist_complete(review.get("body") or "") or
            not _audit_sections_complete(review.get("body") or "") or
            not _historical_dispositions_complete(review.get("body") or "", fresh_eligibility["warnings"]) or
            _audit_digest(review.get("body") or "") != digest):
        raise ValueError("Stage Review audit evidence changed during approval")
    command = _live_owner_command(repo, review["number"], APPROVE_COMMAND, command_id=command_id)
    if command is None or command[1][1] != sha_arg:
        raise ValueError("Owner command changed during stage approval")
    if _ready_for_command(github_api.comment_pages(repo, review["number"]), sha_arg, digest, command[0]) != generation:
        raise ValueError("Audit generation changed during stage approval")
    if _main_sha(repo) != sha_arg:
        raise ValueError("Main advanced immediately before stage approval was recorded")
    _post_once(
        repo, review["number"], marker,
        f"Repository owner approved the completed stage at exact main SHA {TICK}{sha_arg}{TICK}. "
        "This records the stage decision only; it does not activate the next milestone or edit GOALS.md.\n\n"
        f"{marker}",
    )
    # Create or repair the non-claimable proposal only after the actual owner
    # approval receipt exists. A failed proposal leaves the gate unadvanced,
    # so scheduled recovery can retry without duplicating the approval.
    proposal = _prepare_next_milestone_proposal(repo, sha_arg)
    fresh_roadmap, review, fresh_state = _revalidate_stage_approval_after_proposal(
        repo, fresh_roadmap, review["number"], sha_arg, eligibility["baseline"], expected_range,
        digest, generation, command_id, expected_command=command,
    )
    if fresh_state != "approved":
        review = _set_review_state(repo, review, "approved")
    # The review-state edit is an external mutation. Re-read the owner command,
    # receipt, audit generation/body, Roadmap and stage eligibility after it and
    # immediately before advancing the Roadmap gate.
    fresh_roadmap, review, fresh_state = _revalidate_stage_approval_after_proposal(
        repo, fresh_roadmap, review["number"], sha_arg, eligibility["baseline"], expected_range,
        digest, generation, command_id, expected_command=command,
    )
    if fresh_state != "approved":
        raise ValueError("Stage Review approval state did not persist before advancing the Roadmap gate")
    if _gate(fresh_roadmap.get("body") or "") != "approved-for-next-stage":
        _set_roadmap_fields(repo, fresh_roadmap, gate="approved-for-next-stage")
    if proposal is not None:
        print(f"stage-gate: next-milestone proposal prepared as issue #{proposal}")


def _validate_retirement(repo: str, roadmap: dict[str, Any], number: int, *,
                         issue: dict[str, Any] | None = None,
                         comments: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    milestone = roadmap.get("milestone")
    goal_label = stage_identity(roadmap.get("body") or "")[1]
    issue = issue if issue is not None else github_api.api(repo, f"issues/{number}")
    names = github_api.labels(issue)
    if (_gate(roadmap.get("body") or "") != "active" or not isinstance(milestone, dict)
            or milestone.get("state") != "open" or milestone_number(issue) != milestone["number"]
            or goal_label not in names or names & META_LABELS or issue.get("state") != "open"
            or "pull_request" in issue):
        raise ValueError("Only an open non-meta issue in the active stage milestone can be retired")
    if names & CLAIM_LABELS:
        raise ValueError("Retirement cannot revoke an active ClaimBot reservation")
    comments = comments if comments is not None else github_api.comment_pages(repo, number)
    for role in ("implement", "review", "fix"):
        if reservation_status(repo, number, comments, role) not in {"none", "released"}:
            raise ValueError(f"Retirement cannot abandon a pending, malformed or unreleased ClaimBot {role} reservation")
    if claim_command.linked_open_pr(repo, str(number)) is not None:
        raise ValueError("Retirement cannot abandon a linked open delivery PR")
    return issue


def _retire_item(repo: str, roadmap: dict[str, Any], number: int, sha: str, command_id: int) -> None:
    command = _live_owner_command(repo, number, RETIREMENT_RE, command_id=command_id)
    if command is None or int(command[1][1]) != number or command[1][2] != sha:
        raise ValueError("No current original owner retirement command matches this issue and SHA")
    original_command = command
    issue = github_api.api(repo, f"issues/{number}")
    if issue.get("state") == "closed":
        if ("retired-by-maintainer" in github_api.labels(issue)
                and _retirement_receipt(github_api.comment_pages(repo, number), number, sha, command[0])):
            return  # A completed command must not mutate a closed item on recovery.
        raise ValueError("Closed stage issue has no completed exact retirement receipt")
    if _main_sha(repo) != sha:
        raise ValueError("Retirement command must bind to current main SHA")
    _validate_retirement(repo, roadmap, number)
    _ensure_label(repo, "retired-by-maintainer", "5319e7", "Maintainer explicitly retires a stage issue")
    fresh_roadmap = active_roadmap(repo)
    if (fresh_roadmap["number"] != roadmap["number"] or milestone_number(fresh_roadmap) != milestone_number(roadmap)
            or stage_identity(fresh_roadmap.get("body") or "") != stage_identity(roadmap.get("body") or "")):
        raise ValueError("Active stage changed during retirement")
    issue = _validate_retirement(repo, fresh_roadmap, number)
    command = _live_owner_command(repo, number, RETIREMENT_RE, command_id=command_id)
    if _main_sha(repo) != sha or command is None or int(command[1][1]) != number or command[1][2] != sha:
        raise ValueError("Retirement command or main changed during validation")
    # A receipt is the durable intent, not proof the subsequent label and
    # close mutations succeeded. On retry, keep the exact trusted receipt
    # and resume only the outstanding mutations after full revalidation.
    if not _retirement_receipt(github_api.comment_pages(repo, number), number, sha, command[0]):
        marker = _retirement_marker(number, sha, command_id)
        github_api.api(repo, f"issues/{number}/comments", method="POST", fields={"body":
                       f"Maintainer retired this stage item at exact main SHA {TICK}{sha}{TICK}.\n\n{marker}"})
    # Receipt creation is a separate API mutation from issue labeling/closure.
    # Recheck the exact base and owner command after it, not just before it.
    command = _live_owner_command(repo, number, RETIREMENT_RE, command_id=command_id)
    if (_main_sha(repo) != sha or not _same_owner_command(command, original_command)
            or int(command[1][1]) != number or command[1][2] != sha):
        raise ValueError("Main or owner retirement command changed while recording the retirement receipt")
    # Remove readiness in the same edit before closing; a failed close must
    # not let a queued ClaimBot job reserve an already-retired item.
    names = github_api.labels(issue)
    args = ["issue", "edit", str(number), "-R", repo]
    if "retired-by-maintainer" not in names:
        args += ["--add-label", "retired-by-maintainer"]
    if "ready" in names:
        args += ["--remove-label", "ready"]
    if len(args) > 5:
        github_api.gh(*args)
    # Label mutation is another TOCTOU boundary. Re-fetch the active stage,
    # issue, owner command, reservations and receipt after it; a revoked or
    # edited command must never close an otherwise correctly labeled issue.
    post_label_roadmap = active_roadmap(repo)
    if (post_label_roadmap.get("number") != roadmap.get("number")
            or milestone_number(post_label_roadmap) != milestone_number(roadmap)
            or stage_identity(post_label_roadmap.get("body") or "") != stage_identity(roadmap.get("body") or "")):
        raise ValueError("Active stage changed after retirement labeling; issue remains open")
    post_label_issue = github_api.api(repo, f"issues/{number}")
    post_label_comments = github_api.comment_pages(repo, number)
    _validate_retirement(
        repo, post_label_roadmap, number, issue=post_label_issue, comments=post_label_comments,
    )
    post_label_names = github_api.labels(post_label_issue)
    if "retired-by-maintainer" not in post_label_names or "ready" in post_label_names:
        raise ValueError("Retirement labels changed during final validation; issue remains open")
    post_label_command = _live_owner_command(
        repo, number, RETIREMENT_RE, command_id=command_id, comments=post_label_comments,
    )
    if (not _same_owner_command(post_label_command, original_command)
            or not _retirement_receipt(post_label_comments, number, sha, original_command[0])):
        raise ValueError("Owner retirement command or receipt changed after retirement labeling; issue remains open")
    if _main_sha(repo) != sha:
        raise ValueError("Main advanced after retirement labeling; issue remains open for a fresh owner decision")
    github_api.gh("issue", "close", str(number), "-R", repo)


def pending_retirements(repo: str, roadmap: dict[str, Any], *, target_number: int | None = None
                        ) -> list[tuple[tuple[datetime, int], int, str, int, dict[str, Any]]]:
    """Discover outstanding owner decisions on their actual stage issues."""
    milestone = roadmap.get("milestone")
    if not isinstance(milestone, dict) or milestone.get("state") != "open":
        raise ValueError("Active Roadmap must be assigned to one open GitHub milestone")
    goal_label = stage_identity(roadmap.get("body") or "")[1]
    pending = []
    for issue in github_api.pages(repo, f"issues?state=all&milestone={milestone['number']}&per_page=100"):
        if target_number is not None and issue["number"] != target_number:
            continue
        names = github_api.labels(issue)
        if ("pull_request" in issue or milestone_number(issue) != milestone["number"]
                or names & META_LABELS or goal_label not in names):
            continue
        number = issue["number"]
        comments = github_api.comment_pages(repo, number)
        latest = _live_owner_command(repo, number, RETIREMENT_RE, comments=comments)
        if latest is None:
            continue
        command, match = latest
        if int(match[1]) != number:
            continue
        sha = match[2]
        if (issue.get("state") == "closed" and "retired-by-maintainer" in names
                and _retirement_receipt(comments, number, sha, command)):
            continue
        pending.append((auto_merge.comment_order(command), number, sha, command["id"], command))
    return pending


def _recover_retirements(repo: str, roadmap: dict[str, Any], *, fail_on_pending: bool = False) -> None:
    """Replay the latest original retirement command per issue, oldest first."""
    failures = []
    for retirement_order, number, sha, command_id, command in sorted(pending_retirements(repo, roadmap)):
        from scripts.governance import command_queue
        try:
            queued_commands = command_queue.pending_commands(repo)
        except (ValueError, KeyError, TypeError, github_api.GitHubError) as error:
            print(f"stage-gate: cannot inspect ClaimBot commands before retirement #{number}: {error}",
                  file=sys.stderr)
            if fail_on_pending:
                failures.append((number, command_id, f"could not establish chronological ClaimBot order: {error}"))
            continue
        earlier_commands = [entry for entry in queued_commands
                            if entry[2] == number and auto_merge.comment_order(entry[3]) < retirement_order]
        if earlier_commands:
            print(f"stage-gate: defer retirement #{number} until {len(earlier_commands)} earlier ClaimBot command(s) replay",
                  file=sys.stderr)
            continue
        try:
            _retire_item(repo, roadmap, number, sha, command_id)
        except (ValueError, github_api.GitHubError) as error:
            # A stale SHA, active reservation, or interrupted mutation on
            # one issue must not strand the other independent commands.
            print(f"stage-gate: retirement #{number} command {command_id} not completed: {error}",
                  file=sys.stderr)
            if fail_on_pending:
                try:
                    if _retirement_receipt_is_pending(repo, number, sha, command_id):
                        failures.append((number, command_id, str(error)))
                except (ValueError, KeyError, github_api.GitHubError) as inspect_error:
                    failures.append((
                        number, command_id,
                        f"could not verify whether a retirement receipt is pending: {inspect_error}",
                    ))
    if failures and fail_on_pending:
        number, command_id, reason = failures[0]
        raise github_api.GitHubError(
            f"Retirement recovery left {len(failures)} pending transition(s); "
            f"issue #{number} command {command_id}: {reason}. ClaimBot processing is blocked."
        )


def recover_retirements_only(repo: str) -> None:
    """Finish every pending stage retirement before ClaimBot drains its queue."""
    roadmap = active_roadmap(repo)
    _recover_retirements(repo, roadmap, fail_on_pending=True)


def recover_commands(repo: str) -> None:
    """Recover owner commands whose queued webhook run was replaced."""
    roadmap = active_roadmap(repo)
    comments = github_api.comment_pages(repo, roadmap["number"])
    for comment in comments:
        match = REVOKE_BATCH.fullmatch((comment.get("body") or "").strip())
        if match and auto_merge.owner_command(repo, comment):
            auto_merge.revoke_batch(repo, roadmap, match[1], reconcile=False)
    body = roadmap.get("body") or ""
    if _gate(body) == "active":
        _recover_retirements(repo, roadmap)
        try:
            candidate, base, branch, run, manifest = _candidate_manifest(body)
        except ValueError:
            pass  # No complete candidate manifest yet; there is nothing to authorize.
        else:
            command = auto_merge.current_batch_command(repo, comments, candidate)
            if command is not None and _main_sha(repo) == base:
                auth = auto_merge.load_authorization(repo, roadmap)
                if auth is None or (
                    auth["candidate"], auth["base"], auth["branch"], auth["run_id"], auth["manifest"]
                ) != (candidate, base, branch, run, manifest):
                    authorize_batch(repo, roadmap, candidate, command["id"])
    eligibility = refresh_stage(repo)
    ensure_main_ci(repo, eligibility["main_sha"])
    if not eligibility["eligible"]:
        return
    roadmap = active_roadmap(repo)
    review_number = _stage_review_number(roadmap.get("body") or "")
    if _gate(roadmap.get("body") or "") != "awaiting-human-review" or review_number is None:
        return
    command = _live_owner_command(repo, review_number, APPROVE_COMMAND)
    if command is not None and command[1][1] == eligibility["main_sha"]:
        review = github_api.api(repo, f"issues/{review_number}")
        if _audit_ready_before_command(repo, review_number, command[1][1],
                                       _audit_digest(review.get("body") or ""), command[0]):
            approve_stage(repo, review, command[1][1], command[0]["id"])


def ensure_main_ci(repo: str, sha: str) -> None:
    """Recover a missing push-triggered CI run after a GITHUB_TOKEN merge.

    Never rerun a failed or pending exact-head workflow automatically.
    """
    runs = github_api.pages(repo, f"actions/workflows/ci.yml/runs?branch=main&head_sha={sha}&per_page=100",
                            collection_key="workflow_runs")
    if any(run.get("head_sha") == sha and run.get("head_branch") == "main" for run in runs):
        return
    if _main_sha(repo) != sha:
        return
    github_api.api(repo, "actions/workflows/ci.yml/dispatches", method="POST", body={"ref": "main"})


def handle_event(repo: str) -> int:
    event_path = os.environ.get("GITHUB_EVENT_PATH")
    if not event_path or os.environ.get("GITHUB_EVENT_NAME") in {"schedule", "workflow_dispatch"}:
        recover_commands(repo)
        return 0
    event = json.loads(Path(event_path).read_text(encoding="utf-8"))
    comment = event.get("comment") or {}
    issue = event.get("issue") or {}
    if (event.get("action") != "created" or not comment or not issue or issue.get("pull_request")
            or not auto_merge.owner_command(repo, comment)):
        refresh_stage(repo)
        return 0
    body = (comment.get("body") or "").strip()
    roadmap = active_roadmap(repo)
    if issue.get("number") == roadmap["number"]:
        match = BATCH_COMMAND.fullmatch(body)
        if match:
            authorize_batch(repo, roadmap, match[1], comment["id"])
            return 0
        revoke = REVOKE_BATCH.fullmatch(body)
        if revoke:
            auto_merge.revoke_batch(repo, roadmap, revoke[1], event_comment=comment, reconcile=False)
            return 0
    review_number = _stage_review_number(roadmap.get("body") or "")
    if issue.get("number") == review_number:
        match = APPROVE_COMMAND.fullmatch(body)
        if match:
            review = github_api.api(repo, f"issues/{review_number}")
            approve_stage(repo, review, match[1], comment["id"])
            return 0
    retirement = RETIREMENT_RE.fullmatch(body)
    if retirement and int(retirement[1]) == issue.get("number"):
        _retire_item(repo, roadmap, issue["number"], retirement[2], comment["id"])
    refresh_stage(repo)
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--refresh", action="store_true")
    parser.add_argument(
        "--recover-retirements-only", action="store_true",
        help="complete pending stage retirements before the ClaimBot command queue runs",
    )
    args = parser.parse_args()
    if args.refresh and args.recover_retirements_only:
        parser.error("--refresh and --recover-retirements-only cannot be combined")
    try:
        repo = github_api.repository()
        if args.recover_retirements_only:
            recover_retirements_only(repo)
        elif args.refresh:
            recover_commands(repo)
        else:
            handle_event(repo)
    except (ValueError, KeyError, OSError, github_api.GitHubError) as error:
        print(f"stage-gate: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
