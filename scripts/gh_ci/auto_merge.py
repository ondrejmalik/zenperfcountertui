#!/usr/bin/env python3
"""Event-driven private-repo auto-merge queue with session & evergreen-main gates."""
from __future__ import annotations

import argparse
import os
import re
import sys
from typing import Any
from urllib.parse import quote

if __package__:
    from . import config as cfg_mod
    from . import roadmap_sync
else:
    sys.path.insert(0, os.path.dirname(__file__))
    import config as cfg_mod  # type: ignore
    import roadmap_sync  # type: ignore

IMPL_SESSION_RE = re.compile(r"(?im)^(?:Implementation\s+)?Session:\s*`?([A-Za-z0-9_.:-]{4,80})`?")
FIX_SESSION_RE = re.compile(r"(?im)^Fix\s+session:\s*`?([A-Za-z0-9_.:-]{4,80})`?")
VERIFY_VERDICT_RE = re.compile(r"(?im)^Verification:\s*(PASS|CHANGES_REQUESTED)\s*$")
VERIFY_HEAD_RE = re.compile(r"(?im)^Head:\s*`?([0-9a-f]{40})`?\s*$")
VERIFY_SESSION_RE = re.compile(r"(?im)^Session:\s*`?([A-Za-z0-9_.:-]{4,80})`?\s*$")


def collect_author_sessions(pr_body: str, comments: list[dict[str, Any]]) -> set[str]:
    sessions: set[str] = set()
    for m in IMPL_SESSION_RE.finditer(pr_body or ""):
        sessions.add(m.group(1).lower())
    for comment in comments:
        for m in FIX_SESSION_RE.finditer(comment.get("body") or ""):
            sessions.add(m.group(1).lower())
    return sessions


def latest_sync_verified_head(comments: list[dict[str, Any]], current_head: str) -> str | None:
    for comment in reversed(comments):
        if (comment.get("user") or {}).get("login") != "github-actions[bot]":
            continue
        m = cfg_mod.SYNC_MARKER_RE.search(comment.get("body") or "")
        if m and m.group(2).lower() == current_head.lower():
            return m.group(1).lower()
    return None


def check_independent_pass(
    pr_body: str,
    comments: list[dict[str, Any]],
    current_head: str,
) -> tuple[bool, str]:
    author_sessions = collect_author_sessions(pr_body, comments)
    if not author_sessions:
        return False, "PR body missing `Session: <uuid>` (author identity required)."

    synced_from = latest_sync_verified_head(comments, current_head)
    accepted_heads = {current_head.lower()}
    if synced_from:
        accepted_heads.add(synced_from)

    for comment in reversed(comments):
        body = comment.get("body") or ""
        verdict_m = VERIFY_VERDICT_RE.search(body)
        if not verdict_m:
            continue
        if verdict_m.group(1).upper() != "PASS":
            return False, "latest verification verdict is CHANGES_REQUESTED."
        head_m = VERIFY_HEAD_RE.search(body)
        sess_m = VERIFY_SESSION_RE.search(body)
        if not head_m or not sess_m:
            return False, "Verification PASS comment missing `Head:` or `Session:`."
        if head_m.group(1).lower() not in accepted_heads:
            return False, f"Verification PASS head `{head_m.group(1)[:12]}` does not match PR head `{current_head[:12]}`."
        if sess_m.group(1).lower() in author_sessions:
            return False, f"self-verification rejected (`Session` matches author/fix session `{sess_m.group(1)}`)."
        return True, f"PASS by independent session `{sess_m.group(1)[:8]}`"

    return False, "no `Verification: PASS` comment found."


def required_checks_green(repo: str, head_sha: str, required: list[str]) -> tuple[bool, str]:
    data = cfg_mod.api(repo, f"commits/{head_sha}/check-runs?per_page=100")
    runs = data.get("check_runs", []) if isinstance(data, dict) else []
    latest_by_name: dict[str, dict[str, Any]] = {}
    for run in runs:
        name = run.get("name", "")
        prev = latest_by_name.get(name)
        if not prev or int(run.get("id", 0)) > int(prev.get("id", 0)):
            latest_by_name[name] = run
    missing_or_bad: list[str] = []
    for req in required:
        run = latest_by_name.get(req)
        if not run:
            missing_or_bad.append(f"{req}=missing")
        elif run.get("status") != "completed" or run.get("conclusion") != "success":
            missing_or_bad.append(f"{req}={run.get('conclusion') or run.get('status')}")
    if missing_or_bad:
        return False, ", ".join(missing_or_bad)
    return True, "all green"


def process_pr(repo: str, pr_num: int, cfg: dict[str, Any], *, dry_run: bool = False) -> str:
    pr = cfg_mod.api(repo, f"pulls/{pr_num}")
    if pr.get("state") != "open" or pr.get("draft"):
        return "skip:closed-or-draft"

    labels = cfg_mod.label_names(pr)
    if cfg["verified_label"] not in labels:
        return "skip:not-verified"
    if cfg["changes_requested_label"] in labels or cfg["human_review_label"] in labels or cfg["backlog_label"] in labels:
        return "skip:blocked-label"

    head_sha = pr["head"]["sha"]
    base_ref = pr["base"]["ref"]

    # 1. Protected paths gate
    files = [f["filename"] for f in cfg_mod.pages(repo, f"pulls/{pr_num}/files")]
    protected = [f for f in files if cfg_mod.is_protected_path(f, cfg["protected_paths"])]
    if protected:
        if not dry_run:
            cfg_mod.api(repo, f"issues/{pr_num}/labels", method="POST", fields={"labels": [cfg["human_review_label"]]})
            cfg_mod.api(
                repo,
                f"issues/{pr_num}/comments",
                method="POST",
                fields={
                    "body": (
                        "🤖 Agent: AutoMerge | Paused for human merge (`needs-human`): "
                        f"touches protected path(s): {', '.join(f'`{p}`' for p in protected)}."
                    )
                },
            )
        return f"paused:protected({','.join(protected)})"

    # 2. Independent verification gate
    comments = cfg_mod.pages(repo, f"issues/{pr_num}/comments")
    ok_verify, verify_msg = check_independent_pass(pr.get("body") or "", comments, head_sha)
    if not ok_verify:
        return f"wait:verification({verify_msg})"

    # 3. Required CI checks on exact current head
    ok_ci, ci_msg = required_checks_green(repo, head_sha, cfg["required_checks"])
    if not ok_ci:
        return f"wait:ci({ci_msg})"

    # 4. Evergreen main check (conflict / behind / clean)
    mergeable_state = (pr.get("mergeable_state") or "").lower()
    if mergeable_state == "dirty":
        if not dry_run:
            try:
                cfg_mod.api(repo, f"issues/{pr_num}/labels/{quote(cfg['verified_label'], safe='')}", method="DELETE")
            except RuntimeError:
                pass
            cfg_mod.api(
                repo,
                f"issues/{pr_num}/labels",
                method="POST",
                fields={"labels": [cfg["changes_requested_label"]]},
            )
            cfg_mod.api(
                repo,
                f"issues/{pr_num}/comments",
                method="POST",
                fields={"body": "🤖 Agent: AutoMerge | Merge conflict with `main`; please rebase and re-verify."},
            )
        return "blocked:conflict"

    compare = cfg_mod.api(repo, f"compare/{base_ref}...{head_sha}")
    behind_by = int(compare.get("behind_by", 0)) if isinstance(compare, dict) else 0
    if mergeable_state == "behind" or behind_by > 0:
        if not cfg.get("auto_update_behind_branch", True):
            return "wait:behind-main"
        if not dry_run:
            verified_head = latest_sync_verified_head(comments, head_sha) or head_sha
            cfg_mod.api(repo, f"pulls/{pr_num}/update-branch", method="PUT", fields={"expected_head_sha": head_sha})
            refreshed = cfg_mod.api(repo, f"pulls/{pr_num}")
            new_head = refreshed["head"]["sha"]
            if new_head != head_sha:
                cfg_mod.api(
                    repo,
                    f"issues/{pr_num}/comments",
                    method="POST",
                    fields={
                        "body": (
                            f"🤖 Agent: AutoMerge | Updated branch with latest `{base_ref}` to test combined tree.\n\n"
                            f"<!-- auto-merge-sync:verified_head={verified_head} updated_head={new_head} -->"
                        )
                    },
                )
        return "updated:behind-main"

    if pr.get("mergeable") is False:
        return f"wait:not-mergeable({mergeable_state})"

    if not cfg.get("auto_merge_enabled", True):
        return "ready:auto-merge-disabled"

    if not dry_run:
        cfg_mod.gh("pr", "merge", str(pr_num), "-R", repo, "--squash", "--delete-branch")
        # GITHUB_TOKEN merges suppress cascading workflow triggers and can skip auto-closing linked issues.
        for m in cfg_mod.CLOSING_ISSUE_RE.finditer(pr.get("body") or ""):
            issue_num = int(m.group(1))
            try:
                linked = cfg_mod.api(repo, f"issues/{issue_num}")
                if linked and linked.get("state") == "open" and "pull_request" not in linked:
                    cfg_mod.api(
                        repo,
                        f"issues/{issue_num}",
                        method="PATCH",
                        fields={"state": "closed", "state_reason": "completed"},
                    )
            except RuntimeError:
                pass
        roadmap_sync.sync_roadmap(repo, cfg)
    return "merged"


def run(repo: str, pr_number: int | None = None, *, dry_run: bool = False, cfg: dict[str, Any] | None = None) -> int:
    cfg = cfg or cfg_mod.load_config()
    if pr_number is not None:
        outcome = process_pr(repo, pr_number, cfg, dry_run=dry_run)
        print(f"auto_merge: PR #{pr_number} -> {outcome}")
        return 0

    prs = [
        p for p in cfg_mod.pages(repo, "pulls?state=open")
        if not p.get("draft") and cfg["verified_label"] in cfg_mod.label_names(p)
    ]
    for pr in sorted(prs, key=lambda p: p["number"]):
        outcome = process_pr(repo, int(pr["number"]), cfg, dry_run=dry_run)
        print(f"auto_merge: PR #{pr['number']} -> {outcome}")
        if outcome in {"merged", "updated:behind-main"}:
            # Advance one PR at a time so main advances cleanly and triggers the next run.
            break
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=os.environ.get("REPO") or os.environ.get("GITHUB_REPOSITORY"))
    parser.add_argument("--pr", type=int, default=int(os.environ["PR_NUMBER"]) if os.environ.get("PR_NUMBER") else None)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    if not args.repo:
        print("auto_merge: --repo or GITHUB_REPOSITORY required.", file=sys.stderr)
        return 2
    return run(args.repo, args.pr, dry_run=args.dry_run)


if __name__ == "__main__":
    raise SystemExit(main())
