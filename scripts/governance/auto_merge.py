#!/usr/bin/env python3
"""Revalidate and enable Native Auto-Merge for one complete authorized stage batch."""
from __future__ import annotations

import argparse
from datetime import datetime
import hashlib
import json
import os
import re
import subprocess
import sys
from typing import Any

from scripts.governance import github_api, protected_path_review, repo_policy
from scripts.governance.pr_evidence import IMPLEMENTATION_RE, _latest_claim, peer_verification, reservation_status
from scripts.governance.roadmap_sync import (
    BLOCKED_LABELS, closing_issue_numbers, goals_stage_identity, linked_issue_numbers,
    milestone_number, stage_identity, validate_stage_membership,
)

TICK = chr(96)
BATCH = re.compile(
    r"<!-- zen2top-stage-batch: candidate=([0-9a-f]{40}) base=([0-9a-f]{40}) "
    r"branch=([A-Za-z0-9._/-]+) run=(\d+) manifest=([0-9a-f]{64}) command=(\d+) -->"
)
MANIFEST_LINE = re.compile(r"(?m)^PR #(\d+) `?([0-9a-f]{40})`?$")
REVOKE = re.compile(r"\s*/revoke-batch\s+([0-9a-f]{40})\s*")
BLOCKERS = BLOCKED_LABELS | {
    "changes-requested", "needs-review", "do-not-merge", "perf-override-needed", "needs-rebase", "merge-conflict",
}
CLAIM_LABELS = {"in-progress", "review-in-progress", "fix-in-progress"}
REQUIRED_CHECKS = ("verify", "pr-check")
BATCH_STATUS = "stage-batch-authorization"


def trusted_bot(comment: dict[str, Any]) -> bool:
    user = comment.get("user") or {}
    return (user.get("login") == github_api.GITHUB_ACTIONS_BOT_LOGIN and
            user.get("id") == github_api.GITHUB_ACTIONS_BOT_ID)


def owner_command(repo: str, comment: dict[str, Any]) -> bool:
    return ((comment.get("user") or {}).get("login", "").lower() == repo.split("/", 1)[0].lower()
            and comment.get("author_association") == "OWNER"
            and type(comment.get("id")) is int
            and isinstance(comment.get("created_at"), str)
            and comment.get("created_at") == comment.get("updated_at"))


def comment_order(comment: dict[str, Any]) -> tuple[datetime, int]:
    timestamp = datetime.fromisoformat(comment["created_at"].replace("Z", "+00:00"))
    if timestamp.tzinfo is None or type(comment.get("id")) is not int:
        raise ValueError("Comment omitted a timezone-aware timestamp or numeric identity")
    return timestamp, comment["id"]


def current_batch_command(repo: str, comments: list[dict[str, Any]], candidate: str) -> dict[str, Any] | None:
    """A newer authorization supersedes older candidates; a revoked SHA is never reused."""
    authorize = re.compile(r"/authorize-batch\s+([0-9a-f]{40})")
    commands = [(comment_order(c), c, authorize.fullmatch((c.get("body") or "").strip()))
                for c in comments if owner_command(repo, c)]
    authorizations = [entry for entry in commands if entry[2]]
    if not authorizations:
        return None
    _, latest, match = max(authorizations, key=lambda entry: entry[0])
    if match[1] != candidate:
        return None
    revoked_marker = f"<!-- zen2top-stage-batch-revoked: candidate={candidate} -->"
    invalidated_marker = f"<!-- zen2top-stage-batch-invalidated: candidate={candidate} -->"
    for comment in comments:
        revoke = REVOKE.fullmatch((comment.get("body") or "").strip())
        if ((owner_command(repo, comment) and revoke and revoke[1] == candidate)
                or (trusted_bot(comment) and any(marker in (comment.get("body") or "")
                                                for marker in (revoked_marker, invalidated_marker)))):
            return None
    return latest


def _git(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args], capture_output=True, text=True, encoding="utf-8", errors="replace", check=check
    )


def active_roadmap(repo: str) -> dict[str, Any]:
    boards = [item for item in github_api.pages(repo, "issues?state=open&per_page=100")
              if "pull_request" not in item and {"roadmap", "stage:active"} <= github_api.labels(item)]
    if len(boards) != 1:
        raise ValueError(f"Expected one active Roadmap, found {len(boards)}")
    return boards[0]


def load_authorization(repo: str, roadmap: dict[str, Any], *, include_revoked: bool = False) -> dict[str, Any] | None:
    comments = github_api.comment_pages(repo, roadmap["number"])
    authorizations = [comment for comment in comments
                      if trusted_bot(comment)
                      and "<!-- zen2top-stage-batch:" in (comment.get("body") or "")]
    if not authorizations:
        return None
    bot_comment = max(authorizations, key=comment_order)
    markers = list(BATCH.finditer(bot_comment.get("body") or ""))
    if len(markers) != 1:
        raise ValueError("Latest batch authorization marker is malformed or ambiguous")
    marker = markers[0]
    candidate, base, branch, run_id, expected_hash, command_id = marker.groups()
    manifest_pairs = [(int(number), sha) for number, sha in MANIFEST_LINE.findall(bot_comment.get("body") or "")]
    manifest = dict(manifest_pairs)
    canonical = "\n".join(f"{number}:{manifest[number]}" for number in sorted(manifest))
    if not manifest or len(manifest) != len(manifest_pairs) or hashlib.sha256(canonical.encode()).hexdigest() != expected_hash:
        raise ValueError("Latest batch authorization has a missing, duplicate or invalid PR manifest")
    commands = [c for c in comments if c.get("id") == int(command_id) and owner_command(repo, c)
                and re.fullmatch(rf"/authorize-batch\s+{candidate}", (c.get("body") or "").strip())]
    if not include_revoked and (len(commands) != 1 or comment_order(commands[0]) >= comment_order(bot_comment)):
        raise ValueError("Batch marker has no matching original owner /authorize-batch command")
    current = current_batch_command(repo, comments, candidate)
    if not include_revoked and current is None:
        return None
    return {
        "candidate": candidate, "base": base, "branch": branch, "run_id": int(run_id),
        "manifest": manifest, "comment_id": bot_comment["id"], "command_id": int(command_id),
        "created_at": comment_order(bot_comment)[0],
    }


def fetch_prs(repo: str) -> list[dict[str, Any]]:
    """List endpoints omit mergeability and other full PR fields."""
    result = []
    for item in github_api.pages(repo, "pulls?state=all&per_page=100"):
        if item.get("state") == "closed":
            result.append(item)
            continue
        pr = github_api.api(repo, f"pulls/{item['number']}")
        if not isinstance(pr, dict) or pr.get("number") != item["number"]:
            raise github_api.GitHubError("Full PR response is missing or inconsistent")
        result.append(pr)
    return result


def _cleanup_inventory(repo: str) -> tuple[list[dict[str, Any]], list[str]]:
    """Fetch as much PR state as possible while retaining failures for fail-closed cleanup."""
    listed = github_api.pages(repo, "pulls?state=all&per_page=100")
    if not isinstance(listed, list):
        raise github_api.GitHubError("PR cleanup inventory is not a list")
    result: list[dict[str, Any]] = []
    errors: list[str] = []
    seen: set[int] = set()
    for item in listed:
        if (not isinstance(item, dict) or type(item.get("number")) is not int
                or item["number"] <= 0 or item.get("state") not in {"open", "closed"}
                or item["number"] in seen):
            errors.append("PR cleanup inventory contained a malformed or duplicate item")
            continue
        seen.add(item["number"])
        if item["state"] == "closed":
            result.append(item)
            continue
        try:
            full = github_api.api(repo, f"pulls/{item['number']}")
        except Exception as error:
            result.append(item)
            errors.append(f"PR #{item['number']} detail fetch failed: {error}")
            continue
        if (not isinstance(full, dict) or full.get("number") != item["number"]
                or full.get("state") != "open"):
            result.append(item)
            errors.append(f"PR #{item['number']} detail response is missing or inconsistent")
            continue
        result.append(full)
    return result, errors


def conversations_resolved(repo: str, number: int) -> bool:
    owner, name = repo.split("/", 1)
    query = """query($owner:String!, $name:String!, $number:Int!, $endCursor:String) {
      repository(owner:$owner,name:$name) { pullRequest(number:$number) {
        reviewThreads(first:100,after:$endCursor) { nodes { isResolved }
          pageInfo { hasNextPage endCursor } }
      } }
    }"""
    raw = github_api.gh("api", "graphql", "--paginate", "--slurp", "-f", f"query={query}",
                        "-f", f"owner={owner}", "-f", f"name={name}", "-F", f"number={number}")
    pages = json.loads(raw)
    if not isinstance(pages, list) or not pages:
        raise github_api.GitHubError("Missing review conversation pages")
    for index, page in enumerate(pages):
        if page.get("errors"):
            raise github_api.GitHubError("GitHub returned review conversation errors")
        threads = page["data"]["repository"]["pullRequest"]["reviewThreads"]
        nodes = threads["nodes"]
        if not isinstance(nodes, list) or any(node.get("isResolved") is not True for node in nodes):
            return False
        if threads["pageInfo"]["hasNextPage"] is not (index < len(pages) - 1):
            raise github_api.GitHubError("Review conversation pagination is incomplete")
    return True


def publish_status(repo: str, head: str, success: bool) -> None:
    if not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head):
        raise ValueError("Cannot publish batch status without an exact PR head")
    # A shared GitHub Actions App cannot authenticate the workflow that wrote
    # this context. Never publish either a grant or a revocation through that
    # ambiguous producer; until isolation exists the native merge path stays
    # disabled by repository policy.
    identity = github_api.trusted_producer_identity(repo)
    token = github_api.installation_access_token(repo, identity)
    state = "success" if success else "failure"
    description = ("Owner-authorized selected PR; exact candidate and prerequisites passed"
                   if success else "No current merge authorization for this exact PR head")
    latest = github_api.latest_status_results(
        github_api.pages(repo, f"commits/{head}/statuses?per_page=100", token=token)
    )
    previous = latest.get(BATCH_STATUS)
    if (previous and github_api.is_trusted_producer_status(previous, repo, identity=identity)
            and previous.get("state") == state and previous.get("description") == description):
        return
    github_api.api(repo, f"statuses/{head}", method="POST",
                   body={"state": state, "context": BATCH_STATUS, "description": description}, token=token)


def policy_ready(repo: str) -> bool:
    """Read live policy with this trusted workflow's read-only administration scope."""
    # Shared Actions App identity is not a workflow-specific security boundary.
    # Never publish positive merge permission without independently verified isolation.
    try:
        identity = github_api.trusted_producer_identity(repo)
        protection = repo_policy._get_protection(repo)
        settings = github_api.api(repo, "")
        return bool(protection and repo_policy._protection_match(protection, identity["app_id"])
                    and repo_policy._settings_match(settings))
    except Exception:
        return False


def _check_passes(repo: str, head: str) -> tuple[bool, str]:
    latest = github_api.latest_check_results(github_api.check_runs(repo, head))
    failures = []
    for name in REQUIRED_CHECKS:
        run = latest.get(name)
        if run is None:
            failures.append(f"{name} missing")
        elif (run.get("app") or {}).get("id") != github_api.GITHUB_ACTIONS_APP_ID:
            failures.append(f"{name} was produced by an untrusted GitHub App")
        elif run.get("status") != "completed" or run.get("conclusion") != "success":
            failures.append(f"{name}={run.get('conclusion') or run.get('status')}")
    statuses = github_api.latest_status_results(github_api.pages(repo, f"commits/{head}/statuses?per_page=100"))
    protected = statuses.get("protected-path-review")
    if protected is None:
        failures.append("protected-path-review status missing")
    elif not github_api.is_trusted_producer_status(protected, repo):
        failures.append("protected-path-review was produced by an untrusted status creator")
    elif protected.get("state") != "success":
        failures.append(f"protected-path-review={protected.get('state')}")
    return not failures, "; ".join(failures) if failures else "required exact-head checks pass"


def _fetch_candidate(branch: str, expected: str) -> bool:
    fetched = _git("fetch", "--no-tags", "origin", branch, check=False)
    if fetched.returncode != 0:
        return False
    actual = _git("rev-parse", "FETCH_HEAD", check=False)
    return actual.returncode == 0 and actual.stdout.strip() == expected


def _contains(candidate: str, head: str) -> bool:
    return _git("merge-base", "--is-ancestor", head, candidate, check=False).returncode == 0


def candidate_tree_matches(candidate: str, base: str, manifest: dict[int, str]) -> bool:
    """Reconstruct the exact authorized content from base and all PR heads.

    Synthetic commits are local, unreachable objects; no refs or worktree files
    change. A candidate may not add its own conflict resolutions or extra files.
    """
    heads = set(manifest.values())
    if len(heads) != len(manifest):
        return False
    # Reject independent candidate-only commits, including reverted changes.
    # Extra objects may only be integration merge commits with a declared
    # source head as their second parent.
    extras = _git("rev-list", candidate, "--not", base, *sorted(heads), check=False)
    if extras.returncode != 0:
        return False
    extra_shas = extras.stdout.splitlines()
    seen_sources = set()
    for sha in extra_shas:
        parents = _git("show", "-s", "--format=%P", sha, check=False)
        pair = parents.stdout.split()
        if (parents.returncode != 0 or len(pair) != 2 or pair[1] not in heads
                or pair[1] in seen_sources or pair[0] not in {base, *heads, *extra_shas}):
            return False
        seen_sources.add(pair[1])
    current = base
    for _, head in sorted(manifest.items()):
        if not _contains(head, base) or not _contains(candidate, head):
            return False
        merged = _git("merge-tree", "--write-tree", current, head, check=False)
        tree = merged.stdout.splitlines()[0] if merged.stdout else ""
        if merged.returncode != 0 or not re.fullmatch(r"[0-9a-f]{40}", tree):
            return False
        commit = _git("-c", "user.name=Governance", "-c", "user.email=governance@invalid",
                      "commit-tree", tree, "-p", current, "-p", head, "-m", "Candidate proof", check=False)
        current = commit.stdout.strip()
        if commit.returncode != 0 or not re.fullmatch(r"[0-9a-f]{40}", current):
            return False
    expected = _git("rev-parse", f"{current}^{{tree}}", check=False)
    actual = _git("rev-parse", f"{candidate}^{{tree}}", check=False)
    # The integration run must use the trusted CI workflow, even if a candidate
    # contains independently reviewed changes to other protected paths.
    workflow = _git("diff", "--quiet", base, candidate, "--", ".github/workflows/ci.yml", check=False)
    return (expected.returncode == actual.returncode == workflow.returncode == 0
            and expected.stdout.strip() == actual.stdout.strip())


def _main_commits_since(base: str, main_sha: str) -> list[str] | None:
    fetched = _git("fetch", "--no-tags", "origin", "main", check=False)
    if fetched.returncode != 0:
        return None
    known = _git("cat-file", "-e", f"{main_sha}^{{commit}}", check=False)
    if known.returncode != 0:
        return None
    if not _git("merge-base", "--is-ancestor", base, main_sha, check=False).returncode == 0:
        return None
    result = _git("rev-list", "--first-parent", "--reverse", f"{base}..{main_sha}", check=False)
    if result.returncode != 0:
        return None
    return [line for line in result.stdout.splitlines() if line]


def _remove_authorization(repo: str, number: int) -> None:
    fetch_error: Exception | None = None
    try:
        pr = github_api.api(repo, f"pulls/{number}")
    except Exception as error:
        pr = None
        fetch_error = error
    valid_detail = (
        isinstance(pr, dict) and pr.get("number") == number and pr.get("state") in {"open", "closed"}
    )
    if not valid_detail or pr["state"] == "open" and (
        "auto_merge" not in pr or (pr["auto_merge"] is not None and not isinstance(pr["auto_merge"], dict))
        or pr["auto_merge"] is not None
    ):
        # Attempt revocation even when the first detail read is unavailable or
        # malformed. A second fresh read must prove null before the label can
        # be removed; a successful CLI exit alone is not sufficient evidence.
        disable_error: Exception | None = None
        try:
            github_api.gh("pr", "merge", str(number), "--disable-auto", "-R", repo)
        except Exception as error:
            disable_error = error
        try:
            refreshed = github_api.api(repo, f"pulls/{number}")
        except Exception as error:
            detail = f"; initial detail error: {fetch_error}" if fetch_error else ""
            raise github_api.GitHubError(
                f"PR #{number} native Auto-Merge state could not be verified after disable: {error}{detail}"
            ) from error
        if (not isinstance(refreshed, dict) or refreshed.get("number") != number
                or refreshed.get("state") not in {"open", "closed"}):
            raise github_api.GitHubError(f"PR #{number} detail remains malformed after native Auto-Merge disable")
        if refreshed["state"] == "open" and (
            "auto_merge" not in refreshed or refreshed.get("auto_merge") is not None
        ):
            raise github_api.GitHubError(
                f"PR #{number} native Auto-Merge could not be proven disabled"
                + (f": {disable_error}" if disable_error else "")
            ) from disable_error
        pr = refreshed
    elif not valid_detail:
        raise github_api.GitHubError(f"PR #{number} detail is unavailable; authorization cannot be removed")
    labels = github_api.labels(pr)
    if "stage-batch-authorized" in labels:
        github_api.gh("api", "--method", "DELETE",
                      f"repos/{repo}/issues/{number}/labels/stage-batch-authorized")


def implementation_released(repo: str, pr: dict[str, Any], issue: dict[str, Any]) -> bool:
    comments = github_api.comment_pages(repo, issue["number"])
    claim = _latest_claim(comments, "implement")
    return bool(claim and IMPLEMENTATION_RE.findall(pr.get("body") or "") == [claim.token]
                and reservation_status(repo, issue["number"], comments, "implement") == "released")


def _validate_pr(repo: str, pr: dict[str, Any], expected_head: str, auth: dict[str, Any],
                 current_main: str, main_commits: list[str], milestone: dict[str, Any],
                 goal_label: str) -> tuple[bool, str]:
    number = pr["number"]
    labels = github_api.labels(pr)
    head = (pr.get("head") or {}).get("sha")
    if head != expected_head:
        return False, f"PR #{number} head differs from the authorized manifest"
    if pr.get("draft") or (pr.get("base") or {}).get("ref") != "main":
        return False, f"PR #{number} is draft or does not target main"
    if pr.get("state") == "open":
        if (pr.get("base") or {}).get("sha") != current_main:
            return False, f"PR #{number} is not updated to current main {current_main}"
        # A required batch status deliberately blocks a PR before authorization.
        # REST 'blocked' is therefore expected; unknown/conflicting/stale heads
        # are not. Check every other prerequisite and conversation explicitly.
        if pr.get("mergeable") is not True or pr.get("mergeable_state") not in {"clean", "blocked"}:
            return False, f"PR #{number} mergeability is {pr.get('mergeable_state')!r}"
        if not _contains(head, current_main):
            return False, f"PR #{number} does not contain current main; strict protection requires an updated head"
        if not conversations_resolved(repo, number):
            return False, f"PR #{number} has unresolved review conversations"
        if "agent-verified" not in labels:
            return False, f"PR #{number} lacks agent-verified"
        if labels & (BLOCKERS | CLAIM_LABELS):
            return False, f"PR #{number} has active claims or blockers: {', '.join(sorted(labels & (BLOCKERS | CLAIM_LABELS)))}"
    elif pr.get("state") == "closed" and pr.get("merged_at"):
        if pr.get("merge_commit_sha") not in main_commits:
            return False, f"PR #{number} merge commit is not part of this authorized batch's mainline advance"
    else:
        return False, f"PR #{number} is closed without a merge"

    issue_numbers = linked_issue_numbers(pr.get("body") or "")
    closing_numbers = closing_issue_numbers(pr.get("body") or "")
    if len(issue_numbers) != 1 or len(closing_numbers) > 1 or (closing_numbers and closing_numbers[0] != issue_numbers[0]):
        return False, f"PR #{number} must link exactly one stage issue and close at most that issue"
    issue = github_api.api(repo, f"issues/{issue_numbers[0]}")
    if milestone_number(issue) != milestone["number"] or goal_label not in github_api.labels(issue):
        return False, f"PR #{number} linked issue is outside the active stage milestone/goal"
    if pr.get("state") == "open":
        if issue.get("state") != "open":
            return False, f"PR #{number} linked issue is not open"
        issue_labels = github_api.labels(issue)
        if issue_labels & (CLAIM_LABELS | BLOCKERS):
            return False, f"PR #{number} linked issue has active ownership or blocking labels"
        if not implementation_released(repo, pr, issue):
            return False, f"PR #{number} lacks matching implementation grant and release"
    elif closing_numbers and issue.get("state") != "closed":
        return False, f"Merged PR #{number} did not close its linked stage issue"

    checks_ok, checks_detail = _check_passes(repo, head)
    if not checks_ok:
        return False, f"PR #{number}: {checks_detail}"
    comments = github_api.comment_pages(repo, number)
    if pr.get("state") == "open" and reservation_status(repo, number, comments, "fix") not in {"none", "released"}:
        return False, f"PR #{number} still has an unresolved fix reservation"
    evidence = peer_verification(repo, pr, comments=comments)
    if evidence is None:
        return False, f"PR #{number} lacks exact-head independent PASS and ClaimBot release"
    protected_ok, _, protected_detail = protected_path_review.evaluate(repo, pr, comments=comments)
    if not protected_ok:
        return False, f"PR #{number}: {protected_detail}"
    if not _contains(auth["candidate"], head):
        return False, f"candidate does not contain PR #{number} exact head"
    return True, f"PR #{number}: exact head, issue, CI, peer PASS/release and protected-path disposition verified"


def _disable_batch(repo: str, prs: list[dict[str, Any]]) -> None:
    errors = []
    try:
        publisher_ready = repo_policy.trusted_producer_ready(repo) is True
    except Exception:
        publisher_ready = False
    for pr in prs:
        if not isinstance(pr, dict):
            errors.append("PR list contained a malformed item; its authorization cannot be reconciled")
            continue
        base = pr.get("base") if isinstance(pr.get("base"), dict) else {}
        if (publisher_ready and pr.get("state") == "open" and base.get("ref") == "main"):
            try:
                publish_status(repo, (pr.get("head") or {}).get("sha"), False)
            except Exception as error:
                errors.append(f"PR #{pr.get('number', 'unknown')} status: {error}")
        try:
            labels: set[str] | None = github_api.labels(pr)
        except Exception as error:
            labels = None
            errors.append(f"PR #{pr.get('number', 'unknown')} labels: {error}")
        should_reconcile = (
            pr.get("state") == "open" and base.get("ref") == "main"
            or labels is not None and "stage-batch-authorized" in labels
        )
        if should_reconcile:
            try:
                _remove_authorization(repo, pr["number"])
            except Exception as error:
                errors.append(f"PR #{pr.get('number', 'unknown')}: {error}")
    if errors:
        raise github_api.GitHubError("Could not fully disable the stage batch: " + "; ".join(errors))


def disable_batch(repo: str) -> None:
    """Revoke visible batch statuses and native requests without evaluating or enabling anything."""
    prs, inventory_errors = _cleanup_inventory(repo)
    cleanup_error = None
    try:
        _disable_batch(repo, prs)
    except Exception as error:
        cleanup_error = str(error)
    errors = inventory_errors + ([cleanup_error] if cleanup_error else [])
    if errors:
        raise github_api.GitHubError("Could not fully disable the stage batch: " + "; ".join(errors))


def _validated_snapshot(repo: str, all_prs: list[dict[str, Any]]) -> tuple[dict[str, Any], list[dict[str, Any]], str]:
    from scripts.governance import stage_gate

    roadmap = active_roadmap(repo)
    body = roadmap.get("body") or ""
    milestone = roadmap.get("milestone")
    if not isinstance(milestone, dict) or milestone.get("state") != "open":
        raise ValueError("active Roadmap has no open GitHub milestone")
    stage, goal_label = stage_identity(body)
    if goals_stage_identity() != (stage, goal_label) or stage_gate._gate(body) != "active":
        raise ValueError("active stage identity or gate is invalid")
    auth = load_authorization(repo, roadmap)
    if auth is None:
        raise ValueError("no current maintainer-authorized exact-candidate batch exists")
    if stage_gate._candidate_manifest(body) != (
        auth["candidate"], auth["base"], auth["branch"], auth["run_id"], auth["manifest"]
    ):
        raise ValueError("Roadmap candidate manifest changed after authorization")
    current_main = stage_gate._main_sha(repo)
    if current_main != auth["base"]:
        raise ValueError("main advanced; rebuild and reauthorize the remaining batch on the new exact base")
    baseline = stage_gate._baseline_sha(body)
    if not _contains(current_main, baseline):
        raise ValueError("stage baseline is not an ancestor of current main")
    if not _fetch_candidate(auth["branch"], auth["candidate"]):
        raise ValueError("candidate branch is missing or differs from its authorized ref")
    if not stage_gate._candidate_run_passes(repo, auth["run_id"], auth["candidate"], auth["branch"]):
        raise ValueError("trusted hosted integration-candidate workflow is not successful for the exact candidate")
    if not candidate_tree_matches(auth["candidate"], auth["base"], auth["manifest"]):
        raise ValueError("integration candidate tree or trusted workflow differs from the exact PR manifest")
    all_issues = github_api.pages(repo, "issues?state=all&per_page=100")
    validate_stage_membership(repo, milestone, goal_label, all_issues, all_prs)
    manifest = auth["manifest"]
    open_prs = sorted(
        (pr for pr in all_prs if pr.get("state") == "open" and milestone_number(pr) == milestone["number"]
         and pr["number"] in manifest),
        key=lambda pr: pr["number"],
    )
    if {pr["number"] for pr in open_prs} != set(manifest):
        raise ValueError("authorized manifest contains a PR that is no longer open in the active stage")
    details = []
    closing_issues = set()
    for pr in open_prs:
        passed, detail = _validate_pr(repo, pr, manifest[pr["number"]], auth, current_main, [], milestone, goal_label)
        if not passed:
            raise ValueError(detail)
        details.append(detail)
        closing = closing_issue_numbers(pr.get("body") or "")
        if closing:
            if closing[0] in closing_issues:
                raise ValueError(f"multiple PRs close stage issue #{closing[0]}")
            closing_issues.add(closing[0])
    selected = open_prs[0]
    # Commit statuses are SHA-scoped, not PR-scoped. A shared head is ambiguous.
    if sum(pr.get("state") == "open" and (pr.get("base") or {}).get("ref") == "main" and
           (pr.get("head") or {}).get("sha") == manifest[selected["number"]] for pr in all_prs) != 1:
        raise ValueError("selected head is shared by multiple open main PRs")
    return auth, open_prs, "; ".join(details)


def evaluate_batch(repo: str, *, enable: bool = True, mutate: bool = True) -> tuple[bool, str]:
    """Publish a merge permission for at most one strict-base PR.

    Squash merging changes main, so the remaining manifest is no longer
    authorized. A new candidate and owner command are required for each base.
    """
    all_prs = []
    auth = None
    roadmap = None
    evidence_validated = False
    try:
        # Keep a list fallback so a failed full PR fetch can still block heads.
        all_prs = github_api.pages(repo, "pulls?state=all&per_page=100")
        all_prs = fetch_prs(repo)
        roadmap = active_roadmap(repo)
        auth = load_authorization(repo, roadmap, include_revoked=True)
        auth, open_prs, detail = _validated_snapshot(repo, all_prs)
        evidence_validated = True
        if not policy_ready(repo):
            raise ValueError("complete strict branch protection and squash-only Native Auto-Merge policy not verified")
        if not (enable and mutate):
            return True, detail
        selected = open_prs[0]
        selected_number = selected["number"]
        head = auth["manifest"][selected_number]
        # Block every other open head before publishing the one permitted head.
        # Keep manifest labels for nonselected members, but disable any native
        # Auto-Merge requests left from previous reconciliation.
        for pr in all_prs:
            if pr["number"] == selected_number:
                continue
            if pr.get("state") == "open" and (pr.get("base") or {}).get("ref") == "main":
                publish_status(repo, (pr.get("head") or {}).get("sha"), False)
            if (pr.get("state") == "open" and
                    ((pr.get("base") or {}).get("ref") == "main"
                     or "stage-batch-authorized" in github_api.labels(pr))):
                _remove_authorization(repo, pr["number"])
        # Re-fetch all evidence after the blocking writes, including the live
        # command and revocation history. A queued webhook is not authorization.
        all_prs = fetch_prs(repo)
        evidence_validated = False
        final_auth, final_open, _ = _validated_snapshot(repo, all_prs)
        if final_auth != auth or final_open[0]["number"] != selected_number:
            raise ValueError("authorization or selected PR changed during reconciliation")
        if not policy_ready(repo):
            raise ValueError("repository policy changed during reconciliation")
        from scripts.governance import stage_gate
        if stage_gate._main_sha(repo) != auth["base"] or load_authorization(repo, active_roadmap(repo)) != auth:
            raise ValueError("main or authorization changed immediately before publishing merge permission")
        evidence_validated = False
        publish_status(repo, head, True)
        # Status publication is another network boundary. Reload the complete
        # cohort, authorization and revocation history after it and immediately
        # before enabling Native Auto-Merge; a comment arriving during status
        # publication must invalidate this attempt.
        final_auth, final_open, _ = _validated_snapshot(repo, fetch_prs(repo))
        if (final_auth != auth or not final_open or final_open[0]["number"] != selected_number
                or stage_gate._main_sha(repo) != auth["base"]
                or load_authorization(repo, active_roadmap(repo)) != auth
                or not policy_ready(repo)):
            raise ValueError("authorization, revocation, PR evidence or base changed immediately before Auto-Merge enablement")
        evidence_validated = True
        # GitHub's strict protection, required status and match-head guard
        # prevent a head/base update from using this merge attempt.
        github_api.gh("pr", "merge", str(selected_number), "--auto", "--squash",
                      "--match-head-commit", head, "-R", repo)
        return True, f"{detail}; selected PR #{selected_number}; remaining heads blocked until a fresh candidate"
    except Exception as error:
        if mutate:
            cleanup_errors = []
            if auth and roadmap and not evidence_validated and isinstance(error, ValueError):
                marker = f"<!-- zen2top-stage-batch-invalidated: candidate={auth['candidate']} -->"
                try:
                    comments = github_api.comment_pages(repo, roadmap["number"])
                    if not any(trusted_bot(c) and marker in (c.get("body") or "") for c in comments):
                        github_api.api(repo, f"issues/{roadmap['number']}/comments", method="POST",
                                       fields={"body": f"Batch prerequisites changed. Rebuild and reauthorize.\n\n{marker}"})
                except Exception as cleanup:
                    cleanup_errors.append(str(cleanup))
            try:
                publisher_ready = repo_policy.trusted_producer_ready(repo) is True
            except Exception:
                publisher_ready = False
            if auth and publisher_ready:
                # The old commit status can otherwise survive a PR head move.
                for head in set(auth["manifest"].values()):
                    try:
                        publish_status(repo, head, False)
                    except Exception as cleanup:
                        cleanup_errors.append(str(cleanup))
            try:
                disable_batch(repo)
            except Exception as cleanup:
                cleanup_errors.append(str(cleanup))
            if cleanup_errors:
                raise github_api.GitHubError("Batch cleanup failed: " + "; ".join(cleanup_errors)) from error
        if isinstance(error, (KeyError, TypeError, OSError, github_api.GitHubError)):
            raise
        return False, str(error)


def revoke_batch(repo: str, roadmap: dict[str, Any], candidate: str, *,
                 event_comment: dict[str, Any] | None = None, reconcile: bool = True) -> None:
    comments = github_api.comment_pages(repo, roadmap["number"])
    sources = comments + ([event_comment] if event_comment is not None else [])
    if not any(owner_command(repo, comment) and
               REVOKE.fullmatch((comment.get("body") or "").strip()) and
               REVOKE.fullmatch((comment.get("body") or "").strip())[1] == candidate
               for comment in sources):
        raise ValueError("No original live owner revocation command matches this exact candidate")
    marker = f"<!-- zen2top-stage-batch-revoked: candidate={candidate} -->"
    # Persist the denial before attempting cleanup. An API error or a delayed
    # authorization event must never restore permission for a revoked SHA.
    if not any(trusted_bot(comment) and marker in (comment.get("body") or "") for comment in comments):
        github_api.api(repo, f"issues/{roadmap['number']}/comments", method="POST", fields={
            "body": f"Maintainer revoked batch authorization for exact candidate {TICK}{candidate}{TICK}. "
                    f"Merge permission is invalid; reconciliation clears native requests and statuses.\n\n{marker}"
        })
    if reconcile:
        evaluate_batch(repo, enable=False)


def evaluate_and_enable(repo: str, number: int, *, enable: bool = True) -> tuple[bool, str]:
    passed, detail = evaluate_batch(repo, enable=enable, mutate=True)
    return passed, detail if passed else f"PR #{number}: {detail}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pr", type=int, default=None)
    parser.add_argument("--refresh-batch", action="store_true")
    parser.add_argument("--disable-batch", action="store_true",
                        help="revoke existing batch statuses and native requests without evaluating or enabling")
    parser.add_argument("--check-only", action="store_true")
    args = parser.parse_args()
    if args.disable_batch:
        if args.pr or args.refresh_batch or args.check_only:
            parser.error("--disable-batch cannot be combined with --pr, --refresh-batch or --check-only")
        try:
            disable_batch(github_api.repository())
        except (ValueError, KeyError, TypeError, OSError, github_api.GitHubError) as error:
            print(f"auto-merge: {error}", file=sys.stderr)
            return 1
        print("stage-batch-authorization: disabled; no batch was evaluated or enabled")
        return 0
    number = args.pr or int(os.environ.get("PR_NUMBER") or "0")
    try:
        passed, detail = evaluate_batch(
            github_api.repository(), enable=not args.check_only, mutate=not args.check_only,
        )
    except (ValueError, KeyError, github_api.GitHubError, OSError) as error:
        print(f"auto-merge: {error}", file=sys.stderr)
        return 1
    prefix = f"PR #{number}: " if number and not args.refresh_batch else ""
    print(f"stage-batch-authorization: {'PASS' if passed else 'BLOCKED'}: {prefix}{detail}")
    return 0 if passed or not args.check_only else 1


if __name__ == "__main__":
    raise SystemExit(main())
