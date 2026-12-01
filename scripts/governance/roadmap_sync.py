#!/usr/bin/env python3
"""Synchronize only marked Roadmap queue regions from freshly fetched GitHub state."""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
from pathlib import Path
import re
import subprocess
import sys
from typing import Any

from scripts.governance import github_api
from scripts.governance import pr_evidence
from scripts.gh_ci import claim_command, pr_check

MARKER = "zen2top-roadmap"
TICK = chr(96)
MANAGED_SECTIONS = (1, 2, 3, 4)
META_LABELS = {"roadmap", "tracker", "stage-gate", "proposal", "not claimable"}
BLOCKED_LABELS = {"blocked", "needs-human", "needs-human-review", "needs-triage", "off-goal", "anti-goal"}
CLAIM_LABELS = {"in-progress", "review-in-progress", "fix-in-progress", "in progress"}
PR_FIX_LABELS = {"changes-requested", "needs-rebase", "merge-conflict"}
REQUIRED_PR_CHECKS = ("verify", "pr-check")
RETIREMENT_RE = re.compile(r"(?im)^\s*/retire-stage-item\s+#?(\d+)\s+([0-9a-f]{40})\s*$")


def marker_pair(key: str) -> tuple[str, str]:
    return f"<!-- {MARKER}:{key}:start -->", f"<!-- {MARKER}:{key}:end -->"


def replace_region(body: str, key: str, replacement: str) -> str:
    start, end = marker_pair(key)
    if body.count(start) != 1 or body.count(end) != 1:
        raise ValueError(f"Roadmap region {key!r} must have exactly one start and end marker")
    left = body.index(start) + len(start)
    right = body.index(end)
    if left > right or re.search(r"<!-- zen2top-roadmap:[^>]+ -->", body[left:right]):
        raise ValueError(f"Roadmap region {key!r} is malformed or nested")
    return body[:left] + "\n" + replacement.rstrip() + "\n" + body[right:]


def required_markers_present(body: str) -> bool:
    keys = [f"section-{number}" for number in MANAGED_SECTIONS]
    keys += ["last-sync", "gate", "stage-review", "waiting-snapshot"]
    if not all(body.count(marker_pair(key)[0]) == 1 and body.count(marker_pair(key)[1]) == 1 for key in keys):
        return False
    bounds = []
    for key in keys:
        start, end = marker_pair(key)
        left, right = body.index(start), body.index(end) + len(end)
        if left + len(start) > right - len(end):
            raise ValueError(f"Roadmap region {key!r} has reversed markers")
        bounds.append((left, right, key))
        if key.startswith("section-") or key == "waiting-snapshot":
            number = 5 if key == "waiting-snapshot" else int(key.split("-")[1])
            section_start, section_end = _section_bounds(body, number)
            if not section_start <= left < right <= section_end:
                raise ValueError(f"Roadmap region {key!r} is outside its numbered section")
            if number <= 3:
                human = body[section_start:left] + body[right:section_end]
                if re.search(r"(?m)^\|\s*#\d+\s*\|", human):
                    raise ValueError(f"Roadmap section {number} has claimable rows outside its managed region")
    ordered = sorted(bounds)
    if any(left < previous_right for (_, previous_right, _), (left, _, _) in zip(ordered, ordered[1:])):
        raise ValueError("Roadmap generated regions overlap or are nested")
    return True


def _section_bounds(body: str, number: int) -> tuple[int, int]:
    matches = list(re.finditer(rf"(?m)^## {number}\. [^\n]+$", body))
    if len(matches) != 1:
        raise ValueError(f"Roadmap must contain exactly one numbered section {number}")
    start = matches[0].end()
    next_heading = re.search(r"(?m)^## \d+\. ", body[start:])
    return start, start + next_heading.start() if next_heading else len(body)


def bootstrap_markers(body: str) -> str:
    """One-time migration: preserve former claim rows verbatim, then add managed regions."""
    if required_markers_present(body):
        return body
    keys = [f"section-{number}" for number in MANAGED_SECTIONS]
    keys += ["last-sync", "gate", "stage-review", "waiting-snapshot"]
    if any(body.count(marker_pair(key)[0]) or body.count(marker_pair(key)[1]) for key in keys):
        raise ValueError("Roadmap contains a partial automation marker set; manual reconciliation required")

    preserved: list[str] = []
    edits: list[tuple[int, int, str]] = []
    for number in (1, 2, 3):
        start, end = _section_bounds(body, number)
        section = body[start:end]
        rows = list(re.finditer(r"(?m)^\|[^\r\n]*\|[ \t]*(?=\r?$)", section))
        if len(rows) < 2:
            raise ValueError(f"Roadmap section {number} does not contain a complete Markdown table")
        # Only migrate the contiguous queue table. Other tables and human
        # prose in this section are outside the generated region.
        data_rows = []
        previous = rows[1]
        for row in rows[2:]:
            if section[previous.end():row.start()] not in {"\n", "\r\n"}:
                break
            data_rows.append(row)
            previous = row
        old = [match.group(0) for match in data_rows if "*(none)*" not in match.group(0)]
        preserved.extend(f"Section {number}: {line}" for line in old)
        insertion = rows[1].end()
        end_data = data_rows[-1].end() if data_rows else insertion
        edits.append((start + insertion, start + end_data,
                      f"\n{marker_pair(f'section-{number}')[0]}\n{marker_pair(f'section-{number}')[1]}"))

    start, end = _section_bounds(body, 4)
    section = body[start:end]
    rows = list(re.finditer(r"(?m)^\|[^\r\n]*\|[ \t]*(?=\r?$)", section))
    if len(rows) < 2:
        raise ValueError("Roadmap section 4 does not contain a complete Markdown table")
    previous = rows[1]
    for row in rows[2:]:
        if section[previous.end():row.start()] not in {"\n", "\r\n"}:
            break
        previous = row
    insertion = previous.end()
    edits.append((start + insertion, start + insertion,
                  f"\n{marker_pair('section-4')[0]}\n{marker_pair('section-4')[1]}"))

    _, section5_end = _section_bounds(body, 5)
    snapshot = ("\n\n### Live waiting snapshot (generated)\n\n| Item | Reason / Next Action |\n| --- | --- |\n" + marker_pair("waiting-snapshot")[0] +
                "\n" + marker_pair("waiting-snapshot")[1])
    edits.append((section5_end, section5_end, snapshot))
    for left, right, value in sorted(edits, reverse=True):
        body = body[:left] + value + body[right:]

    if preserved:
        appendix = ("\n\n### Preserved pre-automation queue rows (verbatim migration snapshot)\n\n" +
                    "\n".join(preserved))
        body += appendix

    for field, regex, replacement in (
        ("last-sync", r"(?m)^\*\*Last (?:Architect|Governance) Sync \(UTC\):\*\*.*$",
         None),
        ("gate", r"(?m)^\*\*Stage Gate:\*\*.*$", None),
        ("stage-review", r"(?m)^\*\*Human Stage Review Issue:\*\*.*$", None),
    ):
        matches = list(re.finditer(regex, body))
        if len(matches) != 1:
            raise ValueError(f"Roadmap metadata field for {field} is missing or ambiguous")
        match = matches[0]
        value = match.group(0)
        if replacement is not None:
            value = replacement
        elif field == "last-sync":
            value = value.replace("Last Architect Sync", "Last Governance Sync")
        body = (body[:match.start()] + marker_pair(field)[0] + "\n" + value + "\n" +
                marker_pair(field)[1] + body[match.end():])

    if not required_markers_present(body):
        raise ValueError("Roadmap marker bootstrap did not produce the complete marker set")
    return body


def cell(value: str) -> str:
    return " ".join(value.replace("|", "\\|").split()) or "—"


def field_section(body: str, heading: str) -> str:
    pattern = rf"(?ims)^#{{2,3}}\s+{re.escape(heading)}\s*\n(.*?)(?=^#{{2,3}}\s+|\Z)"
    match = re.search(pattern, body)
    return match.group(1).strip() if match else ""


def touch_scope(body: str) -> str:
    pattern = r"(?m)^\s*-\s*" + re.escape(TICK) + r"([^\x60]+)" + re.escape(TICK)
    values = re.findall(pattern, field_section(body, "Touch Scope"))
    return ", ".join(values) if values else "—"


def depends_on(body: str) -> str:
    text = field_section(body, "Depends On")
    refs = list(dict.fromkeys(re.findall(r"#\d+", text)))
    return ", ".join(refs) if refs else ("none" if text.lower() == "none" else "—")


def verification_oracle(body: str) -> str:
    text = field_section(body, "Verifiable Acceptance Criteria") or field_section(body, "Verification Command / Oracle")
    text = re.sub(r"(?m)^\s*-\s*\[[ xX]\]\s*", "", text)
    return cell(text.splitlines()[0][:240]) if text else "—"


def linked_issue_numbers(pr_body: str) -> list[int]:
    pattern = r"(?i)\b(?:closes?|fix(?:es|ed)?|resolves?|part\s+of)\s+#(\d+)\b"
    return list(dict.fromkeys(int(value) for value in re.findall(pattern, pr_body or "")))


def closing_issue_numbers(pr_body: str) -> list[int]:
    pattern = r"(?i)\b(?:closes?|fix(?:es|ed)?|resolves?)\s+#(\d+)\b"
    return list(dict.fromkeys(int(value) for value in re.findall(pattern, pr_body or "")))


def _labels(item: dict[str, Any]) -> set[str]:
    return github_api.labels(item)


def _is_meta(item: dict[str, Any]) -> bool:
    return bool(_labels(item) & META_LABELS)


def milestone_number(item: dict[str, Any]) -> int | None:
    milestone = item.get("milestone")
    return milestone.get("number") if isinstance(milestone, dict) else None


def _is_ancestor(ancestor: str, descendant: str) -> bool:
    if not re.fullmatch(r"[0-9a-f]{40}", ancestor) or not re.fullmatch(r"[0-9a-f]{40}", descendant):
        return False
    try:
        return subprocess.run(
            ["git", "merge-base", "--is-ancestor", ancestor, descendant],
            capture_output=True, check=False,
        ).returncode == 0
    except OSError:
        return False


def _retired_issue_shas(repo: str, issues: list[dict[str, Any]], main_sha: str) -> dict[int, str]:
    owner = repo.split("/", 1)[0].lower()
    retired: dict[int, str] = {}
    for issue in issues:
        if ("pull_request" in issue or issue.get("state") != "closed" or
                "retired-by-maintainer" not in _labels(issue)):
            continue
        comments = github_api.comment_pages(repo, issue["number"])
        decisions = []
        for comment in comments:
            user = comment.get("user") if isinstance(comment.get("user"), dict) else {}
            if (user.get("login", "").lower() != owner or comment.get("author_association") != "OWNER"
                    or type(comment.get("id")) is not int or not isinstance(comment.get("created_at"), str)
                    or comment.get("created_at") != comment.get("updated_at")):
                continue
            match = RETIREMENT_RE.fullmatch((comment.get("body") or "").strip())
            if match and int(match[1]) == issue["number"]:
                created = datetime.fromisoformat(comment["created_at"].replace("Z", "+00:00"))
                if created.tzinfo is None:
                    raise ValueError(f"Issue #{issue['number']} retirement command has a naive timestamp")
                decisions.append(((created, comment["id"]), match[2], comment))
        if not decisions:
            continue
        command_order, sha, command = max(decisions, key=lambda value: value[0])
        marker = f"<!-- stage-retirement: issue={issue['number']} sha={sha} command={command['id']} -->"

        def exact_receipt(comment: dict[str, Any]) -> bool:
            user = comment.get("user") if isinstance(comment.get("user"), dict) else {}
            created_at = comment.get("created_at")
            if (user.get("login") != github_api.GITHUB_ACTIONS_BOT_LOGIN
                    or user.get("id") != github_api.GITHUB_ACTIONS_BOT_ID
                    or type(comment.get("id")) is not int
                    or not isinstance(created_at, str) or created_at != comment.get("updated_at")
                    or marker not in (comment.get("body") or "")):
                return False
            try:
                timestamp = datetime.fromisoformat(created_at.replace("Z", "+00:00"))
            except ValueError:
                return False
            return timestamp.tzinfo is not None and (timestamp, comment["id"]) > command_order

        receipt = any(exact_receipt(comment) for comment in comments)
        if not receipt:
            continue
        fresh_issue = github_api.api(repo, f"issues/{issue['number']}")
        if (fresh_issue.get("number") != issue["number"] or "pull_request" in fresh_issue
                or fresh_issue.get("state") != "closed"
                or "retired-by-maintainer" not in _labels(fresh_issue)):
            continue
        current_main = _main_sha(repo)
        if current_main != main_sha:
            raise ValueError("Main changed while validating the completed retirement receipt")
        if _is_ancestor(sha, current_main):
            retired[issue["number"]] = sha
    return retired


def _merged_on_main(pr: dict[str, Any], main_sha: str | None) -> bool:
    if (pr.get("state") != "closed" or not pr.get("merged_at") or
            (pr.get("base") or {}).get("ref") != "main"):
        return False
    merge_sha = pr.get("merge_commit_sha")
    if not isinstance(merge_sha, str) or not re.fullmatch(r"[0-9a-f]{40}", merge_sha):
        return False
    return _is_ancestor(merge_sha, main_sha) if main_sha else True


def _unresolved_receipt(repo: str, number: int, comments: list[dict[str, Any]],
                        roles: tuple[str, ...]) -> str | None:
    for role in roles:
        status = pr_evidence.reservation_status(repo, number, comments, role)
        if status in {"pending", "malformed", "unreleased"}:
            return f"latest ClaimBot {role} receipt is {status}; manual reconciliation required"
    return None


def _main_sha(repo: str) -> str:
    result = github_api.api(repo, "git/ref/heads/main")
    sha = (result.get("object") or {}).get("sha") if isinstance(result, dict) else None
    if not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("GitHub did not return the exact current main SHA")
    local = subprocess.run(["git", "rev-parse", "HEAD"], capture_output=True, text=True, check=False)
    if local.returncode != 0 or local.stdout.strip() != sha:
        raise ValueError("Roadmap sync checkout is not the exact current main SHA; retry on trusted main")
    return sha


def _validate_baseline(body: str, main_sha: str) -> None:
    baselines = re.findall(r"(?m)^\*\*Baseline Commit / Tag:\*\*[ \t]*([^\r\n]+)", body)
    if len(baselines) != 1:
        raise ValueError("Roadmap baseline is missing or ambiguous")
    value = baselines[0].strip().strip(TICK)
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_./-]*", value):
        raise ValueError("Roadmap baseline is malformed")
    resolved = subprocess.run(
        ["git", "rev-parse", "--verify", f"{value}^{{commit}}"],
        capture_output=True, text=True, check=False,
    )
    if (resolved.returncode != 0 or not re.fullmatch(r"[0-9a-f]{40}", resolved.stdout.strip())
            or not _is_ancestor(resolved.stdout.strip(), main_sha)):
        raise ValueError("Roadmap baseline is not a known ancestor of current main")


def _issue_is_ready(issue: dict[str, Any], issues_by_number: dict[int, dict[str, Any]],
                    open_pr_issues: set[int], delivered_issue_numbers: set[int],
                    retired_issue_numbers: set[int]) -> tuple[bool, str]:
    names = _labels(issue)
    number = issue["number"]
    if issue.get("state") != "open":
        return False, "closed without a current delivery record"
    if _is_meta(issue):
        return False, "meta/tracker item"
    if names & BLOCKED_LABELS:
        return False, "blocked or awaiting a human decision"
    if names & CLAIM_LABELS:
        return False, "active ClaimBot reservation"
    if number in open_pr_issues:
        return False, "open delivery PR exists"
    if "ready" not in names:
        return False, "not labelled ready"
    body = issue.get("body") or ""
    if touch_scope(body) == "—" or verification_oracle(body) == "—":
        return False, "missing explicit Touch Scope or verification oracle"
    for dependency in re.findall(r"#(\d+)", field_section(body, "Depends On")):
        dependency_number = int(dependency)
        item = issues_by_number.get(dependency_number)
        if item is None or item.get("state") != "closed":
            return False, f"dependency #{dependency} is not delivered"
        if dependency_number in retired_issue_numbers:
            return False, (
                f"dependency #{dependency} was retired; maintainer must remove or replace this "
                "Depends On reference before this issue can become ready"
            )
        if dependency_number not in delivered_issue_numbers:
            return False, f"dependency #{dependency} is closed without a merged delivery"
    return True, "ready"


def _check_summary(repo: str, sha: str) -> tuple[str, bool, bool]:
    latest = github_api.latest_check_results(github_api.check_runs(repo, sha))
    outcomes: list[str] = []
    missing = False
    failed = False
    for name in REQUIRED_PR_CHECKS:
        run = latest.get(name)
        if (run is None or run.get("head_sha") != sha
                or (run.get("app") or {}).get("id") != github_api.GITHUB_ACTIONS_APP_ID):
            missing = True
            outcomes.append(f"{name}: missing or untrusted producer")
        else:
            conclusion = run.get("conclusion") or run.get("status")
            outcomes.append(f"{name}: {conclusion}")
            failed |= run.get("status") == "completed" and run.get("conclusion") != "success"
            missing |= run.get("status") != "completed"
    return "; ".join(outcomes), missing, failed


def _pr_checks_state(repo: str, head: str) -> str:
    _, pending, failed = _check_summary(repo, head)
    if pending:
        return "pending"
    if failed:
        return "failed"
    return "pass"


def _current_ready_evidence(pr: dict[str, Any], main_sha: str) -> bool:
    """REST base.sha is the live target ref, not the branch's merge-base."""
    try:
        body = pr.get("body") or ""
        blocks = pr_check.extract_fenced_blocks(pr_check.strip_comments(body), "pr-ready")
        self_check = pr_check.parse_sections(body).get("self-check", "")
        own_blocks = pr_check.extract_fenced_blocks(self_check, "pr-ready")
    except ValueError:
        return False
    return (len(blocks) == len(own_blocks) == 1 and blocks == own_blocks
            and blocks[0].get("commit") == (pr.get("head") or {}).get("sha")
            and blocks[0].get("base") == main_sha and blocks[0].get("dirty") == "false"
            and blocks[0].get("overall") == "PASS")


def _apply_labels(repo: str, pr: dict[str, Any], comments: list[dict[str, Any]],
                  add: set[str], remove: set[str]) -> None:
    """Reject stale decisions before mutating live routing labels."""
    number = pr["number"]
    fresh = github_api.api(repo, f"pulls/{number}")
    if (not isinstance(fresh, dict) or _labels(fresh) != _labels(pr)
            or any(fresh.get(key) != pr.get(key) for key in ("state", "draft", "body"))
            or (fresh.get("head") or {}).get("sha") != (pr.get("head") or {}).get("sha")
            or (fresh.get("base") or {}).get("sha") != (pr.get("base") or {}).get("sha")
            or (fresh.get("base") or {}).get("ref") != (pr.get("base") or {}).get("ref")
            or github_api.comment_pages(repo, number) != comments):
        raise ValueError(f"PR #{number} changed while routing labels were evaluated; retry")
    args = ["pr", "edit", str(number), "-R", repo]
    for label in sorted(remove):
        args += ["--remove-label", label]
    for label in sorted(add):
        args += ["--add-label", label]
    github_api.gh(*args)


def reconcile_pr_labels(repo: str, pr: dict[str, Any], *, apply: bool = True) -> tuple[set[str], str]:
    """Derive review/fix labels from exact-head ClaimBot evidence, never from labels alone."""
    number = pr["number"]
    labels = set(_labels(pr))
    head = (pr.get("head") or {}).get("sha")
    if not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head):
        return labels, "missing exact PR head"
    if pr.get("state") != "open" or pr.get("draft"):
        return labels, "closed or draft PR"
    if labels & (CLAIM_LABELS | BLOCKED_LABELS):
        return labels, "active claim or blocking label"

    comments = github_api.comment_pages(repo, number)
    unresolved = _unresolved_receipt(repo, number, comments, ("review", "fix"))
    if unresolved:
        return labels, unresolved
    checks_state = _pr_checks_state(repo, head)
    base = (pr.get("base") or {}).get("sha")
    current_evidence = (isinstance(base, str) and re.fullmatch(r"[0-9a-f]{40}", base) is not None
                        and _current_ready_evidence(pr, base))
    if checks_state != "pass" or not current_evidence:
        remove = labels & {"agent-verified", "needs-review"}
        add = {"changes-requested"} if checks_state == "failed" else set()
        if "changes-requested" in labels:
            add.clear()
        next_labels = (labels - remove) | add
        if apply and (remove or add):
            _apply_labels(repo, pr, comments, add, remove)
        reason = (f"required verify/pr-check state is {checks_state}" if checks_state != "pass"
                  else "local evidence does not establish exact head and current main")
        return next_labels, reason

    peer_pass = pr_evidence.peer_verification(repo, pr, comments=comments)
    peer_changes = pr_evidence.peer_changes_requested(repo, pr, comments=comments)
    fix = pr_evidence.fix_completion(repo, pr, comments=comments)
    add: set[str] = set()
    remove: set[str] = set()
    reason = "waiting for independent review"

    if labels & (PR_FIX_LABELS - {"changes-requested"}):
        add.add("changes-requested")
        remove.update({"needs-review", "agent-verified"})
        reason = "explicit rebase or merge-conflict blocker remains"
    elif peer_pass is not None:
        add.add("agent-verified")
        remove.update({"needs-review", "changes-requested"})
        reason = "exact-head independent PASS and ClaimBot release verified"
    elif peer_changes is not None:
        add.add("changes-requested")
        remove.update({"needs-review", "agent-verified"})
        reason = "exact-head CHANGES_REQUESTED and ClaimBot release verified"
    elif fix is not None and "changes-requested" in labels:
        add.add("needs-review")
        remove.update({"changes-requested", "agent-verified"})
        reason = "exact-head fix completion and ClaimBot release verified; returned to review"
    elif fix is None and pr_evidence.claim_status(comments, "fix") == "granted":
        add.add("changes-requested")
        remove.update({"needs-review", "agent-verified"})
        reason = "latest fix session lacks exact-head completion and release evidence"
    elif "agent-verified" in labels:
        remove.add("agent-verified")
        add.add("needs-review")
        reason = "stale agent-verified label removed; current head needs review"
    elif "changes-requested" not in labels:
        add.add("needs-review")

    add -= labels
    remove &= labels
    next_labels = (labels - remove) | add
    if apply and (add or remove):
        _apply_labels(repo, pr, comments, add, remove)
    return next_labels, reason


def existing_section4_issues(body: str) -> set[int]:
    start, end = marker_pair("section-4")
    if body.count(start) != 1 or body.count(end) != 1:
        raise ValueError("Roadmap section 4 generated region is missing or ambiguous")
    region_start = body.index(start)
    region_end = body.index(end)
    outside = body[:region_start] + body[region_end + len(end):]
    section_start, section_end = _section_bounds(outside, 4)
    return {int(number) for number in re.findall(r"(?m)^\|\s*#(\d+)\s*\|", outside[section_start:section_end])}


def build_rows(repo: str, milestone_id: int, all_issues: list[dict[str, Any]],
               all_prs: list[dict[str, Any]], *, goal_label: str,
               existing_merged: set[int] | None = None, main_sha: str | None = None,
               delivered_issue_numbers: set[int] | None = None,
               retired_issue_shas: dict[int, str] | None = None) -> dict[str, str]:
    stage_issues = [item for item in all_issues if "pull_request" not in item and milestone_number(item) == milestone_id]
    stage_prs = [item for item in all_prs if milestone_number(item) == milestone_id]
    by_number = {item["number"]: item for item in all_issues if "pull_request" not in item}
    open_pr_issues = {number for pr in all_prs if pr.get("state") == "open"
                      for number in linked_issue_numbers(pr.get("body") or "")}
    verified_merged_prs = [pr for pr in stage_prs if _merged_on_main(pr, main_sha)]
    if delivered_issue_numbers is None:
        delivered_issue_numbers = {
            issue_number for pr in all_prs if _merged_on_main(pr, main_sha)
            and len(linked_issue_numbers(pr.get("body") or "")) == 1
            and len(closing_issue_numbers(pr.get("body") or "")) == 1
            for issue_number in closing_issue_numbers(pr.get("body") or "")
        }
    if retired_issue_shas is None:
        retired_issue_shas = _retired_issue_shas(repo, all_issues, main_sha) if main_sha else {}

    review_rows: list[str] = []
    fix_rows: list[str] = []
    ready_rows: list[str] = []
    merged_rows: list[str] = []
    waiting_rows: list[str] = []

    for pr in sorted(stage_prs, key=lambda value: value["number"]):
        if pr.get("state") != "open":
            continue
        number = pr["number"]
        names = _labels(pr)
        issue_numbers = linked_issue_numbers(pr.get("body") or "")
        if len(issue_numbers) != 1:
            waiting_rows.append(f"| PR #{number} | Expected exactly one stage issue link; found {len(issue_numbers)} |")
            continue
        issue_ref = f"#{issue_numbers[0]}" if issue_numbers else "—"
        head = (pr.get("head") or {}).get("sha", "")
        base = (pr.get("base") or {}).get("sha", "")
        branch = (pr.get("head") or {}).get("ref", "—")
        author = (pr.get("user") or {}).get("login", "—")
        linked_issue = by_number.get(issue_numbers[0])
        if (linked_issue is None or milestone_number(linked_issue) != milestone_id or
                _is_meta(linked_issue) or goal_label not in _labels(linked_issue) or
                linked_issue.get("state") != "open" or goal_label not in names):
            waiting_rows.append(f"| PR #{number} | Missing, closed or out-of-stage delivery issue |")
            continue
        if (not re.fullmatch(r"[0-9a-f]{40}", head or "") or
                not re.fullmatch(r"[0-9a-f]{40}", base or "") or
                (pr.get("base") or {}).get("ref") != "main"):
            waiting_rows.append(f"| PR #{number} | Missing exact head/base or wrong base branch |")
            continue
        comments = github_api.comment_pages(repo, number)
        unresolved = _unresolved_receipt(repo, number, comments, ("review", "fix"))
        if unresolved:
            waiting_rows.append(f"| PR #{number} | {cell(unresolved)} |")
            continue
        files = github_api.pages(repo, f"pulls/{number}/files?per_page=100")
        if (not files or len(files) >= 3000 or any(not isinstance(file.get("filename"), str)
                or not file["filename"] for file in files) or
                (type(pr.get("changed_files")) is int and len(files) != pr["changed_files"])):
            waiting_rows.append(f"| PR #{number} | Missing or incomplete changed-file evidence |")
            continue
        scope = ", ".join(dict.fromkeys(file["filename"] for file in files))
        check, checks_pending, checks_failed = _check_summary(repo, head)
        fix_label = next(iter(sorted(names & PR_FIX_LABELS)), "")
        if pr.get("draft"):
            waiting_rows.append(f"| PR #{number} | Draft PR; not claimable until ready for review |")
        elif names & CLAIM_LABELS:
            waiting_rows.append(
                f"| PR #{number} | Active ClaimBot reservation: {cell(', '.join(sorted(names & CLAIM_LABELS)))} |"
            )
        elif names & BLOCKED_LABELS:
            waiting_rows.append(f"| PR #{number} | Human/blocking label: {cell(', '.join(sorted(names & BLOCKED_LABELS)))} |")
        elif main_sha and base != main_sha:
            waiting_rows.append(f"| PR #{number} | Base SHA is stale; reconcile against current main |")
        elif checks_pending:
            waiting_rows.append(f"| PR #{number} | Required check evidence pending or missing; {cell(check)} |")
        elif fix_label:
            blocker = fix_label
            if "changes-requested" in names and "fix-in-progress" not in names:
                blocker += "; awaiting fix claim"
            elif checks_failed:
                blocker += "; latest required check failed"
            fix_rows.append(
                f"| #{number} | {issue_ref} | {cell(author + ' / ' + branch + ' / ' + scope)} | "
                f"{cell(head + ' / ' + base + ' / ' + check)} | {cell(blocker)}; resolve current findings and refresh exact-head evidence |"
            )
        elif checks_failed:
            waiting_rows.append(f"| PR #{number} | Failed checks need reconciliation into the fix queue; {cell(check)} |")
        elif main_sha and not _current_ready_evidence(pr, main_sha):
            waiting_rows.append(f"| PR #{number} | Local pr-ready evidence does not establish exact head and current main; rebase and refresh evidence |")
        elif "agent-verified" in names:
            evidence = pr_evidence.peer_verification(repo, pr, comments=comments)
            if evidence is not None:
                waiting_rows.append(
                    f"| PR #{number} | Exact-head peer PASS released; awaiting explicit batch authorization; head {head[:12]} |"
                )
            else:
                waiting_rows.append(
                    f"| PR #{number} | agent-verified label has no current exact-head PASS/release evidence; head {head[:12]} |"
                )
        elif "needs-review" in names and not checks_pending:
            issue = by_number.get(issue_numbers[0]) if issue_numbers else None
            if issue is None or milestone_number(issue) != milestone_id or goal_label not in _labels(issue):
                waiting_rows.append(f"| PR #{number} | Missing or out-of-stage closing issue link |")
                continue
            review_rows.append(
                f"| #{number} | {issue_ref} | {cell(author + ' / ' + branch)} | {cell(scope)} | {cell(check)} | needs exact-head independent review |"
            )
        else:
            reason = ("required checks pending or missing" if checks_pending else
                      "verified but awaiting explicit batch authorization" if "agent-verified" in names else
                      "waiting for needs-review label or human disposition")
            waiting_rows.append(f"| PR #{number} | {cell(reason + '; head ' + head[:12])} |")

    for issue in sorted(stage_issues, key=lambda value: value["number"]):
        number = issue["number"]
        partial_deliveries = [
            pr["number"] for pr in verified_merged_prs
            if linked_issue_numbers(pr.get("body") or "") == [number]
            and not closing_issue_numbers(pr.get("body") or "")
        ]
        if issue.get("state") == "open" and partial_deliveries:
            waiting_rows.append(
                f"| #{number} | Partial delivery merged in PR(s) "
                f"{', '.join(f'#{pr_number}' for pr_number in sorted(partial_deliveries))}; "
                "complete remaining acceptance criteria or create a dependent follow-up before re-queuing |"
            )
            continue
        ready, reason = _issue_is_ready(
            issue, by_number, open_pr_issues, delivered_issue_numbers, set(retired_issue_shas),
        )
        if ready:
            unresolved = _unresolved_receipt(repo, number, github_api.comment_pages(repo, number), ("implement",))
            if unresolved:
                ready, reason = False, unresolved
            elif claim_command.linked_open_pr(repo, str(number)) is not None:
                ready, reason = False, "open delivery PR exists (native or qualified link)"
            elif not claim_command.touch_scope(issue.get("body") or ""):
                ready, reason = False, "Touch Scope is not in ClaimBot's supported format"
            elif conflict := claim_command.live_scope_conflict(repo, str(number), claim_command.touch_scope(issue.get("body") or "")):
                ready, reason = False, f"Touch Scope reservation conflict: {conflict}"
        if ready:
            body = issue.get("body") or ""
            priority = re.search(r"(?im)^\s*(?:Priority|Prio):\s*(P[0-3])\s*$", body)
            priority_text = priority.group(1) if priority else "—"
            ready_rows.append(
                f"| #{number} | {priority_text} | {cell(touch_scope(body))} | {cell(depends_on(body))} | "
                f"{cell(verification_oracle(body))} | ready |"
            )
        elif issue.get("state") == "open" and not _is_meta(issue):
            waiting_rows.append(f"| #{number} | {cell(reason)} |")
        elif (issue.get("state") == "closed" and not _is_meta(issue)
              and number not in delivered_issue_numbers and number not in retired_issue_shas):
            waiting_rows.append(
                f"| #{number} | Closed without a merged `Closes #N` delivery on main or valid maintainer retirement |"
            )

    existing = existing_merged or set()
    for pr in sorted(verified_merged_prs, key=lambda value: value["number"]):
        body = pr.get("body") or ""
        linked = linked_issue_numbers(body)
        closing = closing_issue_numbers(body)
        if len(linked) != 1 or len(closing) > 1:
            waiting_rows.append(
                f"| PR #{pr['number']} | Merged stage PR needs exactly one linked stage issue and at most one closing issue |"
            )
            continue
        issue_number = closing[0] if closing else linked[0]
        issue = by_number.get(issue_number)
        if not issue or milestone_number(issue) != milestone_id:
            waiting_rows.append(f"| PR #{pr['number']} | Merged PR links outside the active stage issue set (# {issue_number}) |")
            continue
        if not closing:
            if issue.get("state") == "closed":
                waiting_rows.append(
                    f"| PR #{pr['number']} | Partial PR references closed issue #{issue_number}; "
                    "the closing delivery must record `Closes #N` |"
                )
            continue
        if issue.get("state") != "closed":
            waiting_rows.append(
                f"| PR #{pr['number']} | Merged closing PR has not yet closed issue #{issue_number}; reconcile the delivery |"
            )
            continue
        if issue_number not in delivered_issue_numbers:
            waiting_rows.append(f"| PR #{pr['number']} | Closing PR merge commit is not verified on current main |")
            continue
        if issue_number not in existing:
            sha = (pr.get("merge_commit_sha") or "")[:12]
            merged_rows.append(
                f"| #{issue_number} | #{pr['number']} | Merged {TICK}{sha}{TICK}; {cell(pr.get('title', ''))} |"
            )

    for issue_number, retired_sha in sorted(retired_issue_shas.items()):
        if (issue_number in {item["number"] for item in stage_issues} and issue_number not in existing
                and issue_number not in delivered_issue_numbers):
            merged_rows.append(
                f"| #{issue_number} | — | Retired by maintainer at {TICK}{retired_sha[:12]}{TICK}; "
                "recorded SHA remains an ancestor of current main |"
            )

    def empty(columns: int) -> str:
        return "| *(none)* |" + " |" * (columns - 1)

    return {
        "section-1": "\n".join(review_rows) if review_rows else empty(6),
        "section-2": "\n".join(fix_rows) if fix_rows else empty(5),
        "section-3": "\n".join(ready_rows) if ready_rows else empty(6),
        "section-4": "\n".join(merged_rows) if merged_rows else empty(3),
        "waiting-snapshot": "\n".join(waiting_rows) if waiting_rows else "No waiting or blocked stage deliveries.",
    }


def stage_identity(body: str) -> tuple[str, str]:
    labels = list(re.finditer(r"(?m)^\*\*Stage / Goal Label:\*\* " + TICK + r"?(goal:[a-z0-9.-]+)" + TICK + r"?\s*$", body))
    headings = list(re.finditer(r"(?m)^# Roadmap\s*[—:-]\s*(.+?)\s*$", body))
    if len(labels) != 1 or len(headings) != 1:
        raise ValueError("Roadmap must declare its exact stage goal label and milestone title")
    label, heading = labels[0], headings[0]
    title = heading.group(1).strip()
    if title != label.group(1).removeprefix("goal:"):
        raise ValueError("Roadmap heading and Stage / Goal Label disagree")
    return title, label.group(1)


def goals_stage_identity(path: Path | None = None) -> tuple[str, str]:
    goals_path = path or Path("GOALS.md")
    if not goals_path.is_file():
        raise ValueError("GOALS.md is unavailable; cannot validate the active stage identity")
    goals = goals_path.read_text(encoding="utf-8")
    title = re.search(r"(?im)^## Active Milestone:\s*" + TICK + r"([^\x60]+)" + TICK + r"\s*$", goals)
    label = re.search(r"(?im)^-\s*\*\*Active Milestone Label:\*\*\s*" + TICK + r"(goal:[a-z0-9.-]+)" + TICK + r"\s*$", goals)
    if not title or not label:
        raise ValueError("GOALS.md active milestone title or label is malformed")
    return title.group(1).strip(), label.group(1)


def _bootstrap_review_number(body: str) -> int | None:
    start, end = marker_pair("stage-review")
    if body.count(start) != 1 or body.count(end) != 1 or body.index(start) >= body.index(end):
        raise ValueError("Roadmap stage-review markers are missing, ambiguous or reversed")
    region = body[body.index(start) + len(start):body.index(end)].strip()
    match = re.fullmatch(
        r"\*\*Human Stage Review Issue:\*\*[ \t]+"
        r"(?:none|#([1-9][0-9]*)(?:[ \t]+\(Audit State: "
        r"(?:awaiting-audit|awaiting-approval|invalidated|approved)\))?)",
        region,
    )
    if not match:
        raise ValueError("Roadmap stage-review field is malformed or ambiguous")
    return int(match.group(1)) if match.group(1) else None


def _bootstrap_stage_issues(roadmap: dict[str, Any], goal_label: str,
                            all_issues: list[dict[str, Any]]) -> list[dict[str, Any]]:
    number = roadmap["number"]
    boards = [item for item in all_issues if "pull_request" not in item and item.get("state") == "open"
              and {"roadmap", "stage:active"} <= _labels(item)]
    if (len(boards) != 1 or boards[0]["number"] != number
            or sum(item["number"] == number for item in all_issues) != 1):
        raise ValueError("Active Roadmap identity is missing or ambiguous in issue inventory")
    review_number = _bootstrap_review_number(roadmap.get("body") or "")
    inventory_body = bootstrap_markers(boards[0].get("body") or "")
    if (stage_identity(inventory_body) != stage_identity(roadmap.get("body") or "")
            or _bootstrap_review_number(inventory_body) != review_number
            or milestone_number(boards[0]) != milestone_number(roadmap)):
        raise ValueError("Active Roadmap identity or review link changed during bootstrap")
    stage_issues = [item for item in all_issues if "pull_request" not in item
                    and not _is_meta(item) and goal_label in _labels(item)]
    stage_issues.append(boards[0])
    if review_number is not None:
        reviews = [item for item in all_issues if item["number"] == review_number]
        if (review_number == number or len(reviews) != 1 or "pull_request" in reviews[0]
                or reviews[0].get("state") != "open" or "stage-gate" not in _labels(reviews[0])):
            raise ValueError("Roadmap Stage Review identity is missing, ambiguous or invalid in issue inventory")
        stage_issues.append(reviews[0])
    return stage_issues


def _is_stage_pr(pr: dict[str, Any], goal_label: str, stage_numbers: set[int]) -> bool:
    return goal_label in _labels(pr) or bool(set(linked_issue_numbers(pr.get("body") or "")) & stage_numbers)


def bootstrap_milestone(repo: str, roadmap: dict[str, Any]) -> dict[str, Any]:
    title, goal_label = stage_identity(roadmap.get("body") or "")
    if goals_stage_identity() != (title, goal_label):
        raise ValueError("Roadmap stage identity does not match GOALS.md active milestone")
    milestones = github_api.pages(repo, "milestones?state=all&per_page=100")
    matches = [item for item in milestones if item.get("title") == title]
    if len(matches) > 1:
        raise ValueError(f"Multiple GitHub milestones are named {title!r}")
    if matches and matches[0].get("state") != "open":
        raise ValueError(f"Existing milestone {title!r} is closed; do not reopen automatically")
    target_number = matches[0].get("number") if matches else None
    if matches and (type(target_number) is not int or target_number <= 0):
        raise ValueError("Existing milestone has an invalid number")
    roadmap_milestone = roadmap.get("milestone")
    if roadmap_milestone is not None and (not matches or milestone_number(roadmap) != target_number):
        raise ValueError("Active Roadmap is already assigned to a conflicting milestone")
    all_issues = github_api.pages(repo, "issues?state=all&per_page=100")
    stage_issues = _bootstrap_stage_issues(roadmap, goal_label, all_issues)
    stage_numbers = {item["number"] for item in stage_issues}
    all_prs = github_api.pages(repo, "pulls?state=all&per_page=100")
    stage_prs = [pr for pr in all_prs if _is_stage_pr(pr, goal_label, stage_numbers)]
    stage_pr_numbers = {pr["number"] for pr in stage_prs}
    for kind, inventory, numbers in (
        ("Issue", [item for item in all_issues if "pull_request" not in item], stage_numbers),
        ("PR", all_prs, stage_pr_numbers),
    ):
        for item in inventory:
            current = item.get("milestone")
            if item["number"] in numbers:
                if current is not None and (not matches or milestone_number(item) != target_number):
                    raise ValueError(f"{kind} #{item['number']} already belongs to another milestone")
            elif matches and milestone_number(item) == target_number:
                raise ValueError(f"{kind} #{item['number']} is an unexpected member of the active milestone")

    # Validate the entire membership set before creating a milestone or changing
    # any issue/PR assignment. A retry after a partial network failure converges.
    milestone = matches[0] if matches else github_api.api(
        repo, "milestones", method="POST", fields={"title": title, "state": "open"}
    )
    if not isinstance(milestone, dict) or type(milestone.get("number")) is not int:
        raise ValueError("GitHub did not return a valid milestone after bootstrap")
    for issue in stage_issues:
        if not issue.get("milestone"):
            github_api.gh("issue", "edit", str(issue["number"]), "-R", repo, "--milestone", title)
    for pr in stage_prs:
        if not pr.get("milestone"):
            github_api.gh("pr", "edit", str(pr["number"]), "-R", repo, "--milestone", title)

    refreshed = github_api.api(repo, f"issues/{roadmap['number']}")
    if milestone_number(refreshed) != milestone["number"]:
        raise ValueError("Roadmap milestone assignment could not be verified")
    return milestone


def validate_stage_membership(repo: str, milestone: dict[str, Any], goal_label: str,
                              all_issues: list[dict[str, Any]], all_prs: list[dict[str, Any]]) -> None:
    """Treat the explicit milestone as membership; webhook sync never assigns work."""
    stage_issues = [item for item in all_issues if "pull_request" not in item
                    and milestone_number(item) == milestone["number"]]
    stage_numbers = {item["number"] for item in stage_issues}
    missing_issues = [item["number"] for item in all_issues
                      if "pull_request" not in item and not _is_meta(item)
                      and goal_label in _labels(item) and milestone_number(item) != milestone["number"]]
    if missing_issues:
        raise ValueError("Open stage-goal issues are outside the active milestone: " +
                         ", ".join(f"#{number}" for number in missing_issues))
    for issue in stage_issues:
        if not _is_meta(issue) and goal_label not in _labels(issue):
            raise ValueError(f"Issue #{issue['number']} in the active milestone lacks {goal_label}")
    for pr in all_prs:
        is_stage_pr = _is_stage_pr(pr, goal_label, stage_numbers)
        if milestone_number(pr) == milestone["number"] and not is_stage_pr:
            raise ValueError(f"PR #{pr['number']} in the active milestone lacks stage membership evidence")
        if is_stage_pr and milestone_number(pr) != milestone["number"]:
            raise ValueError(f"PR #{pr['number']} is outside the active stage milestone")


def sync(repo: str, *, bootstrap_current_stage: bool = False, dry_run: bool = False) -> bool:
    boards = [item for item in github_api.pages(repo, "issues?state=open&per_page=100")
              if "pull_request" not in item and {"roadmap", "stage:active"} <= _labels(item)]
    if len(boards) != 1:
        raise ValueError(f"Expected exactly one open active Roadmap, found {len(boards)}")
    roadmap = boards[0]
    body = roadmap.get("body") or ""
    if not required_markers_present(body):
        if not bootstrap_current_stage:
            raise ValueError("Roadmap generated regions are not bootstrapped; explicit manual dispatch required")
        body = bootstrap_markers(body)
    title, goal_label = stage_identity(body)
    if goals_stage_identity() != (title, goal_label):
        raise ValueError("Active Roadmap stage identity does not match GOALS.md")
    main_sha = _main_sha(repo)
    _validate_baseline(body, main_sha)

    milestone = roadmap.get("milestone")
    if bootstrap_current_stage:
        if dry_run:
            raise ValueError("dry-run will not create or assign a GitHub milestone or migrate stage membership")
        milestone = bootstrap_milestone(repo, {**roadmap, "body": body})
        roadmap = github_api.api(repo, f"issues/{roadmap['number']}")
    if not milestone or type(milestone.get("number")) is not int:
        raise ValueError("Active Roadmap has no GitHub Milestone; use explicit workflow_dispatch bootstrap")
    if milestone.get("state") != "open" or milestone.get("title") != title:
        raise ValueError("Roadmap milestone and declared stage identity disagree")

    all_issues = github_api.pages(repo, "issues?state=all&per_page=100")
    all_prs = github_api.pages(repo, "pulls?state=all&per_page=100")
    validate_stage_membership(repo, milestone, goal_label, all_issues, all_prs)
    stage_items = [item for item in all_issues if "pull_request" not in item and milestone_number(item) == milestone["number"]]
    by_number = {item["number"]: item for item in all_issues if "pull_request" not in item}
    mismatched = [item for item in stage_items if item.get("state") == "open" and not _is_meta(item)
                  and goal_label not in _labels(item)]
    if mismatched:
        numbers = ", ".join(f"#{item['number']}" for item in mismatched)
        raise ValueError(f"Milestone contains open work without matching {goal_label}: {numbers}")

    stage_numbers = {item["number"] for item in stage_items}
    for pr in [item for item in all_prs if milestone_number(item) == milestone["number"]
               and item.get("state") == "open"]:
        linked = linked_issue_numbers(pr.get("body") or "")
        linked_issue = by_number.get(linked[0]) if len(linked) == 1 else None
        if (len(linked) == 1 and linked[0] in stage_numbers and linked_issue is not None
                and not _is_meta(linked_issue) and goal_label in _labels(linked_issue)
                and goal_label in _labels(pr) and linked_issue.get("state") == "open"
                and (pr.get("base") or {}).get("ref") == "main"
                and (pr.get("base") or {}).get("sha") == main_sha):
            labels, _ = reconcile_pr_labels(repo, pr, apply=not dry_run)
            pr["labels"] = [{"name": label} for label in sorted(labels)]
    if not dry_run:
        all_issues = github_api.pages(repo, "issues?state=all&per_page=100")
        all_prs = github_api.pages(repo, "pulls?state=all&per_page=100")
        validate_stage_membership(repo, milestone, goal_label, all_issues, all_prs)

    rows = build_rows(repo, milestone["number"], all_issues, all_prs, goal_label=goal_label,
                      existing_merged=existing_section4_issues(body), main_sha=main_sha)
    updated = body
    for key in ("section-1", "section-2", "section-3", "section-4", "waiting-snapshot"):
        updated = replace_region(updated, key, rows[key])
    if updated != body:
        timestamp = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%MZ")
        updated = replace_region(updated, "last-sync", f"**Last Governance Sync (UTC):** {timestamp}")
    if updated == (roadmap.get("body") or ""):
        print("roadmap-sync: no generated state changed; no API write")
        return False
    if _main_sha(repo) != main_sha:
        raise ValueError("Main advanced while Roadmap state was being reconciled; retry on the new exact head")
    if dry_run:
        print(updated)
        return True
    latest_boards = [item for item in github_api.pages(repo, "issues?state=open&per_page=100")
                     if "pull_request" not in item and {"roadmap", "stage:active"} <= _labels(item)]
    if (len(latest_boards) != 1 or latest_boards[0].get("number") != roadmap["number"]
            or latest_boards[0].get("body") != roadmap.get("body")
            or milestone_number(latest_boards[0]) != milestone["number"]):
        raise ValueError("Roadmap body, active identity or milestone changed during reconciliation; retry")
    path = _write_temp(updated)
    github_api.gh("issue", "edit", str(roadmap["number"]), "-R", repo, "--body-file", path)
    print(f"roadmap-sync: updated issue #{roadmap['number']} from milestone {title}")
    return True


def _write_temp(body: str) -> str:
    from pathlib import Path
    import tempfile
    path = Path(tempfile.gettempdir()) / "zen2top-roadmap-sync.md"
    path.write_text(body, encoding="utf-8", newline="")
    return str(path)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bootstrap-current-stage", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    try:
        sync(github_api.repository(), bootstrap_current_stage=args.bootstrap_current_stage, dry_run=args.dry_run)
    except (ValueError, github_api.GitHubError) as error:
        print(f"roadmap-sync: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
