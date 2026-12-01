#!/usr/bin/env python3
"""Small fail-closed GitHub CLI/REST adapter used by governance workflows."""
from __future__ import annotations

import json
import os
import re
import base64
import subprocess
import tempfile
import time
from datetime import datetime, timezone
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urljoin
from urllib.request import Request, urlopen
from typing import Any

GITHUB_ACTIONS_APP_ID = 15368
GITHUB_ACTIONS_BOT_LOGIN = "github-actions[bot]"
GITHUB_ACTIONS_BOT_ID = 41898282

PUBLISHER_RUN_EVENTS = frozenset({
    "issue_comment", "schedule", "workflow_dispatch", "workflow_run", "push",
    "issues", "pull_request_target", "milestone",
})

# These names are deliberately fixed: readiness must be proven from the
# dedicated environment's live metadata, never from a caller-supplied flag.
STATUS_PUBLISHER_ENVIRONMENT = "governance-status-publisher"
STATUS_PUBLISHER_PRIVATE_KEY = "GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY"
STATUS_PUBLISHER_APP_ID = "GOVERNANCE_STATUS_PUBLISHER_APP_ID"
STATUS_PUBLISHER_BOT_LOGIN = "GOVERNANCE_STATUS_PUBLISHER_BOT_LOGIN"
STATUS_PUBLISHER_BOT_USER_ID = "GOVERNANCE_STATUS_PUBLISHER_BOT_USER_ID"
STATUS_PUBLISHER_VARIABLES = {
    STATUS_PUBLISHER_APP_ID, STATUS_PUBLISHER_BOT_LOGIN, STATUS_PUBLISHER_BOT_USER_ID,
}

STATUS_PUBLISHER_APP_PERMISSIONS = {
    "administration": "read",
    "actions": "read",
    "environments": "read",
    "statuses": "write",
}


def _status_permissions(value: Any) -> bool:
    if not isinstance(value, dict) or value.get("statuses") != "write":
        return False
    # Metadata:read is implicit/mandatory on GitHub Apps. No other permission
    # is needed by a status-only publisher.
    return set(value) in ({"statuses"}, {"metadata", "statuses"}) and value.get("metadata", "read") == "read"


def _producer_app_permissions(value: Any) -> bool:
    """Require only the read scopes needed for readiness plus status writes."""
    if not isinstance(value, dict):
        return False
    expected = STATUS_PUBLISHER_APP_PERMISSIONS
    if any(value.get(name) != permission for name, permission in expected.items()):
        return False
    allowed = set(expected) | {"metadata"}
    return set(value) in (set(expected), allowed) and value.get("metadata", "read") == "read"


def _producer_read_permissions(value: Any) -> bool:
    """The readiness token needs read scopes only; status writes use a second token."""
    expected = {key: permission for key, permission in STATUS_PUBLISHER_APP_PERMISSIONS.items()
                if key != "statuses"}
    if not isinstance(value, dict) or any(value.get(name) != permission for name, permission in expected.items()):
        return False
    allowed = set(expected) | {"metadata"}
    return set(value) in (set(expected), allowed) and value.get("metadata", "read") == "read"


class GitHubError(RuntimeError):
    """GitHub state could not be fetched or updated reliably."""


def gh(*args: str, input_text: str | None = None, token: str | None = None) -> str:
    try:
        env = None
        if token is not None:
            if not isinstance(token, str) or not token:
                raise GitHubError("GitHub API token is empty")
            env = os.environ.copy()
            env["GH_TOKEN"] = token
        result = subprocess.run(
            ["gh", *args], input=input_text, capture_output=True, check=True,
            encoding="utf-8", errors="replace", env=env,
        )
    except (OSError, subprocess.CalledProcessError) as error:
        detail = getattr(error, "stderr", "") or str(error)
        # Do not echo arbitrary request bodies, comments, or secret-bearing
        # arguments into workflow logs.
        raise GitHubError(f"gh {args[0]} failed: {detail.strip()}") from error
    return result.stdout


def repository() -> str:
    value = os.environ.get("REPO", "").strip()
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9_.-]+", value):
        raise GitHubError("REPO must be an explicit owner/name value")
    return value


def api(repo: str, endpoint: str, *, method: str = "GET", fields: dict[str, Any] | None = None,
        body: dict[str, Any] | None = None, token: str | None = None) -> Any:
    args = ["api"]
    if method != "GET":
        args += ["--method", method]
    path = endpoint.lstrip("/")
    args.append(f"repos/{repo}/{path}" if path else f"repos/{repo}")
    for key, value in (fields or {}).items():
        args += ["-f", f"{key}={value}"]
    if body is not None:
        args += ["--input", "-"]
        raw = gh(*args, input_text=json.dumps(body), token=token)
    else:
        raw = gh(*args, token=token)
    if not raw.strip():
        if method == "GET":
            raise GitHubError(f"GitHub returned an empty GET response for {endpoint}")
        return None
    try:
        result = json.loads(raw)
    except json.JSONDecodeError as error:
        raise GitHubError(f"GitHub returned invalid JSON for {endpoint}: {error}") from error
    if not isinstance(result, dict):
        raise GitHubError(f"GitHub returned a non-object response for {endpoint}")
    return result


def api_global(endpoint: str, *, method: str = "GET", body: dict[str, Any] | None = None,
               token: str | None = None) -> dict[str, Any]:
    """Call a non-repository GitHub REST endpoint with an optional scoped token."""
    path = endpoint.lstrip("/")
    if (not path or path.startswith(("repos/", "//")) or "://" in path or
            "\\" in path or any(part == ".." for part in path.split("/")) or
            method not in {"GET", "POST", "PATCH", "PUT", "DELETE"} or
            (token is not None and (not isinstance(token, str) or not token))):
        raise GitHubError("Global GitHub API endpoint is malformed")
    if token is not None:
        # GitHub App JWTs require Authorization: Bearer (gh auth tokens use
        # its own token scheme). Keep the JWT out of process arguments.
        base = os.environ.get("GITHUB_API_URL", "https://api.github.com").rstrip("/") + "/"
        if not base.startswith("https://"):
            raise GitHubError("GitHub API URL must use HTTPS for App authentication")
        url = urljoin(base, path)
        data = json.dumps(body).encode("utf-8") if body is not None else None
        request = Request(url, data=data, method=method, headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {token}",
            "X-GitHub-Api-Version": "2022-11-28",
            **({"Content-Type": "application/json"} if data is not None else {}),
        })
        try:
            with urlopen(request, timeout=30) as response:
                raw = response.read().decode("utf-8")
        except HTTPError as error:
            detail = error.read(2048).decode("utf-8", errors="replace")
            raise GitHubError(f"GitHub API {path} failed (HTTP {error.code}): {detail}") from error
        except (OSError, URLError) as error:
            raise GitHubError(f"GitHub API {path} could not be reached") from error
        if not raw.strip():
            raise GitHubError(f"GitHub returned an empty response for {path}")
        try:
            result = json.loads(raw)
        except json.JSONDecodeError as error:
            raise GitHubError(f"GitHub returned invalid JSON for {path}: {error}") from error
        if not isinstance(result, dict):
            raise GitHubError(f"GitHub returned a non-object response for {path}")
        return result
    args = ["api"]
    if method != "GET":
        args += ["--method", method]
    args.append(path)
    if body is not None:
        args += ["--input", "-"]
        raw = gh(*args, input_text=json.dumps(body), token=token)
    else:
        raw = gh(*args, token=token)
    if not raw.strip():
        raise GitHubError(f"GitHub returned an empty response for {path}")
    try:
        result = json.loads(raw)
    except json.JSONDecodeError as error:
        raise GitHubError(f"GitHub returned invalid JSON for {path}: {error}") from error
    if not isinstance(result, dict):
        raise GitHubError(f"GitHub returned a non-object response for {path}")
    return result


def api_bearer(endpoint: str, *, token: str, method: str = "GET",
               body: dict[str, Any] | None = None) -> dict[str, Any]:
    """Call a relative REST endpoint with an explicit Bearer App JWT/token."""
    path = endpoint.lstrip("/")
    if (not path or path.startswith("//") or "://" in path or "\\\\" in path
            or any(part == ".." for part in path.split("/")) or
            method not in {"GET", "POST", "PATCH", "PUT", "DELETE"} or
            not isinstance(token, str) or not token):
        raise GitHubError("Bearer GitHub API endpoint or token is malformed")
    base = os.environ.get("GITHUB_API_URL", "https://api.github.com").rstrip("/") + "/"
    if not base.startswith("https://"):
        raise GitHubError("GitHub API URL must use HTTPS for App authentication")
    url = urljoin(base, path)
    data = json.dumps(body).encode("utf-8") if body is not None else None
    request = Request(url, data=data, method=method, headers={
        "Accept": "application/vnd.github+json",
        "Authorization": f"Bearer {token}",
        "X-GitHub-Api-Version": "2022-11-28",
        **({"Content-Type": "application/json"} if data is not None else {}),
    })
    try:
        with urlopen(request, timeout=30) as response:
            raw = response.read().decode("utf-8")
    except HTTPError as error:
        detail = error.read(2048).decode("utf-8", errors="replace")
        raise GitHubError(f"GitHub API {path} failed (HTTP {error.code}): {detail}") from error
    except (OSError, URLError) as error:
        raise GitHubError(f"GitHub API {path} could not be reached") from error
    if not raw.strip():
        raise GitHubError(f"GitHub returned an empty response for {path}")
    try:
        result = json.loads(raw)
    except json.JSONDecodeError as error:
        raise GitHubError(f"GitHub returned invalid JSON for {path}: {error}") from error
    if not isinstance(result, dict):
        raise GitHubError(f"GitHub returned a non-object response for {path}")
    return result


def api_public(endpoint: str) -> dict[str, Any]:
    """Fetch a public REST resource without borrowing GITHUB_TOKEN scopes."""
    path = endpoint.lstrip("/")
    if (not path or path.startswith("//") or "://" in path or "\\\\" in path
            or any(part == ".." for part in path.split("/"))):
        raise GitHubError("Public GitHub API endpoint is malformed")
    base = os.environ.get("GITHUB_API_URL", "https://api.github.com").rstrip("/") + "/"
    if not base.startswith("https://"):
        raise GitHubError("GitHub API URL must use HTTPS")
    request = Request(urljoin(base, path), headers={
        "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
    })
    try:
        with urlopen(request, timeout=30) as response:
            raw = response.read().decode("utf-8")
    except HTTPError as error:
        detail = error.read(2048).decode("utf-8", errors="replace")
        raise GitHubError(f"GitHub public API {path} failed (HTTP {error.code}): {detail}") from error
    except (OSError, URLError) as error:
        raise GitHubError(f"GitHub public API {path} could not be reached") from error
    if not raw.strip():
        raise GitHubError(f"GitHub returned an empty response for {path}")
    try:
        result = json.loads(raw)
    except json.JSONDecodeError as error:
        raise GitHubError(f"GitHub returned invalid JSON for {path}: {error}") from error
    if not isinstance(result, dict):
        raise GitHubError(f"GitHub returned a non-object response for {path}")
    return result


def pages(repo: str, endpoint: str, *, collection_key: str | None = None,
          token: str | None = None) -> list[dict[str, Any]]:
    raw = gh("api", "--paginate", "--slurp", f"repos/{repo}/{endpoint.lstrip('/')}", token=token)
    try:
        page_values = json.loads(raw)
    except json.JSONDecodeError as error:
        raise GitHubError(f"GitHub returned invalid paginated JSON for {endpoint}: {error}") from error
    if not isinstance(page_values, list) or not page_values:
        raise GitHubError(f"GitHub pagination for {endpoint} was not an array")
    values: list[dict[str, Any]] = []
    totals: set[int] = set()
    for page in page_values:
        if collection_key and not isinstance(page, dict):
            raise GitHubError(f"GitHub pagination for {endpoint} had an invalid collection object")
        collection = page.get(collection_key) if collection_key else page
        if not isinstance(collection, list) or any(not isinstance(item, dict) for item in collection):
            raise GitHubError(f"GitHub pagination for {endpoint} had an invalid page")
        if collection_key:
            count = page["total_count"]
            if type(count) is not int or count < 0:
                raise GitHubError(f"GitHub pagination for {endpoint} omitted a valid total count")
            totals.add(count)
        values.extend(collection)
    if totals and totals != {len(values)}:
        raise GitHubError(f"GitHub pagination for {endpoint} was incomplete or changed during retrieval")
    ids = [item["id"] for item in values if type(item.get("id")) is int]
    if len(ids) != len(set(ids)):
        raise GitHubError(f"GitHub pagination for {endpoint} returned duplicate identities")
    return values


def pages_global(endpoint: str, *, collection_key: str, token: str) -> list[dict[str, Any]]:
    """Paginate a global endpoint using a short-lived installation token."""
    path = endpoint.lstrip("/")
    if not path or path.startswith("repos/") or not token or not collection_key:
        raise GitHubError("Global GitHub pagination arguments are malformed")
    raw = gh("api", "--paginate", "--slurp", path, token=token)
    try:
        page_values = json.loads(raw)
    except json.JSONDecodeError as error:
        raise GitHubError(f"GitHub returned invalid paginated JSON for {path}: {error}") from error
    if not isinstance(page_values, list) or not page_values:
        raise GitHubError(f"GitHub pagination for {path} was not an array")
    values: list[dict[str, Any]] = []
    totals: set[int] = set()
    for page in page_values:
        if not isinstance(page, dict):
            raise GitHubError(f"GitHub pagination for {path} returned a malformed page")
        collection = page.get(collection_key)
        if not isinstance(collection, list) or any(not isinstance(item, dict) for item in collection):
            raise GitHubError(f"GitHub pagination for {path} omitted its {collection_key} collection")
        count = page.get("total_count")
        if type(count) is not int or count < 0:
            raise GitHubError(f"GitHub pagination for {path} omitted a valid total count")
        totals.add(count)
        values.extend(collection)
    if totals != {len(values)}:
        raise GitHubError(f"GitHub pagination for {path} was incomplete or changed during retrieval")
    ids = [item["id"] for item in values if type(item.get("id")) is int]
    if len(ids) != len(set(ids)):
        raise GitHubError(f"GitHub pagination for {path} returned duplicate identities")
    return values


def check_runs(repo: str, sha: str) -> list[dict[str, Any]]:
    if not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise GitHubError("Check runs require an exact commit SHA")
    runs = pages(repo, f"commits/{sha}/check-runs?filter=all&per_page=100", collection_key="check_runs")
    if any(run.get("head_sha") != sha or not isinstance(run.get("app"), dict)
           or type(run["app"].get("id")) is not int or
           run.get("status") not in {"queued", "in_progress", "completed", "waiting", "requested", "pending"}
           for run in runs):
        raise GitHubError("GitHub returned a malformed check run or a run for another head")
    return runs


def workflow_run(repo: str, run_id: int) -> tuple[dict[str, Any], dict[str, Any]]:
    run = api(repo, f"actions/runs/{run_id}")
    if not isinstance(run, dict) or run.get("id") != run_id or type(run.get("workflow_id")) is not int:
        raise GitHubError(f"Workflow run #{run_id} omitted its workflow identity")
    workflow = api(repo, f"actions/workflows/{run['workflow_id']}")
    if not isinstance(workflow, dict) or workflow.get("id") != run["workflow_id"]:
        raise GitHubError(f"Workflow run #{run_id} references an unavailable workflow")
    return run, workflow


def is_github_actions_status(status: dict[str, Any]) -> bool:
    creator = status.get("creator") or {}
    return (isinstance(creator, dict) and creator.get("login") == GITHUB_ACTIONS_BOT_LOGIN and
            creator.get("id") == GITHUB_ACTIONS_BOT_ID)


def create_app_jwt(app_id: int, private_key: str) -> str:
    """Sign a short-lived GitHub App JWT without putting key material in argv."""
    if type(app_id) is not int or app_id <= 0 or not isinstance(private_key, str) or not (
        private_key.startswith("-----BEGIN RSA PRIVATE KEY-----") or
        private_key.startswith("-----BEGIN PRIVATE KEY-----")
    ):
        raise GitHubError("Dedicated publisher App ID or PEM private key is malformed")
    now = int(time.time())

    def encode(value: bytes) -> str:
        return base64.urlsafe_b64encode(value).rstrip(b"=").decode("ascii")

    unsigned = ".".join((
        encode(json.dumps({"alg": "RS256", "typ": "JWT"}, separators=(",", ":")).encode()),
        encode(json.dumps({"iat": now - 60, "exp": now + 540, "iss": app_id},
                          separators=(",", ":")).encode()),
    ))
    key_path = None
    try:
        with tempfile.NamedTemporaryFile("w", encoding="utf-8", newline="\n", delete=False) as key_file:
            key_file.write(private_key)
            if not private_key.endswith("\n"):
                key_file.write("\n")
            key_path = key_file.name
        try:
            os.chmod(key_path, 0o600)
        except OSError:
            pass
        signed = subprocess.run(
            ["openssl", "dgst", "-sha256", "-sign", key_path],
            input=unsigned.encode("ascii"), capture_output=True, check=True,
        ).stdout
        if not signed:
            raise GitHubError("OpenSSL returned an empty GitHub App JWT signature")
        return unsigned + "." + encode(signed)
    except (OSError, subprocess.CalledProcessError) as error:
        raise GitHubError("Could not sign the dedicated publisher App JWT") from error
    finally:
        if key_path:
            try:
                os.remove(key_path)
            except OSError:
                pass


def _validate_token_expiry(token_data: dict[str, Any], description: str) -> str:
    token = token_data.get("token")
    expires = token_data.get("expires_at")
    if not isinstance(token, str) or not token or not isinstance(expires, str):
        raise GitHubError(f"{description} token omitted its value or expiry")
    try:
        expiry = datetime.fromisoformat(expires.replace("Z", "+00:00"))
        if expiry.tzinfo is None or expiry <= datetime.now(timezone.utc):
            raise ValueError("expired or timezone-free")
    except ValueError as error:
        raise GitHubError(f"{description} token has an invalid expiry") from error
    return token


def configured_producer_session(repo: str) -> tuple[dict[str, Any], str]:
    """Verify the dedicated App and return its read-scoped repository token.

    The App needs Administration:read for branch protection, Actions:read for
    environment and deployment-branch metadata, Environments:read for secret
    and variable names/values, and Commit statuses:write for status publication.
    Metadata:read is implicit. No repository write or Administration:write
    permission is accepted.
    """
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9_.-]+", repo or ""):
        raise GitHubError("Trusted status producer requires an explicit repository")
    app_id_text = os.environ.get(STATUS_PUBLISHER_APP_ID, "")
    bot_login = os.environ.get(STATUS_PUBLISHER_BOT_LOGIN, "")
    bot_user_id_text = os.environ.get(STATUS_PUBLISHER_BOT_USER_ID, "")
    private_key = os.environ.get(STATUS_PUBLISHER_PRIVATE_KEY, "")
    if (not re.fullmatch(r"[1-9][0-9]*", app_id_text)
            or not re.fullmatch(r"[1-9][0-9]*", bot_user_id_text)
            or not re.fullmatch(r"[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\[bot\]", bot_login)):
        raise GitHubError("Dedicated publisher App ID or bot identity is malformed")
    if not private_key:
        raise GitHubError("Dedicated publisher private-key value is unavailable to verify App ownership")
    app_id, bot_user_id = int(app_id_text), int(bot_user_id_text)
    if app_id == GITHUB_ACTIONS_APP_ID:
        raise GitHubError("Dedicated publisher App must not be the shared GitHub Actions App")

    app_jwt = create_app_jwt(app_id, private_key)
    app = api_global("app", token=app_jwt)
    app_slug = app.get("slug")
    if (type(app.get("id")) is not int or app["id"] != app_id
            or not isinstance(app_slug, str)
            or not re.fullmatch(r"[a-z0-9](?:[a-z0-9-]*[a-z0-9])?", app_slug)
            or not _producer_app_permissions(app.get("permissions"))):
        raise GitHubError(
            "Private key does not authenticate the configured App with exactly Administration:read, "
            "Actions:read, Environments:read, and Commit statuses:write"
        )
    if bot_login != app_slug + "[bot]":
        raise GitHubError("Configured bot login does not match the installed App slug")

    installation = api_bearer(f"repos/{repo}/installation", token=app_jwt)
    if (type(installation.get("id")) is not int or installation["id"] <= 0
            or type(installation.get("app_id")) is not int or installation["app_id"] != app_id
            or installation.get("app_slug") != app_slug
            or installation.get("repository_selection") != "selected"
            or not _producer_app_permissions(installation.get("permissions"))):
        raise GitHubError("Dedicated App installation is missing, malformed, overprivileged, or uses another App")

    full_token_data = api_global(
        f"app/installations/{installation['id']}/access_tokens",
        method="POST", body={"permissions": {
            key: value for key, value in STATUS_PUBLISHER_APP_PERMISSIONS.items() if key != "statuses"
        }}, token=app_jwt,
    )
    if not _producer_read_permissions(full_token_data.get("permissions")):
        raise GitHubError("Dedicated App read token lacks exact Administration:read, Actions:read and Environments:read scopes")
    read_token = _validate_token_expiry(full_token_data, "Dedicated App read")
    installed_repositories = pages_global(
        "installation/repositories?per_page=100", collection_key="repositories", token=read_token,
    )
    if (len(installed_repositories) != 1
            or type(installed_repositories[0].get("id")) is not int
            or installed_repositories[0]["id"] <= 0
            or not isinstance(installed_repositories[0].get("full_name"), str)
            or installed_repositories[0]["full_name"].lower() != repo.lower()):
        raise GitHubError("Dedicated status App must be installed on this repository only")

    repository_data = api(repo, "", token=read_token)
    if repository_data.get("default_branch") != "main":
        raise GitHubError("Repository default branch is not main")
    environment = api(repo, f"actions/environments/{STATUS_PUBLISHER_ENVIRONMENT}", token=read_token)
    if (environment.get("name") != STATUS_PUBLISHER_ENVIRONMENT
            or not isinstance(environment.get("protection_rules"), list)
            or any(not isinstance(rule, dict) for rule in environment["protection_rules"])):
        raise GitHubError("Dedicated publisher Actions environment is missing or malformed")
    branch_policy = environment.get("deployment_branch_policy")
    # Environment secrets are injected before workflow code starts. A custom
    # branch allowlist for `main` is insufficient while main is unprotected:
    # a push to main could replace this workflow and exfiltrate the key before
    # trusted_producer_session() gets a chance to inspect branch protection.
    # Use GitHub's protected-branches deployment policy at the environment
    # boundary and require main to be the repository's only protected branch.
    if (not isinstance(branch_policy, dict) or branch_policy.get("protected_branches") is not True
            or branch_policy.get("custom_branch_policies") is not False):
        raise GitHubError("Publisher environment must allow protected branches only")
    # GET /repos/{owner}/{repo}/branches returns a raw JSON array, unlike
    # collection endpoints such as actions/environments/*/secrets. Passing a
    # collection_key here rejects GitHub's real response shape and makes the
    # dedicated publisher permanently fail readiness.
    branches = pages(repo, "branches?per_page=100", token=read_token)
    if any(not isinstance(item, dict) or not isinstance(item.get("name"), str)
           or type(item.get("protected")) is not bool for item in branches):
        raise GitHubError("Repository branch inventory is malformed; publisher isolation cannot be established")
    protected_branches = [item["name"] for item in branches if item["protected"] is True]
    if "main" not in protected_branches:
        raise GitHubError("Publisher environment requires main to be protected")
    if protected_branches != ["main"]:
        raise GitHubError("Publisher environment requires main to be the only protected deployment branch")
    secrets = pages(
        repo, f"actions/environments/{STATUS_PUBLISHER_ENVIRONMENT}/secrets?per_page=100",
        collection_key="secrets", token=read_token,
    )
    if (any(not isinstance(item.get("name"), str) for item in secrets) or len(secrets) != 1
            or {item["name"] for item in secrets} != {STATUS_PUBLISHER_PRIVATE_KEY}):
        raise GitHubError("Publisher environment must contain exactly the dedicated private-key secret")
    variables = pages(
        repo, f"actions/environments/{STATUS_PUBLISHER_ENVIRONMENT}/variables?per_page=100",
        collection_key="variables", token=read_token,
    )
    if (any(not isinstance(item.get("name"), str) or not isinstance(item.get("value"), str)
            for item in variables) or len(variables) != len(STATUS_PUBLISHER_VARIABLES)
            or {item["name"] for item in variables} != STATUS_PUBLISHER_VARIABLES):
        raise GitHubError("Publisher environment must contain exactly the three dedicated identity variables")
    values = {item["name"]: item["value"] for item in variables}
    if any(values[name] != os.environ.get(name) for name in STATUS_PUBLISHER_VARIABLES):
        raise GitHubError("Injected publisher variables differ from the environment-scoped values")

    try:
        protection = api(repo, "branches/main/protection", token=read_token)
    except GitHubError as error:
        if "HTTP 404" in str(error):
            main_protected = False
        else:
            raise
    else:
        if not isinstance(protection, dict) or not protection:
            raise GitHubError("Main branch protection response is malformed")
        main_protected = True

    bot = api_public("users/" + quote(bot_login, safe=""))
    if (bot.get("login") != bot_login or type(bot.get("id")) is not int
            or bot.get("id") != bot_user_id or bot.get("type") != "Bot"):
        raise GitHubError("Configured publisher bot login and numeric user ID do not match GitHub")
    identity = {
        "app_id": app_id,
        "app_slug": app_slug,
        "bot_login": bot_login,
        "bot_user_id": bot_user_id,
        "installation_id": installation["id"],
        "main_protected": main_protected,
    }
    return identity, read_token


def configured_producer_identity(repo: str) -> dict[str, Any]:
    """Verify App identity, installation scope and all environment metadata."""
    identity, _ = configured_producer_session(repo)
    return identity


def configured_producer_ready(repo: str) -> bool:
    """Local-owner readiness: verify the injected key and exact install without workflow provenance.

    This is only for local policy setup. It cannot publish a status, and hosted
    jobs must use trusted_producer_identity() with exact workflow provenance.
    """
    if os.environ.get("GITHUB_ACTIONS", "").lower() == "true":
        return False
    try:
        identity, _ = configured_producer_session(repo)
        return identity.get("main_protected") is True
    except (ValueError, KeyError, TypeError, AttributeError, OSError, GitHubError):
        return False


def _require_trusted_publisher_workflow(repo: str) -> None:
    expected_workflow_ref = f"{repo}/.github/workflows/governance-status-publisher.yml@refs/heads/main"
    if (os.environ.get("GITHUB_ACTIONS", "").lower() != "true" or
            os.environ.get("GITHUB_REF") != "refs/heads/main" or
            os.environ.get("GITHUB_WORKFLOW_REF", "").lower() != expected_workflow_ref.lower()):
        raise GitHubError("Trusted status operations require the consolidated publisher workflow on protected main")
    runtime_repo = os.environ.get("GITHUB_REPOSITORY")
    if not runtime_repo or runtime_repo.lower() != repo.lower():
        raise GitHubError("Runtime repository does not match the requested publisher repository")


def trusted_producer_session(repo: str) -> tuple[dict[str, Any], str]:
    """Verify publisher provenance and return its App token for protected reads."""
    _require_trusted_publisher_workflow(repo)
    identity, token = configured_producer_session(repo)
    if identity.get("main_protected") is not True:
        raise GitHubError("main must be protected before the dedicated status producer is trusted")
    return identity, token


def trusted_producer_identity(repo: str) -> dict[str, Any]:
    """Verify runtime provenance and that the injected key authenticates this App."""
    identity, _ = trusted_producer_session(repo)
    return identity


def is_trusted_producer_status(status: dict[str, Any], repo: str, *,
                               identity: dict[str, Any] | None = None) -> bool:
    """Validate a commit status against the dedicated App's bot account.

    GitHub commit-status records do not carry the creating App ID; do not
    confuse their creator user ID with the separate installation App ID.
    """
    try:
        identity = identity or trusted_producer_identity(repo)
        creator = status.get("creator") if isinstance(status, dict) else None
        return (
            isinstance(creator, dict) and
            creator.get("login") == identity["bot_login"] and
            type(creator.get("id")) is int and creator["id"] == identity["bot_user_id"]
        )
    except (KeyError, TypeError, ValueError, GitHubError, OSError):
        return False


def installation_access_token(repo: str, identity: dict[str, Any]) -> str:
    """Mint a short-lived token scoped to this repository and statuses:write."""
    app_id = identity.get("app_id")
    installation_id = identity.get("installation_id")
    private_key = os.environ.get(STATUS_PUBLISHER_PRIVATE_KEY, "")
    if type(app_id) is not int or type(installation_id) is not int or not private_key:
        raise GitHubError("Dedicated publisher identity or private key is unavailable")
    runtime_identity = trusted_producer_identity(repo)
    if runtime_identity != identity:
        raise GitHubError("Dedicated publisher identity changed before token creation")
    jwt = create_app_jwt(app_id, private_key)
    token_data = api_global(
        f"app/installations/{installation_id}/access_tokens", method="POST",
        body={
            "repositories": [repo.split("/", 1)[1]],
            "permissions": {"statuses": "write"},
        }, token=jwt,
    )
    token = token_data.get("token")
    if (not isinstance(token, str) or not token or
            not _status_permissions(token_data.get("permissions"))):
        raise GitHubError("GitHub did not issue a least-privilege status publisher token")
    expires = token_data.get("expires_at")
    if not isinstance(expires, str):
        raise GitHubError("Publisher installation token omitted its expiry")
    try:
        expiry = datetime.fromisoformat(expires.replace("Z", "+00:00"))
        if expiry.tzinfo is None or expiry <= datetime.now(timezone.utc):
            raise ValueError("expired or timezone-free")
    except ValueError as error:
        raise GitHubError("Publisher installation token has an invalid expiry") from error
    return token


def latest_check_results(runs: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    latest: dict[str, dict[str, Any]] = {}
    for run in runs:
        name = run.get("name")
        if not isinstance(name, str) or not name:
            raise GitHubError("A check run omitted its identity")
        previous = latest.get(name)
        # A queued run has no started_at; ordering by that timestamp would
        # incorrectly retain an older successful run. IDs order run creation.
        run_id = run.get("id")
        if type(run_id) is not int or run_id <= 0:
            raise GitHubError(f"Check run {name!r} omitted its numeric identity")
        if previous is None or run_id > previous["id"]:
            latest[name] = run
        elif run_id == previous["id"] and run != previous:
            raise GitHubError(f"Check runs named {name!r} have conflicting records")
    return latest


def latest_status_results(statuses: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """Return the latest commit status per context, rejecting ambiguous ordering."""
    latest: dict[str, dict[str, Any]] = {}
    for status in statuses:
        context = status.get("context")
        created = status.get("created_at")
        if not isinstance(context, str) or not context or not isinstance(created, str) or not created:
            raise GitHubError("A commit status omitted its context or creation timestamp")
        try:
            when = datetime.fromisoformat(created.replace("Z", "+00:00"))
            if when.tzinfo is None:
                raise ValueError("missing timezone")
        except ValueError as error:
            raise GitHubError("A commit status has a malformed creation timestamp") from error
        previous = latest.get(context)
        previous_when = datetime.fromisoformat(previous["created_at"].replace("Z", "+00:00")) if previous else None
        if previous is None or when > previous_when:
            latest[context] = status
        elif when == previous_when:
            status_id, previous_id = status.get("id"), previous.get("id")
            if type(status_id) is not int or type(previous_id) is not int:
                raise GitHubError(f"Commit statuses named {context!r} have an ambiguous latest timestamp")
            if status_id > previous_id:
                latest[context] = status
            elif status_id == previous_id and status != previous:
                raise GitHubError(f"Commit statuses named {context!r} have conflicting records")
    return latest


def labels(item: dict[str, Any]) -> set[str]:
    values = item.get("labels")
    if not isinstance(values, list):
        raise GitHubError("GitHub item omitted labels")
    if any(not isinstance(label, dict) or not isinstance(label.get("name"), str)
           or not label["name"] for label in values):
        raise GitHubError("GitHub returned a malformed label")
    return {label["name"] for label in values}


def comment_pages(repo: str, number: int) -> list[dict[str, Any]]:
    return pages(repo, f"issues/{number}/comments?per_page=100")
