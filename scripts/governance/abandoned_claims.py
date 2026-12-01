"""One-time, owner-dispatched cleanup of exact closed historical reservations.

Open reservations still use ClaimBot's normal /unclaim contract. A closed
item cannot be unclaimed through that contract. Never reopen delivery issues,
forge a claim/review receipt, or remove a current agent's reservation.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import sys
from typing import Any
from urllib.parse import quote

from scripts.gh_ci import claim_command
from scripts.governance import command_queue, github_api, pr_evidence

MANIFEST = Path(__file__).with_name("abandoned_closed_claims.json")


def load_manifest(repo: str) -> list[dict[str, Any]]:
    record = json.loads(MANIFEST.read_text(encoding="utf-8"))
    if not isinstance(record, dict) or set(record) != {"repository", "items"} or record["repository"] != repo:
        raise ValueError("Closed abandonment manifest repository or shape is invalid")
    items = record["items"]
    if not isinstance(items, list) or not items:
        raise ValueError("Closed abandonment manifest is empty or malformed")
    seen = set()
    for item in items:
        if (not isinstance(item, dict) or set(item) != {"number", "label", "label_event", "closed_at", "grant"}
                or type(item["number"]) is not int or item["number"] <= 0 or item["number"] in seen
                or type(item["label_event"]) is not int or item["label_event"] <= 0
                or item["label"] not in {"in progress", "in-progress"}
                or (item["label"] == "in progress" and item["grant"] is not None)
                or (item["label"] == "in-progress" and not isinstance(item["grant"], dict))):
            raise ValueError("Malformed or duplicate closed abandonment entry")
        command_queue._time(item["closed_at"])
        grant = item["grant"]
        if grant is not None:
            if (set(grant) != {"id", "token", "actor", "created_at"}
                    or type(grant["id"]) is not int or grant["id"] <= 0
                    or not isinstance(grant["token"], str) or not isinstance(grant["actor"], str)
                    or not claim_command.COMMAND.fullmatch(f"/unclaim {grant['token']}")
                    or grant["actor"].lower() != repo.split("/", 1)[0].lower()):
                raise ValueError("Malformed closed abandonment grant")
            command_queue._time(grant["created_at"])
        seen.add(item["number"])
    return items


def _marker(entry: dict[str, Any]) -> str:
    return (f"<!-- governance-abandoned-closed: label-event={entry['label_event']} "
            f"grant={(entry['grant'] or {}).get('id', 0)} -->")


def _snapshot(repo: str, entry: dict[str, Any]) -> tuple[str, tuple | None, bool]:
    number, label = entry["number"], entry["label"]
    item = github_api.api(repo, f"issues/{number}")
    if (item.get("number") != number or item.get("state") != "closed"
            or item.get("closed_at") != entry["closed_at"] or "pull_request" in item):
        raise ValueError(f"Closed abandonment item #{number} changed state or identity")
    comments = github_api.comment_pages(repo, number)
    status, claim = pr_evidence._latest_claim_record(comments, "implement")
    receipt = None
    if entry["grant"] is None:
        if status != "none":
            raise ValueError(f"Legacy item #{number} now has a ClaimBot receipt")
    else:
        grant = entry["grant"]
        if (status != "granted" or claim is None or claim.grant_comment_id != grant["id"]
                or claim.token != grant["token"] or claim.actor != grant["actor"]
                or claim.granted_at != command_queue._time(grant["created_at"])):
            raise ValueError(f"Closed item #{number} grant changed or is ambiguous")
        receipt = claim_command.latest_claim(repo, str(number), "implement")
        if not receipt or receipt[0].get("id") != grant["id"]:
            raise ValueError(f"Closed item #{number} exact grant could not be re-read")
    if any(pr_evidence._latest_claim_record(comments, role)[0] != "none" for role in ("review", "fix")):
        raise ValueError(f"Closed issue #{number} has unexpected PR-role receipts")
    events = [event for event in github_api.pages(repo, f"issues/{number}/timeline?per_page=100")
              if event.get("event") in {"labeled", "unlabeled"}
              and (event.get("label") or {}).get("name") == label]
    events.sort(key=lambda event: (command_queue._time(event.get("created_at")), event.get("id", 0)))
    marker = _marker(entry)
    audit_comments = [comment for comment in comments
                      if command_queue._bot_authored(comment) and comment.get("created_at") == comment.get("updated_at")
                      and marker in (comment.get("body") or "")]
    audit = bool(audit_comments)
    present = label in github_api.labels(item)
    if present and events and events[-1].get("id") == entry["label_event"] and events[-1].get("event") == "labeled":
        return "ready", receipt, audit
    if (not present and audit and len(events) >= 2 and events[-2].get("id") == entry["label_event"]
            and events[-2].get("event") == "labeled" and events[-1].get("event") == "unlabeled"
            and (events[-1].get("actor") or {}).get("login") == github_api.GITHUB_ACTIONS_BOT_LOGIN
            and (events[-1].get("actor") or {}).get("id") == github_api.GITHUB_ACTIONS_BOT_ID
            and any(command_queue._time(comment["created_at"]) <= command_queue._time(events[-1]["created_at"])
                    for comment in audit_comments)):
        return "released", receipt, audit
    raise ValueError(f"Closed item #{number} label history changed; owner reconciliation required")


def recover(repo: str, entries: list[dict[str, Any]]) -> None:
    # Validate the entire fixed set before the first write. Revalidate each item
    # again after the audit comment; fail closed if an owner edited live state.
    for entry in entries:
        _snapshot(repo, entry)
    for entry in entries:
        status, _, audit = _snapshot(repo, entry)
        if status == "released":
            continue
        number = entry["number"]
        if not audit:
            github_api.api(repo, f"issues/{number}/comments", method="POST", fields={
                "body": ("Owner-authorized abandonment of the exact historical closed-item reservation. "
                         "This is cleanup, not implementation, review, protected-path approval or stage approval.\n\n"
                         + _marker(entry)),
            })
        status, receipt, audit = _snapshot(repo, entry)
        if status != "ready" or not audit:
            raise ValueError(f"Closed item #{number} changed after abandonment audit")
        if receipt is not None:
            if not claim_command.release_if_unchanged(repo, str(number), "implement", receipt):
                raise ValueError(f"Closed item #{number} exact ClaimBot release failed")
        else:
            # GitHub's remove-label endpoint returns the remaining label array,
            # not an object. Ignore that response and verify the actual timeline
            # and label state below, exactly as for canonical ClaimBot releases.
            github_api.gh("api", "--method", "DELETE",
                          f"repos/{repo}/issues/{number}/labels/{quote(entry['label'], safe='')}")
        if _snapshot(repo, entry)[0] != "released":
            raise ValueError(f"Closed item #{number} release could not be verified")
        print(f"abandoned-claims: released historical closed issue #{number}")


def _require_disabled_auto_merge(repo: str) -> None:
    settings = github_api.api(repo, "")
    if "allow_auto_merge" in settings:
        if settings["allow_auto_merge"] is not False:
            raise ValueError("Maintenance requires disabled Auto-Merge")
        return
    # Restricted installation tokens can omit repository settings from REST.
    # Query the equivalent GraphQL field with the SAME read-only credential.
    # Missing, inaccessible or contradictory data never means disabled.
    owner, name = repo.split("/", 1)
    query = "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){nameWithOwner autoMergeAllowed}}"
    result = json.loads(github_api.gh("api", "graphql", "-f", f"query={query}",
                                      "-f", f"owner={owner}", "-f", f"name={name}"))
    data = result.get("data") if isinstance(result, dict) and not result.get("errors") else None
    repository = data.get("repository") if isinstance(data, dict) else None
    if (not isinstance(repository, dict) or repository.get("nameWithOwner") != repo
            or repository.get("autoMergeAllowed") is not False):
        raise ValueError("Maintenance cannot prove Auto-Merge is disabled")


def preflight(repo: str) -> None:
    if command_queue._current_run_start(repo) is None:
        raise ValueError("Maintenance requires the trusted hosted coordinator")
    run = github_api.api(repo, f"actions/runs/{int(os.environ['GITHUB_RUN_ID'])}")
    owner = repo.split("/", 1)[0].lower()
    if (run.get("event") != "workflow_dispatch"
            or (run.get("actor") or {}).get("login", "").lower() != owner
            or (run.get("triggering_actor") or {}).get("login", "").lower() != owner):
        raise ValueError("Maintenance requires owner dispatch and owner rerun")
    _require_disabled_auto_merge(repo)
    for pr in github_api.pages(repo, "pulls?state=open&per_page=100"):
        number = pr.get("number")
        if type(number) is not int or number <= 0:
            raise ValueError("Malformed open PR inventory")
        current = github_api.api(repo, f"pulls/{number}")
        if current.get("number") != number or current.get("state") != "open" or "auto_merge" not in current or current["auto_merge"] is not None:
            raise ValueError(f"Maintenance cannot prove PR #{number} has no pending native merge")
    command_queue._legacy_cutover(repo)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--preflight", action="store_true", help="validate maintenance without changing any item")
    args = parser.parse_args()
    try:
        repo = github_api.repository()
        preflight(repo)
        if not args.preflight:
            recover(repo, load_manifest(repo))
    except (OSError, ValueError, KeyError, TypeError, AttributeError, github_api.GitHubError) as error:
        print(f"abandoned-claims: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
