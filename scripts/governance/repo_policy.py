#!/usr/bin/env python3
"""Dry-run and safely install complete main-branch protection before enabling Native Auto-Merge."""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
from typing import Any

from scripts.governance import github_api, protected_path_review

REQUIRED_CONTEXTS = ("verify", "pr-check", "protected-path-review", "stage-batch-authorization")
TRUSTED_APP_ID = github_api.GITHUB_ACTIONS_APP_ID
REPOSITORY_SETTINGS = {
    "allow_auto_merge": True,
    "allow_squash_merge": True,
    "allow_merge_commit": False,
    "allow_rebase_merge": False,
    "delete_branch_on_merge": True,
}
# Keep GITHUB_TOKEN read-only by default and prevent workflow tokens approving
# pull requests. This endpoint is read with the App's Actions:read token and
# written only by an explicitly invoked local owner setup.
ACTIONS_WORKFLOW_POLICY = {
    "default_workflow_permissions": "read",
    "can_approve_pull_request_reviews": False,
}
BRANCH_PROTECTION = {
    "required_status_checks": {
        "strict": True,
        "checks": [{"context": name, "app_id": TRUSTED_APP_ID} for name in REQUIRED_CONTEXTS],
    },
    "enforce_admins": {"enabled": True},
    # PR-controlled workflow YAML can otherwise redefine Actions-App checks;
    # require a CODEOWNER approval for protected .github/ and scripts/ changes.
    "required_pull_request_reviews": {
        "required_approving_review_count": 1,
        "dismiss_stale_reviews": True,
        "require_code_owner_reviews": True,
        "require_last_push_approval": False,
    },
    "restrictions": None,
    "allow_force_pushes": {"enabled": False},
    "allow_deletions": {"enabled": False},
    "required_conversation_resolution": {"enabled": True},
    "lock_branch": {"enabled": False},
    "allow_fork_syncing": {"enabled": True},
}


def _expected_protection(status_app_id: int) -> dict[str, Any]:
    if type(status_app_id) is not int or status_app_id <= 0:
        raise ValueError("Status App ID must be a positive integer")
    expected = {**BRANCH_PROTECTION}
    expected["required_status_checks"] = {
        "strict": True,
        "checks": [
            {"context": name, "app_id": TRUSTED_APP_ID if name in {"verify", "pr-check"} else status_app_id}
            for name in REQUIRED_CONTEXTS
        ],
    }
    return expected


def _protection_payload(status_app_id: int) -> dict[str, Any]:
    """REST PUT takes booleans; commit-status contexts bind to the dedicated App."""
    expected = _expected_protection(status_app_id)
    return _protection_payload_for(expected)


def _bootstrap_protection() -> dict[str, Any]:
    """Temporary pre-App policy: only Actions CI plus one CODEOWNER approval."""
    expected = {**BRANCH_PROTECTION}
    expected["required_status_checks"] = {
        "strict": True,
        "checks": [{"context": name, "app_id": TRUSTED_APP_ID} for name in ("verify", "pr-check")],
    }
    expected["required_pull_request_reviews"] = {
        "required_approving_review_count": 1,
        "dismiss_stale_reviews": True,
        "require_code_owner_reviews": True,
        "require_last_push_approval": False,
    }
    return expected


def _protection_payload_for(expected: dict[str, Any]) -> dict[str, Any]:
    result = {
        key: value["enabled"] if isinstance(value, dict) and set(value) == {"enabled"} else value
        for key, value in expected.items()
    }
    result["required_status_checks"] = {**result["required_status_checks"], "contexts": []}
    return result


def _bootstrap_protection_payload() -> dict[str, Any]:
    return _protection_payload_for(_bootstrap_protection())


def _app_read_token(repo: str, token: str | None) -> str | None:
    if token is not None:
        return token
    if os.environ.get("GITHUB_ACTIONS", "").lower() == "true":
        # Hosted jobs must use the dedicated App's Administration:read token.
        # GITHUB_TOKEN has no administration:read workflow permission.
        _, token = github_api.trusted_producer_session(repo)
    return token


def _active_rulesets(repo: str, token: str | None = None) -> list[dict[str, Any]]:
    token = _app_read_token(repo, token)
    rulesets = github_api.pages(repo, "rulesets?includes_parents=true&per_page=100", token=token)
    if any(type(item.get("id")) is not int or item.get("target") not in {"branch", "tag", "push"}
           or item.get("enforcement") not in {"active", "disabled", "evaluate"} for item in rulesets):
        raise ValueError("Malformed repository ruleset response; cannot verify main protection")
    return [item for item in rulesets
            if item["enforcement"] == "active" and item["target"] in {"branch", "push"}]


def _get_protection(repo: str, token: str | None = None) -> dict[str, Any] | None:
    hosted = token is None and os.environ.get("GITHUB_ACTIONS", "").lower() == "true"
    token = _app_read_token(repo, token)
    if hosted and not _workflow_permissions_match(_get_workflow_permissions(repo, token)):
        raise ValueError(
            "Repository workflow token policy is not read-only/no-approval; merge authorization is disabled"
        )
    try:
        value = github_api.api(repo, "branches/main/protection", token=token)
    except github_api.GitHubError as error:
        if "HTTP 404" in str(error):
            # The App token has already proven Administration:read. A 404
            # therefore means main has no classic protection. Local owner
            # setup still verifies the branch through its own gh credentials.
            if token is not None:
                return None
            # A hidden/unauthorized protection endpoint also returns 404.
            # Only a positively identified unprotected main permits creation.
            branch = github_api.api(repo, "branches/main")
            if branch.get("name") == "main" and branch.get("protected") is False:
                return None
            raise ValueError("Cannot establish that main is unprotected after protection API returned 404") from error
        raise
    if not isinstance(value, dict) or not value:
        raise ValueError("Malformed main branch protection response")
    return value


def _check_contexts(repo: str, pr_number: int, *,
                    producer_identity: dict[str, Any] | None = None) -> tuple[bool, str]:
    try:
        producer = producer_identity or github_api.configured_producer_identity(repo)
    except (ValueError, KeyError, TypeError, AttributeError, OSError, github_api.GitHubError) as error:
        return False, f"dedicated status producer is not ready: {error}"
    if producer.get("main_protected") is not True:
        return False, "main is not protected; exact bootstrap branch protection is required first"
    pr = github_api.api(repo, f"pulls/{pr_number}")
    head = (pr.get("head") or {}).get("sha")
    if (pr.get("number") != pr_number or pr.get("state") != "open" or pr.get("draft") is not False
            or (pr.get("base") or {}).get("ref") != "main" or
            ((pr.get("base") or {}).get("repo") or {}).get("full_name", "").lower() != repo.lower() or
            not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head)):
        return False, "verification PR has no exact head SHA"
    latest = github_api.latest_check_results(github_api.check_runs(repo, head))
    statuses = github_api.latest_status_results(github_api.pages(repo, f"commits/{head}/statuses?per_page=100"))
    missing = [name for name in ("verify", "pr-check") if name not in latest]
    for name in ("protected-path-review", "stage-batch-authorization"):
        if name not in statuses:
            missing.append(name)
    if missing:
        return False, "required check contexts have not all been observed: " + ", ".join(missing)
    for name in ("verify", "pr-check"):
        run = latest[name]
        if ((run.get("app") or {}).get("id") != TRUSTED_APP_ID or run.get("status") != "completed" or
                run.get("conclusion") != "success"):
            return False, f"verification PR exact-head check {name} is not successful"
    if not github_api.is_trusted_producer_status(statuses["protected-path-review"], repo, identity=producer):
        return False, "verification PR protected-path-review status was produced by an untrusted app"
    if not github_api.is_trusted_producer_status(statuses["stage-batch-authorization"], repo, identity=producer):
        return False, "verification PR stage-batch-authorization status was produced by an untrusted app"
    if statuses["protected-path-review"].get("state") != "success":
        return False, "verification PR exact-head protected-path-review status is not successful"
    if statuses["stage-batch-authorization"].get("state") != "failure":
        return False, "verification PR batch authorization must be blocked before enabling Native Auto-Merge"
    passed, _, detail = protected_path_review.evaluate(repo, pr, producer_identity=producer)
    if not passed:
        return False, f"verification PR protected-path disposition changed: {detail}"
    fresh = github_api.api(repo, f"pulls/{pr_number}")
    if (fresh.get("number") != pr_number or fresh.get("state") != "open" or fresh.get("draft") is not False or
            fresh.get("head") != pr.get("head") or fresh.get("base") != pr.get("base")):
        return False, "verification PR head or base changed while checking required contexts"
    return True, f"all required contexts observed on PR #{pr_number} exact head {head}"


def _check_bootstrap_contexts(repo: str, pr_number: int) -> tuple[bool, str]:
    """Prove both temporary Actions contexts exist before installing bootstrap protection."""
    pr = github_api.api(repo, f"pulls/{pr_number}")
    base = pr.get("base") if isinstance(pr.get("base"), dict) else {}
    head_info = pr.get("head") if isinstance(pr.get("head"), dict) else {}
    head = head_info.get("sha")
    base_repo = base.get("repo") if isinstance(base.get("repo"), dict) else {}
    if (pr.get("number") != pr_number or pr.get("state") != "open"
            or base.get("ref") != "main" or (base_repo.get("full_name") or "").lower() != repo.lower()
            or not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head)):
        return False, "bootstrap verification PR must be open, target this repository's main, and have an exact head"
    latest = github_api.latest_check_results(github_api.check_runs(repo, head))
    for name in ("verify", "pr-check"):
        run = latest.get(name)
        if (not isinstance(run, dict) or run.get("head_sha") != head
                or (run.get("app") or {}).get("id") != TRUSTED_APP_ID
                or run.get("status") != "completed" or run.get("conclusion") != "success"):
            return False, f"bootstrap required context {name} is missing or not successful on exact PR head {head}"
    fresh = github_api.api(repo, f"pulls/{pr_number}")
    if (fresh.get("number") != pr_number or fresh.get("state") != "open"
            or fresh.get("head") != pr.get("head") or fresh.get("base") != pr.get("base")):
        return False, "bootstrap verification PR head or base changed while checking required contexts"
    return True, f"bootstrap verify and pr-check contexts exist on PR #{pr_number} exact head {head}"


def _settings_match(repo_data: dict[str, Any]) -> bool:
    return isinstance(repo_data, dict) and all(repo_data.get(key) is value for key, value in REPOSITORY_SETTINGS.items())


def _get_workflow_permissions(repo: str, token: str | None = None) -> dict[str, Any]:
    token = _app_read_token(repo, token)
    value = github_api.api(repo, "actions/permissions/workflow", token=token)
    if (not isinstance(value, dict)
            or value.get("default_workflow_permissions") not in {"read", "write"}
            or type(value.get("can_approve_pull_request_reviews")) is not bool):
        raise ValueError("GitHub Actions workflow permission response is malformed")
    return value


def _workflow_permissions_match(actual: dict[str, Any]) -> bool:
    return isinstance(actual, dict) and all(
        actual.get(key) is value if type(value) is bool else actual.get(key) == value
        for key, value in ACTIONS_WORKFLOW_POLICY.items()
    )


def _ensure_workflow_permissions(repo: str, token: str | None, *, apply: bool) -> dict[str, Any]:
    actual = _get_workflow_permissions(repo, token)
    if apply and not _workflow_permissions_match(actual):
        # This write uses the local owner's gh authentication. The dedicated
        # App deliberately has Actions:read only and cannot change this policy.
        github_api.api(repo, "actions/permissions/workflow", method="PUT", body=ACTIONS_WORKFLOW_POLICY)
        actual = _get_workflow_permissions(repo, token)
        if not _workflow_permissions_match(actual):
            raise ValueError("GitHub Actions workflow permissions did not converge to read-only/no-approval policy")
    return actual


def _protection_matches(actual: dict[str, Any], expected_policy: dict[str, Any]) -> bool:
    if not isinstance(actual, dict):
        return False
    checks = actual.get("required_status_checks") or {}
    expected_checks = expected_policy["required_status_checks"]
    if not isinstance(checks, dict) or checks.get("strict") is not True:
        return False
    actual_checks = checks.get("checks")
    expected_checks_list = expected_checks.get("checks") or []
    if not isinstance(actual_checks, list) or any(
        not isinstance(item, dict) or not isinstance(item.get("context"), str) or
        type(item.get("app_id")) is not int for item in actual_checks
    ):
        return False
    normalized_actual = sorted(
        (item["context"], item["app_id"]) for item in actual_checks
    )
    normalized_expected = sorted((item["context"], item["app_id"]) for item in expected_checks_list)
    contexts = checks.get("contexts", [])
    expected_contexts = {item["context"] for item in expected_checks_list}
    if (not isinstance(contexts, list) or any(not isinstance(value, str) for value in contexts)
            or len(contexts) != len(set(contexts))
            or normalized_actual != normalized_expected or set(contexts) not in (set(), expected_contexts)):
        return False
    for key in ("enforce_admins", "allow_force_pushes", "allow_deletions", "required_conversation_resolution", "lock_branch",
                "allow_fork_syncing"):
        expected = expected_policy[key]
        current = actual.get(key)
        if isinstance(current, dict):
            current_value = current.get("enabled")
        else:
            return False
        if current_value is not expected["enabled"]:
            return False
    reviews = actual.get("required_pull_request_reviews") or {}
    if not isinstance(reviews, dict):
        return False
    expected_reviews = expected_policy["required_pull_request_reviews"]
    for key, value in expected_reviews.items():
        current = reviews.get(key)
        if type(current) is not type(value) or current != value:
            return False
    bypass = reviews.get("bypass_pull_request_allowances", {})
    if not isinstance(bypass, dict) or any(
        not isinstance(bypass.get(key, []), list) or bypass.get(key, []) for key in ("users", "teams", "apps")
    ) or set(bypass) - {"users", "teams", "apps", "url", "users_url", "teams_url", "apps_url"}:
        return False
    if actual.get("restrictions") is not None:
        return False
    return True


def _protection_match(actual: dict[str, Any], status_app_id: int = TRUSTED_APP_ID) -> bool:
    try:
        return _protection_matches(actual, _expected_protection(status_app_id))
    except (ValueError, KeyError, TypeError):
        return False


def _bootstrap_protection_match(actual: dict[str, Any]) -> bool:
    return _protection_matches(actual, _bootstrap_protection())


def _review_requirements_at_least_as_strict(candidate: dict[str, Any], baseline: dict[str, Any]) -> bool:
    """Return whether an upgrade preserves or strengthens every review safeguard."""
    if not isinstance(candidate, dict) or not isinstance(baseline, dict):
        return False
    count = candidate.get("required_approving_review_count")
    baseline_count = baseline.get("required_approving_review_count")
    if (type(count) is not int or type(baseline_count) is not int
            or count < 0 or baseline_count < 0 or count < baseline_count):
        return False
    # Enabling these controls adds a review safeguard; disabling an enabled
    # bootstrap control would make the final policy weaker.
    for key in ("dismiss_stale_reviews", "require_code_owner_reviews", "require_last_push_approval"):
        current = candidate.get(key)
        previous = baseline.get(key)
        if type(current) is not bool or type(previous) is not bool or (previous and not current):
            return False
    return True


def trusted_producer_ready(repo: str) -> bool:
    """Verify the publisher identity needed for trusted status writes/revocations."""
    try:
        github_api.trusted_producer_identity(repo)
        return True
    except (ValueError, KeyError, TypeError, AttributeError, OSError, github_api.GitHubError) as error:
        expected_workflow = f"{repo}/.github/workflows/governance-status-publisher.yml@refs/heads/main"
        if (os.environ.get("GITHUB_ACTIONS", "").lower() == "true"
                and os.environ.get("GITHUB_REF") == "refs/heads/main"
                and os.environ.get("GITHUB_WORKFLOW_REF", "").lower() == expected_workflow.lower()):
            print(
                "repo-policy: dedicated App status credentials/scopes are unavailable; failure-status revocation "
                f"was not performed and requires manual review: {error}",
                file=sys.stderr,
            )
        return False


def trusted_producer_policy_ready(repo: str) -> bool:
    """Verify the status publisher and repository-wide GITHUB_TOKEN policy."""
    try:
        _, token = github_api.trusted_producer_session(repo)
        return _workflow_permissions_match(_get_workflow_permissions(repo, token))
    except (ValueError, KeyError, TypeError, AttributeError, OSError, github_api.GitHubError):
        return False


def _disable_auto_merge(repo: str) -> None:
    try:
        github_api.api(repo, "", method="PATCH", body={"allow_auto_merge": False})
        if github_api.api(repo, "").get("allow_auto_merge") is not False:
            raise ValueError("GitHub did not confirm Auto-Merge was disabled")
    except (ValueError, github_api.GitHubError) as error:
        raise ValueError(
            "Cannot verify Auto-Merge is disabled. The owner must disable Settings > General > "
            "Pull Requests > Allow auto-merge manually before proceeding."
        ) from error


def emergency_disable_merges(repo: str) -> dict[str, bool]:
    """Owner-operated outage brake; needs local repo admin, never an Actions secret."""
    if os.environ.get("GITHUB_ACTIONS", "").lower() == "true":
        raise ValueError("Emergency merge disable is a local repository-admin action, not a hosted workflow operation")
    disabled = {
        "allow_auto_merge": False,
        "allow_squash_merge": False,
        "allow_merge_commit": False,
        "allow_rebase_merge": False,
    }
    current = github_api.api(repo, "")
    permissions = current.get("permissions")
    if not isinstance(permissions, dict) or permissions.get("admin") is not True:
        raise ValueError("Emergency merge disable requires verified local repository Administration permission")
    if any(type(current.get(key)) is not bool for key in disabled):
        raise ValueError("Repository response omitted a merge setting; cannot establish the emergency brake")
    if any(current[key] is not False for key in disabled):
        github_api.api(repo, "", method="PATCH", body=disabled)
    readback = github_api.api(repo, "")
    if any(readback.get(key) is not False for key in disabled):
        raise ValueError("Emergency merge brake did not converge; disable every merge method in repository settings")
    print(json.dumps({"emergency_merge_brake": "enabled", "settings": disabled}, indent=2, sort_keys=True))
    return disabled


def configure(repo: str, *, apply: bool = False, verify_pr: int | None = None) -> dict[str, Any]:
    # Hosted workflows must not receive repository-wide Administration secrets.
    if apply and os.environ.get("GITHUB_ACTIONS", "").lower() == "true":
        raise ValueError("Hosted policy apply is disabled; the repository owner must use local setup")
    repo_data = github_api.api(repo, "")
    if any(type(repo_data.get(key)) is not bool for key in REPOSITORY_SETTINGS):
        raise ValueError("Repository response omitted a boolean merge setting; cannot establish a safe policy")
    permissions = repo_data.get("permissions")
    if apply and (not isinstance(permissions, dict) or permissions.get("admin") is not True):
        raise ValueError(
            "The authenticated local GitHub CLI identity does not have verified repository Administration permission. "
            "Run `gh auth status` and sign in as a repository administrator; no repository-wide PAT or Actions secret is required."
        )
    if apply and repo_data["allow_auto_merge"]:
        # Stop queued native merges before any other setup read/write can fail.
        _disable_auto_merge(repo)
        # _disable_auto_merge performs a readback and confirms this value.
        repo_data = {**repo_data, "allow_auto_merge": False}
    producer_identity = None
    producer_read_token = None
    producer_detail = "dedicated status producer is not configured"
    try:
        producer_identity, producer_read_token = github_api.configured_producer_session(repo)
        producer_detail = (
            f"verified dedicated status App {producer_identity['app_id']} "
            f"({producer_identity['bot_login']})"
        )
    except (ValueError, KeyError, TypeError, AttributeError, OSError, github_api.GitHubError) as error:
        producer_detail = str(error)
        if os.environ.get("GITHUB_ACTIONS", "").lower() == "true":
            raise ValueError(
                "Hosted policy readiness requires the dedicated App installation token with "
                "Administration:read, Actions:read, Environments:read and statuses:write; "
                "GITHUB_TOKEN cannot read branch protection or environment metadata."
            ) from error
    active_main_rulesets = _active_rulesets(repo, producer_read_token)
    if active_main_rulesets:
        raise ValueError("Existing active repository rulesets require manual reconciliation; refusing to layer classic protection")
    workflow_permissions = _ensure_workflow_permissions(repo, producer_read_token, apply=apply)
    protection = _get_protection(repo, producer_read_token)
    if protection is None and apply:
        # One-way bootstrap for the current unprotected main: keep Native
        # Auto-Merge off and require Actions CI plus an independent CODEOWNER
        # approval before any dedicated App status is trusted.
        if verify_pr is None:
            raise ValueError(
                "Bootstrap requires --verify-pr for an open PR proving the exact-head verify and pr-check contexts"
            )
        if repo_data.get("default_branch") != "main":
            raise ValueError("Bootstrap requires main to be the repository default branch")
        contexts_ok, contexts_detail = _check_bootstrap_contexts(repo, verify_pr)
        if not contexts_ok:
            raise ValueError(f"Bootstrap required contexts are not ready: {contexts_detail}")
        if repo_data["allow_auto_merge"]:
            _disable_auto_merge(repo)
        github_api.api(repo, "branches/main/protection", method="PUT",
                       body=_bootstrap_protection_payload())
        bootstrapped = _get_protection(repo, producer_read_token)
        if not _bootstrap_protection_match(bootstrapped):
            raise ValueError("Exact temporary main bootstrap protection could not be verified")
        result = {
            "bootstrap_applied": True,
            "bootstrap_policy": _bootstrap_protection_payload(),
            "native_auto_merge_enabled": False,
            "bootstrap_verification": contexts_detail,
            "next_step": "Configure the dedicated publisher environment/App, run the publisher on main, then upgrade this exact bootstrap policy.",
        }
        print(json.dumps(result, indent=2, sort_keys=True))
        return result
    # Readiness is established by the dedicated App session above.
    configured_ready = bool(producer_identity and producer_identity.get("main_protected") is True)
    context_ok = False
    context_detail = "not checked"
    if verify_pr is not None:
        context_ok, context_detail = _check_contexts(
            repo, verify_pr, producer_identity=producer_identity
        )
    result = {
        "required_contexts": list(REQUIRED_CONTEXTS),
        "desired_branch_protection": (
            _protection_payload(producer_identity["app_id"]) if producer_identity else None
        ),
        "desired_repository_settings": REPOSITORY_SETTINGS,
        "desired_actions_workflow_permissions": ACTIONS_WORKFLOW_POLICY,
        "existing_actions_workflow_permissions_match": _workflow_permissions_match(workflow_permissions),
        "existing_branch_protection_matches": (
            _protection_match(protection, producer_identity["app_id"])
            if protection and producer_identity else False
        ),
        "existing_bootstrap_protection_matches": _bootstrap_protection_match(protection) if protection else False,
        "bootstrap_branch_protection_required": protection is None,
        "existing_repository_settings_match": _settings_match(repo_data),
        "verification_pr": verify_pr,
        "verification_contexts_ok": context_ok,
        "verification_detail": context_detail,
        "producer_configuration_ready": producer_identity is not None,
        "producer_configuration_detail": producer_detail,
        "producer_app_permissions_required": github_api.STATUS_PUBLISHER_APP_PERMISSIONS,
        "configured_producer_ready": configured_ready,
        "trusted_producer_ready": trusted_producer_ready(repo),
        "trusted_producer_policy_ready": trusted_producer_policy_ready(repo),
        "trusted_producer_app_id": producer_identity["app_id"] if producer_identity else None,
        "native_auto_merge_enabled": repo_data["allow_auto_merge"],
        "apply_requested": apply,
    }
    if not apply:
        print(json.dumps(result, indent=2, sort_keys=True))
        return result
    if producer_identity is None:
        raise ValueError(
            "Native Auto-Merge cannot be enabled: the dedicated App installation, status permissions, exact main-only "
            "publisher environment, environment secret/variables, and bot identity must all verify first. "
            "Existing branch protection was not modified; verify Auto-Merge is disabled."
        )
    if not configured_ready:
        raise ValueError(
            "Local owner setup cannot enable Native Auto-Merge: inject the environment-scoped publisher private key "
            "and matching App ID/bot variables, then verify the key and dedicated App installation with exactly "
            "Administration:read, Actions:read, Environments:read and statuses:write, scoped to this repository. "
            "No status is published by local setup."
        )
    if verify_pr is None or not context_ok:
        raise ValueError("Apply requires a current open PR whose required contexts pass and batch status is blocked")
    if (protection and not _protection_match(protection, producer_identity["app_id"])
            and not _bootstrap_protection_match(protection)):
        raise ValueError("Existing main protection is neither the exact bootstrap nor full App-bound policy; refusing to overwrite it")
    if protection and _bootstrap_protection_match(protection):
        target_reviews = _expected_protection(producer_identity["app_id"])["required_pull_request_reviews"]
        current_reviews = protection.get("required_pull_request_reviews")
        if not _review_requirements_at_least_as_strict(target_reviews, current_reviews):
            raise ValueError(
                "Full policy upgrade would weaken existing bootstrap review requirements; refusing to update main protection"
            )
    if (_settings_match(repo_data) and protection
            and _protection_match(protection, producer_identity["app_id"])):
        result["already_configured"] = True
        result["applied"] = False
        return result
    # Install protection and all squash settings with Auto-Merge disabled;
    # enablement is the final write only after a fresh full verification.
    if repo_data["allow_auto_merge"]:
        _disable_auto_merge(repo)
    if _active_rulesets(repo, producer_read_token) or _get_protection(repo, producer_read_token) != protection:
        raise ValueError("Protection changed during setup; retry with fresh owner review")
    if not _protection_match(protection, producer_identity["app_id"]):
        github_api.api(repo, "branches/main/protection", method="PUT",
                       body=_protection_payload(producer_identity["app_id"]))
    if not _protection_match(_get_protection(repo, producer_read_token), producer_identity["app_id"]):
        raise ValueError("Full branch protection could not be verified; Auto-Merge remains disabled")
    disabled_settings = {**REPOSITORY_SETTINGS, "allow_auto_merge": False}
    github_api.api(repo, "", method="PATCH", body=disabled_settings)
    fresh = github_api.api(repo, "")
    if not all(fresh.get(key) is value for key, value in disabled_settings.items()):
        raise ValueError("Squash-only settings did not converge while Auto-Merge was disabled")
    try:
        fresh_identity, producer_read_token = github_api.configured_producer_session(repo)
    except (ValueError, KeyError, TypeError, AttributeError, OSError, github_api.GitHubError) as error:
        raise ValueError("Dedicated App read permissions or environment readiness changed before enablement") from error
    if (fresh_identity != producer_identity or _active_rulesets(repo, producer_read_token)
            or not _workflow_permissions_match(_get_workflow_permissions(repo, producer_read_token))
            or not _protection_match(_get_protection(repo, producer_read_token), producer_identity["app_id"])
            or not _check_contexts(repo, verify_pr)[0]):
        raise ValueError("Protection, producer isolation or verification contexts changed before enablement")
    try:
        github_api.api(repo, "", method="PATCH", body={"allow_auto_merge": True})
        if (not _settings_match(github_api.api(repo, ""))
                or not _protection_match(_get_protection(repo, producer_read_token), producer_identity["app_id"])
                or _active_rulesets(repo, producer_read_token)
                or not _workflow_permissions_match(_get_workflow_permissions(repo, producer_read_token))):
            raise ValueError("Final policy verification failed")
    except (ValueError, github_api.GitHubError):
        _disable_auto_merge(repo)
        raise
    result.update(applied=True, existing_branch_protection_matches=True,
                  existing_repository_settings_match=True, native_auto_merge_enabled=True)
    print(json.dumps(result, indent=2, sort_keys=True))
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_mutually_exclusive_group()
    actions.add_argument(
        "--apply", action="store_true",
        help="local owner setup; local gh credentials write policy while the dedicated App token verifies protected settings",
    )
    actions.add_argument(
        "--emergency-disable-merges", action="store_true",
        help="owner-operated outage brake: disable Auto-Merge and every manual merge method using local gh admin credentials",
    )
    parser.add_argument("--verify-pr", type=int, default=None, help="PR proving every required status context exists")
    args = parser.parse_args()
    try:
        repo = github_api.repository()
        if args.emergency_disable_merges:
            if args.verify_pr is not None:
                parser.error("--emergency-disable-merges cannot be combined with --verify-pr")
            emergency_disable_merges(repo)
        else:
            configure(repo, apply=args.apply, verify_pr=args.verify_pr)
    except (ValueError, KeyError, TypeError, AttributeError, github_api.GitHubError) as error:
        print(f"repo-policy: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
