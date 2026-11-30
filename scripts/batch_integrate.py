#!/usr/bin/env python3
"""Preview integration of peer-verified PRs. The Architect owns merges and stage gates."""
from __future__ import annotations

import argparse
import fnmatch
import json
import os
from pathlib import Path
import re
import subprocess
import sys

if __package__:
    from .gh_ci.claim_command import RECEIPT, RELEASE, claim_receipt
else:
    from gh_ci.claim_command import RECEIPT, RELEASE, claim_receipt

if os.name == "nt":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")

ROOT = Path(__file__).resolve().parents[1]
BLOCKING_LABELS = {
    "needs-human-review",
    "needs-human",
    "needs-review",
    "changes-requested",
    "review-in-progress",
    "fix-in-progress",
    "perf-override-needed",
    "off-goal",
    "blocked",
    "duplicate",
    "do-not-merge",
}
PROTECTED_GLOBS = (
    "GOALS.md",
    "AGENTS.md",
    "docs/ARCHITECT_PROMPT.md",
    "docs/ARCHITECTURE_RULES.md",
    "CONTRIBUTING.md",
    "docs/ROADMAP_TEMPLATE.md",
    ".github/*",
    ".github/**",
    "Jenkinsfile",
    "rust-toolchain.toml",
    "scripts/*",
    "tests/data/ratchet-baseline.json",
    ".cargo/*",
    "Cargo.toml",
    "crates/*/Cargo.toml",
    "pyproject.toml",
    "*.csproj",
    "Directory.Packages.props",
)


def run(cmd: list[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=check,
        encoding="utf-8",
        errors="replace",
    )


def touches_protected(files: list[str]) -> list[str]:
    hits: list[str] = []
    for path in files:
        if any(fnmatch.fnmatch(path, pat) for pat in PROTECTED_GLOBS):
            hits.append(path)
    return hits


def api_pages(repo: str, endpoint: str, key: str | None = None) -> list[dict]:
    pages = json.loads(run(["gh", "api", "--paginate", "--slurp", f"repos/{repo}/{endpoint}"]).stdout)
    return [entry for page in pages for entry in (page[key] if key else page)]


def peer_verification_pass(number: int, head: str, comments: list[dict], events: list[dict]) -> bool:
    """Require a current, closed review interval and its original publication.

    Comments and label events have separate ID spaces and second-resolution
    timestamps. Ambiguous publication/removal ordering is never approval.
    A release receipt alone cannot establish when the label was removed.
    """
    receipts = []
    for comment in sorted(comments, key=lambda c: (c["created_at"], c["id"])):
        if comment["user"]["login"] != "github-actions[bot]":
            continue
        match = claim_receipt(comment["body"])
        if match and match[1] in {"review", "fix"}:
            receipts.append((comment, match))
    if len(receipts) < 2:
        return False
    (grant, granted), (release, released) = receipts[-2:]
    identity = granted.groups()
    if (granted.re is not RECEIPT or released.re is not RELEASE
            or identity != released.groups()[:5] or granted[1] != "review"
            or granted[4] != str(number) or granted[5] != head
            or released[6] != str(grant["id"])
            or any(c["created_at"] != c["updated_at"] for c in (grant, release))):
        return False

    # Any manual removal/re-addition or superseding review/fix reservation
    # breaks the interval, even if the old claim comment still exists.
    transitions = sorted((event for event in events
                          if event["event"] in {"labeled", "unlabeled"}
                          and event["label"]["name"] in {"review-in-progress", "fix-in-progress"}),
                         key=lambda event: (event["created_at"], event["id"]))
    if len(transitions) < 2:
        return False
    added, removed = transitions[-2:]
    start, end = added["created_at"], removed["created_at"]
    if (added["event"] != "labeled" or removed["event"] != "unlabeled"
            or any(event["label"]["name"] != "review-in-progress"
                   or event["actor"]["login"] != "github-actions[bot]" for event in (added, removed))
            or not start <= grant["created_at"] < end <= release["created_at"]
            or (len(transitions) > 2 and transitions[-3]["created_at"] == start)):
        return False

    # A same-token, same-head renewal is still the same reservation. Walk
    # back through its grants, stopping at any different receipt or interval.
    first_grant = grant["created_at"]
    for earlier, match in reversed(receipts[:-2]):
        if earlier["created_at"] < start or match.re is not RECEIPT or match.groups() != identity:
            break
        if earlier["created_at"] != earlier["updated_at"]:
            return False
        first_grant = earlier["created_at"]

    # Use the latest structured decision by this session in the interval.
    # Deleting or editing a PASS into a withdrawal leaves no usable PASS.
    decisions = []
    for comment in comments:
        if (comment["user"]["login"].lower() != granted[3].lower()
                or not first_grant < comment["created_at"] < end):
            continue
        lines = comment["body"].splitlines()
        if len(lines) < 3 or not re.fullmatch(r"🤖 Agent: Peer Verifier \| .+", lines[0]):
            continue
        sessions = [line for line in lines if line.startswith("Session:")]
        if sessions != [f"Session: {granted[2]}"]:
            continue
        decisions.append(comment)
    if not decisions:
        return False
    decision = max(decisions, key=lambda c: (c["created_at"], c["id"]))
    lines = decision["body"].splitlines()
    return (decision["created_at"] <= decision["updated_at"] < end
            and lines[1:3] == ["Verification: PASS", f"Head: {head}"]
            and sum(line.startswith("Verification:") for line in lines) == 1
            and sum(line.startswith("Head:") for line in lines) == 1)


def required_checks_pass(repo: str, head: str) -> bool:
    # Workflow run_number orders distinct runs even when their timestamps
    # coincide. run_attempt identifies a rerun of that same run. Completion
    # time is not creation order, and REST check-runs filter=latest can
    # still return old runs from distinct check suites.
    for workflow, name, event, job in (("ci.yml", "checks", "pull_request", "verify"),
                                      ("pr-check.yml", "pr-check", "pull_request", "pr-check"),
                                      ("overlap-note.yml", "overlap-note", "pull_request", None),
                                      ("pr-labels.yml", "pr-labels", "pull_request_target", None)):
        runs = api_pages(repo, f"actions/workflows/{workflow}/runs?head_sha={head}&event={event}&per_page=100",
                         "workflow_runs")
        matching = [entry for entry in runs if entry["head_sha"] == head
                    and entry["path"] == f".github/workflows/{workflow}"
                    and entry["name"] == name and entry["event"] == event]
        if not matching:
            if job is not None:
                return False
            continue
        order = max((entry["run_number"], entry["run_attempt"]) for entry in matching)
        newest = [entry for entry in matching if (entry["run_number"], entry["run_attempt"]) == order]
        if len(newest) != 1:
            return False
        latest = newest[0]
        if latest["status"] != "completed":
            return False
        if job is None:
            # Optional repository PR checks need not exist, but their latest
            # actual failures must not be concealed by an older success.
            if latest["conclusion"] not in {"success", "skipped", "neutral"}:
                return False
            continue
        if latest["conclusion"] != "success":
            return False
        jobs = api_pages(repo, f"actions/runs/{latest['id']}/attempts/{latest['run_attempt']}/jobs?per_page=100", "jobs")
        required = [entry for entry in jobs if entry["name"] == job]
        if len(required) != 1:
            return False
        check = required[0]
        if (check["head_sha"] != head or check["run_id"] != latest["id"]
                or check["run_attempt"] != latest["run_attempt"]
                or check["status"] != "completed" or check["conclusion"] != "success"):
            return False
    return True


def fetch_eligible_prs(goal_label: str) -> list[dict]:
    repo = json.loads(run(["gh", "repo", "view", "--json", "nameWithOwner"]).stdout)["nameWithOwner"]
    raw = run([
        "gh", "pr", "list", "--repo", repo, "--state", "open",
        "--label", "agent-verified",
        "--label", goal_label,
        "--json", "number,title,headRefOid,labels,files,isDraft,body",
    ]).stdout
    prs = json.loads(raw) if raw.strip() else []
    eligible: list[dict] = []
    for pr in prs:
        labels = {lbl["name"] for lbl in pr.get("labels", [])}
        if pr["isDraft"] or labels & BLOCKING_LABELS or not {"agent-verified", goal_label} <= labels:
            continue
        files = [f["path"] for f in pr.get("files", [])]
        if touches_protected(files):
            print(f"Skipping PR #{pr['number']}: touches protected/Tier-2 path(s); requires human review.")
            continue
        number, head = pr["number"], pr["headRefOid"]
        if not required_checks_pass(repo, head):
            continue
        events = api_pages(repo, f"issues/{number}/events?per_page=100")
        comments = api_pages(repo, f"issues/{number}/comments?per_page=100")
        if not peer_verification_pass(number, head, comments, events):
            continue
        eligible.append(pr)
    return sorted(eligible, key=lambda p: p["number"])


def test_subset(prs: list[dict], base_sha: str) -> tuple[bool, str]:
    run(["git", "checkout", "-B", "agent-batch-integration", base_sha])
    for pr in prs:
        num = pr["number"]
        run(["git", "fetch", "origin", f"+pull/{num}/head:refs/batch/pr-{num}"])
        actual_head = run(["git", "rev-parse", f"refs/batch/pr-{num}"]).stdout.strip()
        if actual_head != pr["headRefOid"]:
            return False, f"PR #{num} changed after selection."
        merge = run(["git", "merge", "--no-ff", "--no-edit", actual_head], check=False)
        if merge.returncode != 0:
            run(["git", "merge", "--abort"], check=False)
            return False, f"Merge conflict integrating PR #{num}:\n{merge.stderr}"
    ci = run([sys.executable, "scripts/ci.py", "all"], check=False)
    if ci.returncode != 0:
        tail = "\n".join((ci.stdout + "\n" + ci.stderr).splitlines()[-30:])
        return False, f"Combined batch CI failed:\n{tail}"
    return True, "ok"


def isolate_passing_subset(prs: list[dict], base_sha: str) -> list[dict]:
    if not prs:
        return []
    ok, log = test_subset(prs, base_sha)
    if ok:
        return prs
    if len(prs) == 1:
        print(f"PR #{prs[0]['number']} did not integrate: {log}")
        return []
    mid = len(prs) // 2
    left = isolate_passing_subset(prs[:mid], base_sha)
    right = isolate_passing_subset(prs[mid:], base_sha)
    if not left or not right:
        return left or right
    combined = left + right
    # The full set has already failed. Only test a strictly smaller candidate.
    if len(combined) < len(prs):
        ok, log = test_subset(combined, base_sha)
        if ok:
            return combined
    print(f"Combined subset {[p['number'] for p in combined]} failed; "
          f"keeping verified left subset {[p['number'] for p in left]}: {log}")
    return left


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--goal-label", required=True, help="Active goal label from GOALS.md (e.g. goal:v0.1-foundation)")
    parser.add_argument("--dry-run", action="store_true", required=True, help="Test the batch in a disposable checkout")
    args = parser.parse_args()

    if run(["git", "status", "--porcelain"]).stdout.strip():
        parser.error("Use a clean, disposable checkout for the integration branch.")
    run(["git", "fetch", "origin", "main"])
    base_sha = run(["git", "rev-parse", "--verify", "origin/main^{commit}"]).stdout.strip()
    candidates = fetch_eligible_prs(args.goal_label)
    if not candidates:
        print(f"batch_integrate: no eligible agent-verified PRs for {args.goal_label}.")
        return 0

    print(f"batch_integrate: testing batch {[p['number'] for p in candidates]} on {base_sha}...")
    passing = isolate_passing_subset(candidates, base_sha)
    print(f"batch_integrate: verified passing subset = {[p['number'] for p in passing]}")
    for pr in passing:
        print(f"  PR #{pr['number']}: {pr['headRefOid']}")

    return 0 if len(passing) == len(candidates) else 1


if __name__ == "__main__":
    raise SystemExit(main())
