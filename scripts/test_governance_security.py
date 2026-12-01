#!/usr/bin/env python3
"""Regression coverage for policy and protected-path security boundaries."""
from __future__ import annotations

import base64
import hashlib
import io
import json
import unittest
from datetime import datetime, timedelta, timezone
from contextlib import contextmanager, redirect_stderr
from pathlib import Path
from unittest.mock import patch

from scripts.governance import auto_merge, github_api, pr_evidence, protected_path_review as protected, repo_policy

REPO = "owner/repo"
HEAD = "a" * 40
BASE = "b" * 40
T1 = "2026-01-01T00:00:00Z"
T2 = "2026-01-01T00:01:00Z"
T3 = "2026-01-01T00:02:00Z"
STATUS_APP_ID = 987654
BOT_LOGIN = "zen-status-publisher[bot]"
BOT_ID = 87654321
PRODUCER = {"app_id": STATUS_APP_ID, "app_slug": "zen-status-publisher",
            "bot_login": BOT_LOGIN, "bot_user_id": BOT_ID, "installation_id": 12345,
            "main_protected": True}


def comment(body, created=T1, updated=None):
    return {"body": body, "created_at": created, "updated_at": updated or created,
            "user": {"login": "owner"}, "author_association": "OWNER"}


def pr(number=1, head=HEAD, count=1):
    return {"number": number, "state": "open", "draft": False,
            "base": {"ref": "main", "sha": BASE, "repo": {"full_name": REPO}},
            "head": {"sha": head}, "changed_files": count}


def publisher_environment(**overrides):
    values = {
        "GITHUB_ACTIONS": "true",
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_WORKFLOW_REF": f"{REPO}/.github/workflows/governance-status-publisher.yml@refs/heads/main",
        "GITHUB_REPOSITORY": REPO,
        "GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY": "-----BEGIN PRIVATE KEY-----\nfake\n-----END PRIVATE KEY-----",
        github_api.STATUS_PUBLISHER_APP_ID: str(STATUS_APP_ID),
        github_api.STATUS_PUBLISHER_BOT_LOGIN: BOT_LOGIN,
        github_api.STATUS_PUBLISHER_BOT_USER_ID: str(BOT_ID),
    }
    values.update(overrides)
    return patch.dict("os.environ", values)


def readiness_api(*, installation=None, branch_policy=None, branches=None, secrets=None, variables=None,
                  repo=None, branch=None, environment=None, app_data=None, bot_data=None,
                  installed_repositories=None, full_token=None):
    repo = repo or {"default_branch": "main"}
    branch = branch or {"name": "main", "protected": True}
    environment = environment or {
        "name": github_api.STATUS_PUBLISHER_ENVIRONMENT,
        "protection_rules": [],
        "deployment_branch_policy": branch_policy or {
            "protected_branches": True, "custom_branch_policies": False,
        },
    }
    installation = installation or {
        "id": 12345, "app_id": STATUS_APP_ID, "app_slug": "zen-status-publisher",
        "repository_selection": "selected", "permissions": {
            **github_api.STATUS_PUBLISHER_APP_PERMISSIONS, "metadata": "read",
        },
    }
    branches = branches if branches is not None else [{"name": "main", "protected": branch.get("protected") is True}]
    secrets = secrets if secrets is not None else [{"name": github_api.STATUS_PUBLISHER_PRIVATE_KEY}]
    variables = variables if variables is not None else [
        {"name": github_api.STATUS_PUBLISHER_APP_ID, "value": str(STATUS_APP_ID)},
        {"name": github_api.STATUS_PUBLISHER_BOT_LOGIN, "value": BOT_LOGIN},
        {"name": github_api.STATUS_PUBLISHER_BOT_USER_ID, "value": str(BOT_ID)},
    ]
    app_data = app_data or {
        "id": STATUS_APP_ID, "slug": "zen-status-publisher",
        "permissions": {**github_api.STATUS_PUBLISHER_APP_PERMISSIONS, "metadata": "read"},
    }
    bot_data = bot_data or {"login": BOT_LOGIN, "id": BOT_ID, "type": "Bot"}
    full_token = full_token or {
        "token": "full-installation-token",
        "expires_at": (datetime.now(timezone.utc) + timedelta(minutes=5)).isoformat(),
        "permissions": {
            **{key: value for key, value in github_api.STATUS_PUBLISHER_APP_PERMISSIONS.items()
               if key != "statuses"},
            "metadata": "read",
        },
    }
    installed_repositories = installed_repositories or [{"id": 99, "full_name": REPO}]
    protection = (
        {"required_status_checks": {"strict": True}}
        if branch.get("protected") else github_api.GitHubError("branch protection unavailable (HTTP 404)")
    )

    @contextmanager
    def app_api_patches():
        with patch.object(github_api, "api_global", side_effect=[app_data, full_token]), \
             patch.object(github_api, "api_bearer", return_value=installation), \
             patch.object(github_api, "api_public", return_value=bot_data):
            yield

    return (
        patch.object(github_api, "api", side_effect=[repo, environment, protection]),
        patch.object(github_api, "pages", side_effect=[branches, secrets, variables]),
        app_api_patches(),
        patch.object(github_api, "create_app_jwt", return_value="app-jwt"),
        patch.object(github_api, "pages_global", return_value=installed_repositories),
    )


class ApiValidationTests(unittest.TestCase):
    def test_repository_root_endpoint_has_no_trailing_slash(self):
        with patch.object(github_api, "gh", return_value='{}') as gh:
            github_api.api(REPO, "")
        gh.assert_called_once_with("api", f"repos/{REPO}", token=None)

    def test_app_jwt_uses_bearer_header_without_process_arguments(self):
        class Response:
            def __enter__(self):
                return self
            def __exit__(self, *_):
                return False
            def read(self):
                return b'{"id": 987654}'

        with patch.dict("os.environ", {"GITHUB_API_URL": "https://api.github.com"}), \
             patch.object(github_api, "urlopen", return_value=Response()) as urlopen, \
             patch.object(github_api, "gh") as gh:
            self.assertEqual(github_api.api_global("app", token="short-lived-app-jwt"), {"id": 987654})
        request = urlopen.call_args.args[0]
        self.assertEqual(request.get_header("Authorization"), "Bearer short-lived-app-jwt")
        self.assertEqual(request.full_url, "https://api.github.com/app")
        gh.assert_not_called()

    def test_app_jwt_never_uses_insecure_api_url(self):
        with patch.dict("os.environ", {"GITHUB_API_URL": "http://api.github.com"}):
            with self.assertRaisesRegex(github_api.GitHubError, "HTTPS"):
                github_api.api_global("app", token="jwt")

    def test_app_jwt_repository_installation_lookup_uses_bearer_auth(self):
        class Response:
            def __enter__(self):
                return self
            def __exit__(self, *_):
                return False
            def read(self):
                return b'{"id": 12345}'

        with patch.dict("os.environ", {"GITHUB_API_URL": "https://api.github.com"}), \
             patch.object(github_api, "urlopen", return_value=Response()) as urlopen, \
             patch.object(github_api, "gh") as gh:
            self.assertEqual(
                github_api.api_bearer("repos/owner/repo/installation", token="app-jwt"),
                {"id": 12345},
            )
        self.assertEqual(urlopen.call_args.args[0].get_header("Authorization"), "Bearer app-jwt")
        gh.assert_not_called()

    def test_public_bot_identity_lookup_does_not_use_github_token(self):
        class Response:
            def __enter__(self):
                return self
            def __exit__(self, *_):
                return False
            def read(self):
                return b'{"login":"zen-status-publisher[bot]","id":87654321,"type":"Bot"}'

        with patch.dict("os.environ", {"GITHUB_API_URL": "https://api.github.com"}), \
             patch.object(github_api, "urlopen", return_value=Response()) as urlopen, \
             patch.object(github_api, "gh") as gh:
            result = github_api.api_public("users/zen-status-publisher%5Bbot%5D")
        self.assertEqual(result["id"], BOT_ID)
        self.assertIsNone(urlopen.call_args.args[0].get_header("Authorization"))
        gh.assert_not_called()

    def test_global_installation_repository_pagination_is_complete(self):
        response = [{"total_count": 2, "repositories": [
            {"id": 1, "full_name": REPO}, {"id": 2, "full_name": "owner/other"},
        ]}]
        with patch.object(github_api, "gh", return_value=json.dumps(response)) as gh:
            result = github_api.pages_global(
                "installation/repositories?per_page=100", collection_key="repositories", token="install-token")
        self.assertEqual(len(result), 2)
        gh.assert_called_once_with(
            "api", "--paginate", "--slurp", "installation/repositories?per_page=100", token="install-token")

    def test_global_installation_repository_pagination_rejects_truncation(self):
        response = [{"total_count": 2, "repositories": [{"id": 1, "full_name": REPO}]}]
        with patch.object(github_api, "gh", return_value=json.dumps(response)):
            with self.assertRaisesRegex(github_api.GitHubError, "incomplete"):
                github_api.pages_global(
                    "installation/repositories?per_page=100", collection_key="repositories", token="install-token")

    def test_paginated_response_rejects_bad_shape_truncation_and_duplicate_identities(self):
        for response in ([], [None], [{"check_runs": [], "total_count": 1}],
                         [{"check_runs": [{"id": 1}, {"id": 1}], "total_count": 2}]):
            with self.subTest(response=response), patch.object(github_api, "gh", return_value=json.dumps(response)):
                with self.assertRaises(github_api.GitHubError):
                    github_api.pages(REPO, "commits/head/check-runs", collection_key="check_runs")

    def test_branch_endpoint_uses_raw_array_pagination_shape(self):
        response = [[{"name": "main", "protected": True}, {"name": "feature", "protected": False}]]
        with patch.object(github_api, "gh", return_value=json.dumps(response)) as gh:
            result = github_api.pages(REPO, "branches?per_page=100")
        self.assertEqual([item["name"] for item in result], ["main", "feature"])
        gh.assert_called_once_with("api", "--paginate", "--slurp", f"repos/{REPO}/branches?per_page=100", token=None)

    def test_get_requires_object_and_labels_cannot_silently_disappear(self):
        for response in ("", "[]", "null", "true"):
            with patch.object(github_api, "gh", return_value=response):
                with self.assertRaises(github_api.GitHubError):
                    github_api.api(REPO, "pulls/1")
        for labels in ([None], ["review-in-progress"], [{"name": 1}], [{"name": ""}]):
            with self.assertRaises(github_api.GitHubError):
                github_api.labels({"labels": labels})

    def test_new_queued_check_without_timestamp_supersedes_old_success(self):
        old = {"id": 1, "name": "verify", "started_at": T1, "status": "completed", "conclusion": "success"}
        new = {"id": 2, "name": "verify", "started_at": None, "status": "queued", "conclusion": None}
        self.assertEqual(github_api.latest_check_results([new, old])["verify"], new)

    def test_check_runs_reject_wrong_sha_and_malformed_producer(self):
        good = {"head_sha": HEAD, "app": {"id": 15368}, "status": "completed"}
        for row in ({**good, "head_sha": BASE}, {**good, "app": "github-actions"}):
            with patch.object(github_api, "pages", return_value=[row]):
                with self.assertRaises(github_api.GitHubError):
                    github_api.check_runs(REPO, HEAD)

    def test_status_order_rejects_naive_timestamp_and_conflicting_duplicates(self):
        row = {"context": "protected-path-review", "created_at": T1, "id": 1, "state": "success"}
        with self.assertRaises(github_api.GitHubError):
            github_api.latest_status_results([{**row, "created_at": "2026-01-01"}])
        with self.assertRaises(github_api.GitHubError):
            github_api.latest_status_results([row, {**row, "state": "failure"}])


class TrustedProducerTests(unittest.TestCase):
    def test_exact_main_environment_installation_and_bot_are_verified(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api()
        with publisher_environment(), api_patch, pages_patch as pages, user_patch, jwt_patch, repos_patch:
            self.assertEqual(github_api.trusted_producer_identity(REPO), PRODUCER)
        branch_calls = [call for call in pages.call_args_list if call.args[1] == "branches?per_page=100"]
        self.assertEqual(len(branch_calls), 1)
        self.assertNotIn("collection_key", branch_calls[0].kwargs)

    def test_wrong_installed_app_is_not_ready(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(installation={
            "id": 12345, "app_id": STATUS_APP_ID + 1, "app_slug": "zen-status-publisher",
            "repository_selection": "selected", "permissions": {"statuses": "write"},
        })
        with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "installation"):
                github_api.trusted_producer_identity(REPO)

    def test_protected_branch_environment_is_ready_when_main_is_the_only_protected_branch(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(branch_policy={
            "protected_branches": True, "custom_branch_policies": False,
        })
        with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            self.assertEqual(github_api.trusted_producer_identity(REPO), PRODUCER)

    def test_environment_rejects_an_additional_protected_branch(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(
            branches=[{"name": "main", "protected": True}, {"name": "release", "protected": True}])
        with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "only protected deployment branch"):
                github_api.trusted_producer_identity(REPO)

    def test_custom_exact_main_allowlist_is_not_a_secret_injection_boundary(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(
            branch_policy={"protected_branches": False, "custom_branch_policies": True})
        with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "protected branches only"):
                github_api.trusted_producer_identity(REPO)

    def test_malformed_protected_branch_inventory_fails_closed(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(
            branches=[{"name": "main"}])
        with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "branch inventory is malformed"):
                github_api.trusted_producer_identity(REPO)

    def test_unprotected_main_is_not_a_valid_environment_target(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(branch={"name": "main", "protected": False})
        with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "main to be protected"):
                github_api.trusted_producer_identity(REPO)

    def test_missing_private_key_secret_is_not_ready(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(secrets=[])
        with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "private-key secret"):
                github_api.trusted_producer_identity(REPO)

    def test_malformed_installation_id_or_overbroad_permissions_is_not_ready(self):
        full_permissions = {**github_api.STATUS_PUBLISHER_APP_PERMISSIONS, "metadata": "read"}
        for installation in (
            {"id": "12345", "app_id": STATUS_APP_ID, "app_slug": "zen-status-publisher",
             "repository_selection": "selected", "permissions": full_permissions},
            {"id": 12345, "app_id": STATUS_APP_ID, "app_slug": "zen-status-publisher",
             "repository_selection": "selected", "permissions": {
                 **full_permissions, "contents": "write",
             }},
            {"id": 12345, "app_id": STATUS_APP_ID, "app_slug": "zen-status-publisher",
             "repository_selection": "all", "permissions": full_permissions},
        ):
            api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(installation=installation)
            with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
                with self.assertRaises(github_api.GitHubError):
                    github_api.trusted_producer_identity(REPO)

    def test_installation_selected_for_another_repository_is_not_ready(self):
        api_patch, pages_patch, app_patch, jwt_patch, repos_patch = readiness_api(
            installed_repositories=[
                {"id": 99, "full_name": REPO},
                {"id": 100, "full_name": "owner/another-repo"},
            ])
        with publisher_environment(), api_patch, pages_patch, app_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "this repository only"):
                github_api.trusted_producer_identity(REPO)

    def test_installation_repository_scope_api_failure_blocks_readiness(self):
        api_patch, pages_patch, app_patch, jwt_patch, repos_patch = readiness_api()
        with publisher_environment(), api_patch, pages_patch, app_patch, jwt_patch, \
             patch.object(github_api, "pages_global", side_effect=github_api.GitHubError("permission denied")):
            with self.assertRaisesRegex(github_api.GitHubError, "permission denied"):
                github_api.trusted_producer_identity(REPO)

    def test_bot_login_and_user_id_must_match_installed_app_slug(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(
            bot_data={"login": BOT_LOGIN, "id": BOT_ID + 1, "type": "Bot"})
        with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "bot login and numeric user ID"):
                github_api.trusted_producer_identity(REPO)

    def test_bot_login_variable_must_match_installed_app_slug(self):
        variables = [
            {"name": github_api.STATUS_PUBLISHER_APP_ID, "value": str(STATUS_APP_ID)},
            {"name": github_api.STATUS_PUBLISHER_BOT_LOGIN, "value": "another-app[bot]"},
            {"name": github_api.STATUS_PUBLISHER_BOT_USER_ID, "value": str(BOT_ID)},
        ]
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(variables=variables)
        with publisher_environment(GOVERNANCE_STATUS_PUBLISHER_BOT_LOGIN="another-app[bot]"), \
             api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "App slug"):
                github_api.trusted_producer_identity(REPO)

    def test_wrong_workflow_ref_and_wrong_default_branch_fail_closed(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api()
        with publisher_environment(GITHUB_WORKFLOW_REF=f"{REPO}/.github/workflows/other.yml@refs/heads/main"), \
             api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "consolidated publisher workflow"):
                github_api.trusted_producer_identity(REPO)
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api(repo={"default_branch": "trunk"})
        with publisher_environment(), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "default branch"):
                github_api.trusted_producer_identity(REPO)

    def test_runtime_publisher_requires_environment_secret_and_exact_variables(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api()
        with publisher_environment(GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY=""), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "private-key value is unavailable"):
                github_api.trusted_producer_identity(REPO)

    def test_readiness_fails_closed_on_api_errors(self):
        with publisher_environment(), patch.object(
            github_api, "configured_producer_session", side_effect=github_api.GitHubError("API unavailable")
        ):
            self.assertFalse(repo_policy.trusted_producer_ready(REPO))

    def test_repo_policy_trusted_readiness_requires_the_exact_publisher_workflow(self):
        with publisher_environment(GITHUB_WORKFLOW_REF=f"{REPO}/.github/workflows/other.yml@refs/heads/main"), \
             patch.object(github_api, "configured_producer_identity", return_value=PRODUCER):
            self.assertFalse(repo_policy.trusted_producer_ready(REPO))

    def test_owner_policy_readiness_uses_app_token_for_privileged_metadata(self):
        api_patch, pages_patch, app_patch, jwt_patch, repos_patch = readiness_api()
        with publisher_environment(), api_patch, pages_patch, app_patch, jwt_patch, repos_patch, \
             patch.object(github_api, "api") as privileged_api, \
             patch.object(github_api, "pages") as privileged_pages:
            privileged_api.side_effect = [
                {"default_branch": "main"},
                {"name": github_api.STATUS_PUBLISHER_ENVIRONMENT, "protection_rules": [],
                 "deployment_branch_policy": {"protected_branches": True, "custom_branch_policies": False}},
                {"required_status_checks": {"strict": True}},
            ]
            privileged_pages.side_effect = [
                [{"name": "main", "protected": True}],
                [{"name": github_api.STATUS_PUBLISHER_PRIVATE_KEY}],
                [
                    {"name": github_api.STATUS_PUBLISHER_APP_ID, "value": str(STATUS_APP_ID)},
                    {"name": github_api.STATUS_PUBLISHER_BOT_LOGIN, "value": BOT_LOGIN},
                    {"name": github_api.STATUS_PUBLISHER_BOT_USER_ID, "value": str(BOT_ID)},
                ],
            ]
            identity, token = github_api.configured_producer_session(REPO)
        self.assertEqual(identity, PRODUCER)
        self.assertEqual(token, "full-installation-token")
        # GitHub's environment REST endpoints are rooted at /repos/owner/repo/
        # environments, NOT /actions/environments. Check the actual paths and
        # collection shapes rather than just the order of mocked responses.
        self.assertEqual([call.args for call in privileged_api.call_args_list], [
            (REPO, ""), (REPO, "environments/governance-status-publisher"),
            (REPO, "branches/main/protection"),
        ])
        self.assertEqual([call.args for call in privileged_pages.call_args_list], [
            (REPO, "branches?per_page=100"),
            (REPO, "environments/governance-status-publisher/secrets?per_page=100"),
            (REPO, "environments/governance-status-publisher/variables?per_page=100"),
        ])
        self.assertEqual([call.kwargs.get("collection_key") for call in privileged_pages.call_args_list],
                         [None, "secrets", "variables"])
        self.assertTrue(all(call.kwargs.get("token") == token for call in privileged_api.call_args_list))
        self.assertTrue(all(call.kwargs.get("token") == token for call in privileged_pages.call_args_list))

    def test_readiness_token_is_read_only_and_app_jwt_verifies_app_and_installation(self):
        app_data = {
            "id": STATUS_APP_ID, "slug": PRODUCER["app_slug"],
            "permissions": {**github_api.STATUS_PUBLISHER_APP_PERMISSIONS, "metadata": "read"},
        }
        installation = {
            "id": PRODUCER["installation_id"], "app_id": STATUS_APP_ID,
            "app_slug": PRODUCER["app_slug"], "repository_selection": "selected",
            "permissions": {**github_api.STATUS_PUBLISHER_APP_PERMISSIONS, "metadata": "read"},
        }
        read_token = {
            "token": "full-installation-token",
            "expires_at": (datetime.now(timezone.utc) + timedelta(minutes=5)).isoformat(),
            "permissions": {
                "administration": "read", "actions": "read", "environments": "read", "metadata": "read",
            },
        }
        repo_data = {"default_branch": "main"}
        environment = {
            "name": github_api.STATUS_PUBLISHER_ENVIRONMENT, "protection_rules": [],
            "deployment_branch_policy": {"protected_branches": True, "custom_branch_policies": False},
        }
        protection_data = {"required_status_checks": {"strict": True}}
        with publisher_environment(), \
             patch.object(github_api, "create_app_jwt", return_value="app-jwt"), \
             patch.object(github_api, "api_global", side_effect=[app_data, read_token]) as app_api, \
             patch.object(github_api, "api_bearer", return_value=installation) as installation_api, \
             patch.object(github_api, "api_public", return_value={
                 "login": BOT_LOGIN, "id": BOT_ID, "type": "Bot",
             }), \
             patch.object(github_api, "pages_global", return_value=[{"id": 99, "full_name": REPO}]), \
             patch.object(github_api, "api", side_effect=[repo_data, environment, protection_data]) as repo_api, \
             patch.object(github_api, "pages", side_effect=[
                 [{"name": "main", "protected": True}],
                 [{"name": github_api.STATUS_PUBLISHER_PRIVATE_KEY}],
                 [
                     {"name": github_api.STATUS_PUBLISHER_APP_ID, "value": str(STATUS_APP_ID)},
                     {"name": github_api.STATUS_PUBLISHER_BOT_LOGIN, "value": BOT_LOGIN},
                     {"name": github_api.STATUS_PUBLISHER_BOT_USER_ID, "value": str(BOT_ID)},
                 ],
             ]):
            identity, token = github_api.configured_producer_session(REPO)
        self.assertEqual(identity, PRODUCER)
        self.assertEqual(token, "full-installation-token")
        self.assertEqual(app_api.call_args_list[0].args, ("app",))
        self.assertEqual(app_api.call_args_list[0].kwargs["token"], "app-jwt")
        self.assertEqual(app_api.call_args_list[1].args, (
            f"app/installations/{PRODUCER['installation_id']}/access_tokens",
        ))
        self.assertEqual(app_api.call_args_list[1].kwargs["body"], {
            "permissions": {"administration": "read", "actions": "read", "environments": "read"},
        })
        self.assertEqual(app_api.call_args_list[1].kwargs["token"], "app-jwt")
        installation_api.assert_called_once_with(f"repos/{REPO}/installation", token="app-jwt")
        self.assertTrue(all(call.kwargs.get("token") == token for call in repo_api.call_args_list))

    def test_local_owner_readiness_verifies_key_and_exact_installation_without_workflow_ref(self):
        api_patch, pages_patch, user_patch, jwt_patch, repos_patch = readiness_api()
        with publisher_environment(
            GITHUB_ACTIONS="false",
            GITHUB_WORKFLOW_REF=f"{REPO}/.github/workflows/local-owner-setup.yml@refs/heads/main",
        ), api_patch, pages_patch, user_patch, jwt_patch, repos_patch:
            self.assertTrue(github_api.configured_producer_ready(REPO))

    def test_local_owner_readiness_cannot_be_used_from_a_hosted_job(self):
        with publisher_environment(), \
             patch.object(github_api, "configured_producer_session") as session:
            self.assertFalse(github_api.configured_producer_ready(REPO))
        session.assert_not_called()

    def test_status_creator_is_bot_identity_not_app_id(self):
        status = {"creator": {"login": BOT_LOGIN, "id": BOT_ID}}
        self.assertTrue(github_api.is_trusted_producer_status(status, REPO, identity=PRODUCER))
        self.assertFalse(github_api.is_trusted_producer_status(
            {**status, "creator": {"login": BOT_LOGIN, "id": STATUS_APP_ID}}, REPO, identity=PRODUCER))
        self.assertFalse(github_api.is_trusted_producer_status(
            {**status, "creator": {"login": "github-actions[bot]", "id": BOT_ID}}, REPO, identity=PRODUCER))

    def test_status_publisher_token_verifies_private_key_app_and_scopes_to_repo(self):
        expires = (datetime.now(timezone.utc) + timedelta(minutes=5)).isoformat()
        with publisher_environment(
            GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY="-----BEGIN PRIVATE KEY-----\nfake\n-----END PRIVATE KEY-----",
            GOVERNANCE_STATUS_PUBLISHER_APP_ID=str(STATUS_APP_ID),
            GOVERNANCE_STATUS_PUBLISHER_BOT_LOGIN=BOT_LOGIN,
            GOVERNANCE_STATUS_PUBLISHER_BOT_USER_ID=str(BOT_ID),
        ), patch.object(github_api, "trusted_producer_identity", return_value=PRODUCER), \
             patch.object(github_api, "create_app_jwt", return_value="app-jwt"), \
             patch.object(github_api, "api_global", return_value={
                 "token": "installation-token", "expires_at": expires,
                 "permissions": {"statuses": "write"},
             }) as api_global:
            self.assertEqual(github_api.installation_access_token(REPO, PRODUCER), "installation-token")
        self.assertEqual(api_global.call_args.kwargs["body"], {
            "repositories": ["repo"], "permissions": {"statuses": "write"},
        })

    def test_wrong_private_key_app_identity_prevents_readiness(self):
        api_patch, pages_patch, app_patch, jwt_patch, repos_patch = readiness_api(
            app_data={"id": STATUS_APP_ID + 1, "slug": PRODUCER["app_slug"],
                      "permissions": {"statuses": "write"}})
        with publisher_environment(), api_patch, pages_patch, app_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "Private key"):
                github_api.trusted_producer_identity(REPO)

    def test_app_metadata_permissions_must_include_exact_read_scopes_and_status_write(self):
        api_patch, pages_patch, app_patch, jwt_patch, repos_patch = readiness_api(
            app_data={"id": STATUS_APP_ID, "slug": PRODUCER["app_slug"],
                      "permissions": {"metadata": "read", "statuses": "write",
                                      "administration": "read", "actions": "read"}})
        with publisher_environment(), api_patch, pages_patch, app_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "Administration:read"):
                github_api.trusted_producer_identity(REPO)

    def test_app_and_installation_must_have_all_exact_read_scopes(self):
        required = {**github_api.STATUS_PUBLISHER_APP_PERMISSIONS, "metadata": "read"}
        for missing in ("administration", "actions", "environments", "statuses"):
            reduced = {key: value for key, value in required.items() if key != missing}
            api_patch, pages_patch, app_patch, jwt_patch, repos_patch = readiness_api(
                app_data={"id": STATUS_APP_ID, "slug": PRODUCER["app_slug"], "permissions": reduced})
            with self.subTest(app_missing=missing), publisher_environment(), api_patch, pages_patch, app_patch, jwt_patch, repos_patch:
                with self.assertRaisesRegex(github_api.GitHubError, "Administration:read"):
                    github_api.configured_producer_identity(REPO)
        for missing in ("administration", "actions", "environments", "statuses"):
            reduced = {key: value for key, value in required.items() if key != missing}
            api_patch, pages_patch, app_patch, jwt_patch, repos_patch = readiness_api(
                installation={
                    "id": 12345, "app_id": STATUS_APP_ID, "app_slug": PRODUCER["app_slug"],
                    "repository_selection": "selected", "permissions": reduced,
                })
            with self.subTest(installation_missing=missing), publisher_environment(), api_patch, pages_patch, app_patch, jwt_patch, repos_patch:
                with self.assertRaisesRegex(github_api.GitHubError, "installation"):
                    github_api.configured_producer_identity(REPO)
        read_permissions = {
            **{key: value for key, value in github_api.STATUS_PUBLISHER_APP_PERMISSIONS.items()
               if key != "statuses"},
            "metadata": "read",
        }
        for missing in ("administration", "actions", "environments"):
            reduced = {key: value for key, value in read_permissions.items() if key != missing}
            expiry = (datetime.now(timezone.utc) + timedelta(minutes=5)).isoformat()
            api_patch, pages_patch, app_patch, jwt_patch, repos_patch = readiness_api(
                full_token={"token": "full-installation-token", "expires_at": expiry,
                            "permissions": reduced})
            with self.subTest(read_token_missing=missing), publisher_environment(), api_patch, pages_patch, app_patch, jwt_patch, repos_patch:
                with self.assertRaisesRegex(github_api.GitHubError, "read token lacks exact"):
                    github_api.configured_producer_identity(REPO)

    def test_hosted_branch_protection_read_uses_only_trusted_app_token(self):
        protection = {"required_status_checks": {"strict": True}}
        with publisher_environment(), \
             patch.object(github_api, "trusted_producer_session", return_value=(PRODUCER, "app-read-token")), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=repo_policy.ACTIONS_WORKFLOW_POLICY), \
             patch.object(github_api, "api", return_value=protection) as api:
            self.assertEqual(repo_policy._get_protection(REPO), protection)
        api.assert_called_once_with(REPO, "branches/main/protection", token="app-read-token")

    def test_hosted_branch_protection_read_fails_closed_without_app_token(self):
        with publisher_environment(), \
             patch.object(github_api, "trusted_producer_session",
                           side_effect=github_api.GitHubError("App lacks Administration:read")), \
             patch.object(github_api, "api") as api:
            with self.assertRaisesRegex(github_api.GitHubError, "Administration:read"):
                repo_policy._get_protection(REPO)
        api.assert_not_called()

    def test_hosted_policy_dry_run_never_falls_back_to_github_token_for_protection(self):
        repo_data = dict(repo_policy.REPOSITORY_SETTINGS)
        with publisher_environment(), \
             patch.object(github_api, "api", return_value=repo_data) as api, \
             patch.object(github_api, "configured_producer_session",
                           side_effect=github_api.GitHubError("App read scope denied")):
            with self.assertRaisesRegex(ValueError, "GITHUB_TOKEN cannot read branch protection"):
                repo_policy.configure(REPO, apply=False)
        self.assertEqual(api.call_count, 1)
        api.assert_called_once_with(REPO, "")

    def test_status_publisher_workflows_do_not_request_unsupported_token_permissions(self):
        root = Path(__file__).resolve().parents[1]
        publisher = (root / ".github/workflows/governance-status-publisher.yml").read_text(encoding="utf-8")
        setup = (root / ".github/workflows/governance-setup.yml").read_text(encoding="utf-8")
        for workflow in (publisher, setup):
            self.assertNotIn("administration: read", workflow)
            self.assertNotIn("environments: read", workflow)
        self.assertIn("environment: governance-status-publisher", setup)
        self.assertIn("GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY: ${{ secrets.GOVERNANCE_STATUS_PUBLISHER_PRIVATE_KEY }}", setup)
        self.assertIn("GOVERNANCE_STATUS_PUBLISHER_APP_ID: ${{ vars.GOVERNANCE_STATUS_PUBLISHER_APP_ID }}", setup)
        self.assertIn("GOVERNANCE_STATUS_PUBLISHER_BOT_LOGIN: ${{ vars.GOVERNANCE_STATUS_PUBLISHER_BOT_LOGIN }}", setup)
        self.assertIn("GOVERNANCE_STATUS_PUBLISHER_BOT_USER_ID: ${{ vars.GOVERNANCE_STATUS_PUBLISHER_BOT_USER_ID }}", setup)

    def test_workflow_token_policy_requires_read_only_and_disables_pr_approval(self):
        desired = repo_policy.ACTIONS_WORKFLOW_POLICY
        self.assertTrue(repo_policy._workflow_permissions_match(desired))
        self.assertFalse(repo_policy._workflow_permissions_match({
            **desired, "default_workflow_permissions": "write",
        }))
        self.assertFalse(repo_policy._workflow_permissions_match({
            **desired, "can_approve_pull_request_reviews": True,
        }))

    def test_status_publisher_remains_ready_for_revocation_when_repo_policy_is_unsafe(self):
        for policy in (
            {"default_workflow_permissions": "write", "can_approve_pull_request_reviews": False},
            {"default_workflow_permissions": "read", "can_approve_pull_request_reviews": True},
        ):
            with self.subTest(policy=policy), publisher_environment(), \
                 patch.object(github_api, "trusted_producer_identity", return_value=PRODUCER), \
                 patch.object(github_api, "trusted_producer_session", return_value=(PRODUCER, "app-read-token")), \
                 patch.object(repo_policy, "_get_workflow_permissions", return_value=policy):
                self.assertTrue(repo_policy.trusted_producer_ready(REPO))
                self.assertFalse(repo_policy.trusted_producer_policy_ready(REPO))

    def test_auto_merge_policy_readiness_fails_when_workflow_token_policy_is_unsafe(self):
        unsafe = {"default_workflow_permissions": "write", "can_approve_pull_request_reviews": True}
        with publisher_environment(), \
             patch.object(github_api, "trusted_producer_session", return_value=(PRODUCER, "app-read-token")), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=unsafe):
            self.assertFalse(auto_merge.policy_ready(REPO))

    def test_batch_failure_cleanup_publishes_revocation_when_only_repo_policy_is_unsafe(self):
        unsafe = {"default_workflow_permissions": "write", "can_approve_pull_request_reviews": True}
        item = {
            "number": 1, "state": "open", "base": {"ref": "main"}, "head": {"sha": HEAD},
            "auto_merge": {"enabled": True}, "labels": [{"name": "stage-batch-authorized"}],
        }
        with publisher_environment(), \
             patch.object(github_api, "trusted_producer_identity", return_value=PRODUCER), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=unsafe), \
             patch.object(auto_merge, "publish_status") as publish, \
             patch.object(auto_merge, "_remove_authorization") as remove:
            auto_merge._disable_batch(REPO, [item])
        publish.assert_called_once_with(REPO, HEAD, False)
        remove.assert_called_once()

    def test_evaluate_batch_policy_exception_revokes_status_and_disables_native_request(self):
        unsafe = {"default_workflow_permissions": "write", "can_approve_pull_request_reviews": True}
        item = {
            "number": 1, "state": "open", "base": {"ref": "main"}, "head": {"sha": HEAD},
            "auto_merge": {"enabled": True}, "labels": [{"name": "stage-batch-authorized"}],
        }
        auth = {"manifest": {1: HEAD}, "candidate": BASE, "base": BASE, "branch": "candidate"}
        roadmap = {"number": 99}
        with publisher_environment(), \
             patch.object(github_api, "trusted_producer_identity", return_value=PRODUCER), \
             patch.object(github_api, "trusted_producer_session", return_value=(PRODUCER, "app-read-token")), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=unsafe), \
             patch.object(github_api, "pages", return_value=[item]), \
             patch.object(auto_merge, "fetch_prs", return_value=[item]), \
             patch.object(auto_merge, "_cleanup_inventory", return_value=([item], [])), \
             patch.object(auto_merge, "active_roadmap", return_value=roadmap), \
             patch.object(auto_merge, "load_authorization", return_value=auth), \
             patch.object(auto_merge, "_validated_snapshot", return_value=(auth, [item], "snapshot")), \
             patch.object(auto_merge, "publish_status") as publish, \
             patch.object(github_api, "api", side_effect=[item, {**item, "auto_merge": None}]), \
             patch.object(github_api, "gh") as gh:
            passed, detail = auto_merge.evaluate_batch(REPO, enable=True, mutate=True)
        self.assertFalse(passed)
        self.assertIn("branch protection", detail)
        self.assertEqual(publish.call_count, 2)
        self.assertTrue(all(call.args[2] is False for call in publish.call_args_list))
        self.assertTrue(any("--disable-auto" in call.args for call in gh.call_args_list))
        self.assertTrue(any("DELETE" in call.args for call in gh.call_args_list))

    def test_batch_failure_cleanup_does_not_claim_status_revocation_without_app_credentials(self):
        item = {
            "number": 1, "state": "open", "base": {"ref": "main"}, "head": {"sha": HEAD},
            "auto_merge": {"enabled": True}, "labels": [{"name": "stage-batch-authorized"}],
        }
        with publisher_environment(), \
             patch.object(github_api, "trusted_producer_identity",
                           side_effect=github_api.GitHubError("App credentials unavailable")), \
             patch.object(auto_merge, "publish_status") as publish, \
             patch.object(auto_merge, "_remove_authorization") as remove, \
             redirect_stderr(io.StringIO()) as stderr:
            auto_merge._disable_batch(REPO, [item])
        publish.assert_not_called()
        remove.assert_called_once()
        self.assertIn("requires manual review", stderr.getvalue())

    def test_local_owner_apply_sets_and_reads_back_workflow_token_policy(self):
        unsafe = {"default_workflow_permissions": "write", "can_approve_pull_request_reviews": True}
        safe = dict(repo_policy.ACTIONS_WORKFLOW_POLICY)
        with patch.object(repo_policy, "_get_workflow_permissions", side_effect=[unsafe, safe]) as readback, \
             patch.object(github_api, "api") as api:
            result = repo_policy._ensure_workflow_permissions(REPO, "app-read-token", apply=True)
        self.assertEqual(result, safe)
        self.assertEqual(readback.call_args_list[0].args, (REPO, "app-read-token"))
        self.assertEqual(readback.call_args_list[1].args, (REPO, "app-read-token"))
        api.assert_called_once_with(
            REPO, "actions/permissions/workflow", method="PUT", body=repo_policy.ACTIONS_WORKFLOW_POLICY,
        )

    def test_local_owner_apply_fails_closed_if_workflow_token_policy_does_not_converge(self):
        unsafe = {"default_workflow_permissions": "write", "can_approve_pull_request_reviews": True}
        with patch.object(repo_policy, "_get_workflow_permissions", return_value=unsafe), \
             patch.object(github_api, "api") as api:
            with self.assertRaisesRegex(ValueError, "did not converge"):
                repo_policy._ensure_workflow_permissions(REPO, "app-read-token", apply=True)
        api.assert_called_once()

    def test_environment_variables_must_be_exact_and_complete(self):
        variables = [
            {"name": github_api.STATUS_PUBLISHER_APP_ID, "value": str(STATUS_APP_ID)},
            {"name": github_api.STATUS_PUBLISHER_BOT_LOGIN, "value": BOT_LOGIN},
        ]
        api_patch, pages_patch, app_patch, jwt_patch, repos_patch = readiness_api(variables=variables)
        with publisher_environment(), api_patch, pages_patch, app_patch, jwt_patch, repos_patch:
            with self.assertRaisesRegex(github_api.GitHubError, "three dedicated identity variables"):
                github_api.trusted_producer_identity(REPO)

    def test_status_idempotence_only_skips_own_dedicated_bot_status(self):
        current = {"creator": {"login": BOT_LOGIN, "id": BOT_ID},
                   "state": "success", "description": "same"}
        with patch.object(github_api, "trusted_producer_identity", return_value=PRODUCER), \
             patch.object(github_api, "latest_status_results", return_value={"protected-path-review": current}), \
             patch.object(github_api, "pages", return_value=[]), \
             patch.object(github_api, "installation_access_token") as token, \
             patch.object(github_api, "api") as api:
            protected._publish_status(REPO, HEAD, "success", "same")
        token.assert_not_called()
        api.assert_not_called()

    def test_status_idempotence_does_not_trust_actions_bot_or_wrong_creator(self):
        current = {"creator": {"login": "github-actions[bot]", "id": github_api.GITHUB_ACTIONS_BOT_ID},
                   "state": "success", "description": "same"}
        with patch.object(github_api, "trusted_producer_identity", return_value=PRODUCER), \
             patch.object(github_api, "latest_status_results", return_value={"protected-path-review": current}), \
             patch.object(github_api, "pages", return_value=[]), \
             patch.object(github_api, "installation_access_token", return_value="app-token"), \
             patch.object(github_api, "api") as api:
            protected._publish_status(REPO, HEAD, "success", "same")
        api.assert_called_once()
        self.assertEqual(api.call_args.kwargs["token"], "app-token")

    def test_revocation_receipt_from_wrong_bot_fails_closed(self):
        receipt = {"context": "protected-path-review", "state": "failure",
                   "creator": {"login": "github-actions[bot]", "id": github_api.GITHUB_ACTIONS_BOT_ID},
                   "description": f"Protected-path revocation PR #1 at {T2}"}
        with self.assertRaisesRegex(ValueError, "untrusted status creator"):
            protected.has_exact_disposition(
                REPO, 1, HEAD, [comment(f"/approve-protected-path {HEAD}")],
                statuses=[receipt], producer_identity=PRODUCER)


class PolicyTests(unittest.TestCase):
    def test_final_enablement_requires_active_coordinator_not_maintenance_or_disabled(self):
        active = {"name": "GOVERNANCE_ROLLOUT_MODE", "value": "active"}
        workflow = {"path": ".github/workflows/governance-status-publisher.yml", "state": "active"}
        with patch.object(github_api, "api", side_effect=[active, workflow]):
            repo_policy._require_active_coordinator(REPO)
        for mode, current in (({**active, "value": "maintenance"}, workflow),
                              (active, {**workflow, "state": "disabled_manually"}),
                              ({}, workflow)):
            with self.subTest(mode=mode, workflow=current), patch.object(github_api, "api", side_effect=[mode, current]):
                with self.assertRaisesRegex(ValueError, "active rollout mode"):
                    repo_policy._require_active_coordinator(REPO)

    def _bootstrap_pr(self, *, author="owner", base_sha=BASE, changed_files=1):
        return {
            "number": 1, "state": "open", "draft": False,
            "user": {"login": author}, "changed_files": changed_files,
            "head": {"sha": HEAD},
            "base": {"ref": "main", "sha": base_sha, "repo": {"full_name": REPO}},
            "body": "Implementation session: implement-token",
            "labels": [{"name": "agent-verified"}],
        }

    def _run_bootstrap_contexts(self, *, pr_value=None, fresh_pr=None,
                                codeowners="/scripts/ @owner\n", files=None,
                                main_shas=None, runs=None, peer=True, comments=None):
        pr_value = pr_value or self._bootstrap_pr()
        fresh_pr = fresh_pr or pr_value
        files = files if files is not None else [{"filename": "scripts/entry.py", "status": "modified"}]
        comments = comments if comments is not None else [comment(f"/approve-protected-path {HEAD}")]
        runs = runs if runs is not None else {
            name: {"head_sha": HEAD, "app": {"id": github_api.GITHUB_ACTIONS_APP_ID},
                   "status": "completed", "conclusion": "success"}
            for name in ("verify", "pr-check")
        }
        # Real protected-path evaluation re-reads both the PR and trusted main.
        pr_reads = iter((pr_value, pr_value, pr_value, fresh_pr))
        main_reads = iter(main_shas or (BASE, BASE, BASE, BASE))

        def api(_repo, endpoint, **_kwargs):
            if endpoint == "pulls/1":
                return next(pr_reads)
            if endpoint == "git/ref/heads/main":
                return {"object": {"sha": next(main_reads)}}
            raise AssertionError(endpoint)

        def pages(_repo, endpoint, **_kwargs):
            if endpoint == "pulls/1/files?per_page=100":
                return files
            if endpoint == f"commits/{HEAD}/statuses?per_page=100":
                return []
            raise AssertionError(endpoint)

        # The real verifier is tested with ClaimBot lifecycle fixtures elsewhere.
        # This fixture represents a separate review session on the same account.
        evidence = pr_evidence.PeerEvidence(HEAD, "review-token", "owner", "PASS", 1, 2, 3) if peer else None
        with patch.object(github_api, "api", side_effect=api), \
             patch.object(github_api, "pages", side_effect=pages), \
             patch.object(github_api, "comment_pages", return_value=comments), \
             patch.object(protected, "_current_codeowners", return_value=codeowners), \
             patch.object(github_api, "check_runs", return_value=list(runs.values())), \
             patch.object(github_api, "latest_check_results", return_value=runs), \
             patch.object(pr_evidence, "peer_verification", return_value=evidence):
            return repo_policy._check_bootstrap_contexts(REPO, 1)

    def test_bootstrap_accepts_same_account_independent_session_without_collaborator_lookup(self):
        ok, detail = self._run_bootstrap_contexts()
        self.assertTrue(ok, detail)
        self.assertIn("independent peer PASS/release", detail)

    def test_bootstrap_requires_current_exact_head_actions_checks(self):
        runs = {
            name: {"head_sha": HEAD, "app": {"id": github_api.GITHUB_ACTIONS_APP_ID},
                   "status": "completed", "conclusion": "success"}
            for name in ("verify", "pr-check")
        }
        for invalid in (
            {**runs, "pr-check": {**runs["pr-check"], "conclusion": "failure"}},
            {**runs, "pr-check": {**runs["pr-check"], "app": {"id": 1}}},
            {**runs, "pr-check": {**runs["pr-check"], "head_sha": BASE}},
            {"verify": runs["verify"]},
        ):
            with self.subTest(invalid=invalid):
                ok, _ = self._run_bootstrap_contexts(runs=invalid)
                self.assertFalse(ok)

    def test_bootstrap_requires_released_exact_head_peer_pass_even_for_unprotected_paths(self):
        for filename in ("scripts/entry.py", "README.md"):
            with self.subTest(filename=filename):
                ok, detail = self._run_bootstrap_contexts(
                    peer=False, files=[{"filename": filename, "status": "modified"}],
                )
                self.assertFalse(ok)
                self.assertIn("independent peer PASS and ClaimBot release", detail)

    def test_bootstrap_requires_owner_disposition_for_protected_paths_and_renames(self):
        for files in (
            [{"filename": "scripts/entry.py", "status": "modified"}],
            [{"filename": "README.md", "previous_filename": "scripts/entry.py", "status": "renamed"}],
        ):
            with self.subTest(files=files):
                for comments in ([], [comment(f"/approve-protected-path {BASE}")],
                                 [comment(f"/approve-protected-path {HEAD}", updated=T2)],
                                 [comment(f"/approve-protected-path {HEAD}"),
                                  comment(f"/revoke-protected-path {HEAD}", created=T2)]):
                    ok, detail = self._run_bootstrap_contexts(files=files, comments=comments)
                    self.assertFalse(ok)
                    self.assertIn("protected-path disposition", detail)
                ok, detail = self._run_bootstrap_contexts(files=files)
                self.assertTrue(ok, detail)

    def test_bootstrap_unprotected_paths_need_no_owner_disposition(self):
        ok, detail = self._run_bootstrap_contexts(
            files=[{"filename": "README.md", "status": "modified"}], comments=[],
        )
        self.assertTrue(ok, detail)

    def test_bootstrap_context_validation_rejects_changed_pr_snapshot(self):
        original = self._bootstrap_pr()
        for changed in (
            {**original, "head": {"sha": BASE}},
            {**original, "user": {"login": "different-author"}},
            {**original, "changed_files": 2},
            {**original, "body": "Implementation session: review-token"},
            {**original, "labels": [{"name": "fix-in-progress"}]},
        ):
            with self.subTest(changed=changed):
                ok, detail = self._run_bootstrap_contexts(pr_value=original, fresh_pr=changed)
                self.assertFalse(ok)
                self.assertIn("changed while checking evidence", detail)

    def test_bootstrap_rechecks_main_before_and_after_pr_snapshot(self):
        for main_shas in ((BASE, BASE, HEAD, BASE), (BASE, BASE, BASE, HEAD)):
            with self.subTest(main_shas=main_shas):
                ok, detail = self._run_bootstrap_contexts(main_shas=main_shas)
                self.assertFalse(ok)
                self.assertIn("changed" if main_shas[2] == HEAD else "advanced", detail)

    def test_bootstrap_evidence_fails_closed_on_malformed_codeowners_and_stale_base(self):
        ok, detail = self._run_bootstrap_contexts(codeowners="/scripts/ @owner\nmalformed\n")
        self.assertFalse(ok)
        self.assertIn("Malformed CODEOWNERS", detail)
        ok, detail = self._run_bootstrap_contexts(pr_value=self._bootstrap_pr(base_sha=HEAD))
        self.assertFalse(ok)
        self.assertIn("base SHA is stale", detail)
        ok, detail = self._run_bootstrap_contexts(pr_value=self._bootstrap_pr(changed_files=3000))
        self.assertFalse(ok)
        self.assertIn("below 3,000", detail)

    def test_bootstrap_rejects_incomplete_file_inventory(self):
        ok, detail = self._run_bootstrap_contexts(files=[{"filename": "scripts/entry.py"}])
        self.assertFalse(ok)
        self.assertIn("status is missing or unrecognized", detail)
        ok, detail = self._run_bootstrap_contexts(
            files=[{"filename": "scripts/entry.py", "status": "modified"},
                   {"filename": "README.md", "status": "modified"}],
        )
        self.assertFalse(ok)
        self.assertIn("exact PR file count", detail)


    def test_emergency_outage_brake_locks_exact_policy_without_removing_merge_methods(self):
        policy = repo_policy._expected_protection(STATUS_APP_ID)
        locked = {**policy, "lock_branch": {"enabled": True}}
        current = {**repo_policy.REPOSITORY_SETTINGS, "owner": {"login": "owner"},
                   "default_branch": "main", "permissions": {"admin": True}}
        readback = {**current, "allow_auto_merge": False}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
             patch.object(github_api, "api_global", return_value={"login": "owner"}), \
             patch.object(github_api, "api", side_effect=[current, {}, readback, {}, readback]) as api, \
             patch.object(repo_policy, "_get_protection", side_effect=[policy, policy, locked, locked]), \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(github_api, "pages", return_value=[]):
            self.assertEqual(repo_policy.emergency_disable_merges(REPO),
                             {"allow_auto_merge": False, "main_locked": True})
        writes = [call for call in api.call_args_list if call.kwargs.get("method")]
        self.assertEqual(len(writes), 2)
        self.assertEqual(writes[0].kwargs["body"], {"allow_auto_merge": False})
        self.assertEqual(writes[1].args, (REPO, "branches/main/protection"))
        self.assertEqual(writes[1].kwargs["body"], {**repo_policy._protection_payload(STATUS_APP_ID), "lock_branch": True})
        self.assertFalse(repo_policy._protection_match(locked, STATUS_APP_ID))

    def test_emergency_outage_brake_rejects_unknown_or_unprotected_main_but_disables_auto(self):
        policy = repo_policy._expected_protection(STATUS_APP_ID)
        current = {"owner": {"login": "owner"}, "default_branch": "main", "permissions": {"admin": True}, "allow_auto_merge": False}
        for invalid in (None, repo_policy._bootstrap_protection(),
                        {**policy, "enforce_admins": {"enabled": False}},
                        {**policy, "required_signatures": {"enabled": True}},
                        repo_policy._expected_protection(github_api.GITHUB_ACTIONS_APP_ID)):
            with self.subTest(protection=invalid), patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
                 patch.object(github_api, "api_global", return_value={"login": "owner"}), \
                 patch.object(github_api, "api", return_value=current) as api, \
                 patch.object(repo_policy, "_get_protection", return_value=invalid), \
                 patch.object(repo_policy, "_active_rulesets", return_value=[]), \
                 patch.object(github_api, "pages", return_value=[]):
                with self.assertRaisesRegex(ValueError, "Emergency brake not fully verified"):
                    repo_policy.emergency_disable_merges(REPO)
                self.assertEqual([call.kwargs["body"] for call in api.call_args_list if call.kwargs.get("method")],
                                 [{"allow_auto_merge": False}])

    def test_emergency_outage_brake_is_idempotent_and_requires_native_request_readback(self):
        locked = {**repo_policy._expected_protection(STATUS_APP_ID), "lock_branch": {"enabled": True}}
        current = {**repo_policy.REPOSITORY_SETTINGS, "owner": {"login": "owner"},
                   "default_branch": "main", "permissions": {"admin": True}, "allow_auto_merge": False}
        pending = {"number": 1, "state": "open", "auto_merge": {"enabled": True}}
        for refreshed in ({**pending, "auto_merge": None}, pending):
            with self.subTest(refreshed=refreshed), patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
                 patch.object(github_api, "api_global", return_value={"login": "owner"}), \
                 patch.object(github_api, "api", side_effect=[current, {}, current, pending, refreshed, current]) as api, \
                 patch.object(repo_policy, "_get_protection", return_value=locked), \
                 patch.object(repo_policy, "_active_rulesets", return_value=[]), \
                 patch.object(github_api, "pages", return_value=[{"number": 1}]), \
                 patch.object(github_api, "gh") as gh:
                if refreshed["auto_merge"] is None:
                    self.assertTrue(repo_policy.emergency_disable_merges(REPO)["main_locked"])
                else:
                    with self.assertRaisesRegex(ValueError, "Cannot verify native merge cancellation"):
                        repo_policy.emergency_disable_merges(REPO)
                gh.assert_called_once_with("pr", "merge", "1", "--disable-auto", "-R", REPO)
                self.assertFalse(any(call.kwargs.get("method") == "PUT" for call in api.call_args_list))

    def test_emergency_outage_brake_rejects_nonowner_admin(self):
        current = {"owner": {"login": "owner"}, "permissions": {"admin": True}}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
             patch.object(github_api, "api", return_value=current) as api, \
             patch.object(github_api, "api_global", return_value={"login": "other"}):
            with self.assertRaisesRegex(ValueError, "authenticated repository owner"):
                repo_policy.emergency_disable_merges(REPO)
            api.assert_called_once_with(REPO, "")

    def test_emergency_outage_brake_still_locks_if_auto_merge_disable_fails(self):
        policy = repo_policy._expected_protection(STATUS_APP_ID)
        locked = {**policy, "lock_branch": {"enabled": True}}
        current = {"owner": {"login": "owner"}, "default_branch": "main", "permissions": {"admin": True}, "allow_auto_merge": True}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
             patch.object(github_api, "api_global", return_value={"login": "owner"}), \
             patch.object(github_api, "api", side_effect=[current, github_api.GitHubError("denied"), {}, current]) as api, \
             patch.object(repo_policy, "_get_protection", side_effect=[policy, policy, locked]), \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(github_api, "pages", return_value=[]):
            with self.assertRaisesRegex(ValueError, "Emergency brake not fully verified"):
                repo_policy.emergency_disable_merges(REPO)
            self.assertEqual(api.call_args_list[2].kwargs["body"]["lock_branch"], True)

    def test_emergency_brake_requires_final_unchanged_lock_and_repository_settings(self):
        policy = repo_policy._expected_protection(STATUS_APP_ID)
        locked = {**policy, "lock_branch": {"enabled": True}}
        current = {**repo_policy.REPOSITORY_SETTINGS, "owner": {"login": "owner"},
                   "default_branch": "main", "permissions": {"admin": True}, "allow_auto_merge": False}
        for final_policy, final_repo in (
            (policy, current),
            (locked, {**current, "allow_auto_merge": True}),
            (locked, {**current, "allow_merge_commit": True}),
            (locked, {**current, "default_branch": "other"}),
        ):
            with self.subTest(final_policy=final_policy, final_repo=final_repo), \
                 patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
                 patch.object(github_api, "api_global", return_value={"login": "owner"}), \
                 patch.object(github_api, "api", side_effect=[current, {}, current, final_repo]), \
                 patch.object(repo_policy, "_get_protection", side_effect=[locked, locked, final_policy]), \
                 patch.object(repo_policy, "_active_rulesets", return_value=[]), \
                 patch.object(github_api, "pages", return_value=[]):
                with self.assertRaisesRegex(ValueError, "Emergency brake not fully verified"):
                    repo_policy.emergency_disable_merges(REPO)

    def test_emergency_brake_continues_cancelling_other_requests_after_failure(self):
        locked = {**repo_policy._expected_protection(STATUS_APP_ID), "lock_branch": {"enabled": True}}
        current = {**repo_policy.REPOSITORY_SETTINGS, "owner": {"login": "owner"},
                   "default_branch": "main", "permissions": {"admin": True}, "allow_auto_merge": False}
        pending = {"number": 2, "state": "open", "auto_merge": {"enabled": True}}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
             patch.object(github_api, "api_global", return_value={"login": "owner"}), \
             patch.object(github_api, "api", side_effect=[current, {}, current,
                          github_api.GitHubError("first request denied"), pending, {**pending, "auto_merge": None}]), \
             patch.object(repo_policy, "_get_protection", return_value=locked), \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(github_api, "pages", return_value=[{"number": 1}, {"number": 2}]), \
             patch.object(github_api, "gh") as gh:
            with self.assertRaisesRegex(ValueError, "first request denied"):
                repo_policy.emergency_disable_merges(REPO)
            gh.assert_called_once_with("pr", "merge", "2", "--disable-auto", "-R", REPO)

    def test_emergency_outage_brake_is_not_available_to_hosted_workflows(self):
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}), patch.object(github_api, "api") as api:
            with self.assertRaisesRegex(ValueError, "local repository-admin action"):
                repo_policy.emergency_disable_merges(REPO)
        api.assert_not_called()

    def test_put_payload_uses_booleans_and_explicit_app_binding(self):
        payload = repo_policy._protection_payload(STATUS_APP_ID)
        self.assertIs(payload["enforce_admins"], True)
        self.assertIs(payload["allow_force_pushes"], False)
        self.assertIs(payload["allow_deletions"], False)
        self.assertIs(payload["required_conversation_resolution"], True)
        self.assertEqual(payload["required_pull_request_reviews"], {
            "required_approving_review_count": 0,
            "dismiss_stale_reviews": True,
            "require_code_owner_reviews": False,
            "require_last_push_approval": False,
        })
        self.assertEqual(payload["required_status_checks"]["contexts"], [])
        checks = {row["context"]: row["app_id"] for row in payload["required_status_checks"]["checks"]}
        self.assertEqual(checks, {
            "verify": github_api.GITHUB_ACTIONS_APP_ID,
            "pr-check": github_api.GITHUB_ACTIONS_APP_ID,
            "protected-path-review": STATUS_APP_ID,
            "stage-batch-authorization": STATUS_APP_ID,
        })
        self.assertFalse(repo_policy._protection_match(repo_policy.BRANCH_PROTECTION, STATUS_APP_ID))
        self.assertTrue(repo_policy._protection_match(repo_policy._expected_protection(STATUS_APP_ID), STATUS_APP_ID))

    def test_hidden_protection_endpoint_cannot_be_treated_as_unprotected(self):
        unavailable = github_api.GitHubError("gh api failed: HTTP 404")
        with patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
             patch.object(github_api, "api", side_effect=[unavailable, {"name": "main", "protected": True}]):
            with self.assertRaisesRegex(ValueError, "Cannot establish"):
                repo_policy._get_protection(REPO)
        with patch.dict("os.environ", {"GITHUB_ACTIONS": ""}), \
             patch.object(github_api, "api", side_effect=[unavailable, {"name": "main", "protected": False}]):
            self.assertIsNone(repo_policy._get_protection(REPO))

    def test_invalid_protection_or_bypass_never_matches(self):
        policy = repo_policy.BRANCH_PROTECTION
        self.assertTrue(repo_policy._protection_match(policy))
        checks = policy["required_status_checks"]
        self.assertFalse(repo_policy._protection_match({**policy, "required_status_checks": {
            **checks, "checks": [*checks["checks"], None]}}))
        self.assertFalse(repo_policy._protection_match({**policy, "required_pull_request_reviews": {
            **policy["required_pull_request_reviews"], "bypass_pull_request_allowances": {"apps": [{"slug": "bad"}]}}}))
        self.assertFalse(repo_policy._settings_match({**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": 1}))

    def test_protection_match_refuses_unknown_or_additional_enabled_controls(self):
        policy = repo_policy._bootstrap_protection()
        # GitHub includes URLs and disabled optional controls in GET responses.
        actual = {
            **policy, "url": "https://api.github.com/protection",
            "required_linear_history": {"enabled": False},
            "required_signatures": {"enabled": False, "url": "https://api.github.com/signatures"},
            "block_creations": {"enabled": False},
        }
        self.assertTrue(repo_policy._bootstrap_protection_match(actual))
        for key in ("required_linear_history", "required_signatures", "block_creations",
                    "future_protection"):
            with self.subTest(key=key):
                self.assertFalse(repo_policy._bootstrap_protection_match({
                    **actual, key: {"enabled": True},
                }))
        self.assertFalse(repo_policy._bootstrap_protection_match({
            **actual, "required_pull_request_reviews": {
                **actual["required_pull_request_reviews"],
                "dismissal_restrictions": {"users": [{"login": "owner"}]},
            },
        }))

    def test_bootstrap_policy_requires_prs_without_native_approvals(self):
        policy = repo_policy._bootstrap_protection()
        self.assertTrue(repo_policy._bootstrap_protection_match(policy))
        reviews = policy["required_pull_request_reviews"]
        self.assertEqual(reviews["required_approving_review_count"], 0)
        self.assertIs(reviews["require_code_owner_reviews"], False)
        for invalid in (
            None, {}, {**reviews, "required_approving_review_count": False},
            {**reviews, "required_approving_review_count": 1},
            {**reviews, "require_code_owner_reviews": True},
        ):
            self.assertFalse(repo_policy._bootstrap_protection_match({
                **policy, "required_pull_request_reviews": invalid,
            }))
        checks = policy["required_status_checks"]
        self.assertFalse(repo_policy._bootstrap_protection_match({
            **policy,
            "required_status_checks": {**checks, "checks": [*checks["checks"], {
                "context": "protected-path-review", "app_id": STATUS_APP_ID,
            }]},
        }))

    def test_final_policy_is_not_weaker_than_bootstrap_review_requirements(self):
        bootstrap_reviews = repo_policy._bootstrap_protection()["required_pull_request_reviews"]
        final_reviews = repo_policy._expected_protection(STATUS_APP_ID)["required_pull_request_reviews"]
        self.assertEqual(final_reviews["required_approving_review_count"], 0)
        self.assertIs(final_reviews["require_code_owner_reviews"], False)
        self.assertTrue(repo_policy._review_requirements_at_least_as_strict(
            final_reviews, bootstrap_reviews))
        self.assertFalse(repo_policy._review_requirements_at_least_as_strict(
            final_reviews, {**bootstrap_reviews, "required_approving_review_count": 1}))
        self.assertFalse(repo_policy._review_requirements_at_least_as_strict(
            final_reviews, {**bootstrap_reviews, "require_code_owner_reviews": True}))
        self.assertFalse(repo_policy._review_requirements_at_least_as_strict(
            {**final_reviews, "dismiss_stale_reviews": False}, bootstrap_reviews))

    def test_bootstrap_upgrade_refuses_any_weaker_final_review_policy_before_writing(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": False, "default_branch": "main",
                     "permissions": {"admin": True}}
        bootstrap = repo_policy._bootstrap_protection()
        weaker_expected = repo_policy._expected_protection(STATUS_APP_ID)
        weaker_expected["required_pull_request_reviews"] = {
            **weaker_expected["required_pull_request_reviews"],
            "dismiss_stale_reviews": False,
        }
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
             patch.object(github_api, "api", return_value=repo_data) as api, \
             patch.object(github_api, "configured_producer_session", return_value=(PRODUCER, "app-read-token")), \
             patch.object(repo_policy, "trusted_producer_ready", return_value=True), \
             patch.object(repo_policy, "_expected_protection", return_value=weaker_expected), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=repo_policy.ACTIONS_WORKFLOW_POLICY), \
             patch.object(repo_policy, "_get_protection", return_value=bootstrap), \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(repo_policy, "_check_contexts", return_value=(True, "observed")):
            with self.assertRaisesRegex(ValueError, "weaken existing bootstrap review requirements"):
                repo_policy.configure(REPO, apply=True, verify_pr=1)
        self.assertFalse(any(call.kwargs.get("method") == "PUT" for call in api.call_args_list))

    def test_apply_refuses_legacy_or_unknown_existing_protection(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": False, "default_branch": "main",
                     "permissions": {"admin": True}}
        bootstrap = repo_policy._bootstrap_protection()
        for protection in (
            {**bootstrap, "required_pull_request_reviews": {
                **bootstrap["required_pull_request_reviews"],
                "required_approving_review_count": 1,
                "require_code_owner_reviews": True,
            }},
            {**bootstrap, "required_linear_history": {"enabled": True}},
        ):
            with self.subTest(protection=protection), \
                 patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
                 patch.object(github_api, "api", return_value=repo_data) as api, \
                 patch.object(github_api, "configured_producer_session", return_value=(PRODUCER, "app-read-token")), \
                 patch.object(repo_policy, "trusted_producer_ready", return_value=True), \
                 patch.object(repo_policy, "_get_workflow_permissions", return_value=repo_policy.ACTIONS_WORKFLOW_POLICY), \
                 patch.object(repo_policy, "_get_protection", return_value=protection), \
                 patch.object(repo_policy, "_active_rulesets", return_value=[]), \
                 patch.object(repo_policy, "_check_contexts", return_value=(True, "observed")):
                with self.assertRaisesRegex(ValueError, "refusing to overwrite"):
                    repo_policy.configure(REPO, apply=True, verify_pr=1)
                self.assertFalse(any(call.kwargs.get("method") in {"PUT", "PATCH"} for call in api.call_args_list))

    def test_unprotected_main_bootstrap_keeps_auto_merge_disabled(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": True, "default_branch": "main",
                     "permissions": {"admin": True}}
        disabled = {**repo_data, "allow_auto_merge": False}
        branch = {"name": "main", "protected": True}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
             patch.object(github_api, "api", side_effect=[repo_data, None, disabled, None, branch]) as api, \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=repo_policy.ACTIONS_WORKFLOW_POLICY), \
             patch.object(repo_policy, "_get_protection",
                          side_effect=[None, None, repo_policy._bootstrap_protection()]), \
             patch.object(github_api, "pages", side_effect=[
                 [{"name": "main", "protected": False}],
                 [{"name": "main", "protected": True}],
             ]), \
             patch.object(repo_policy, "_check_bootstrap_contexts",
                          return_value=(True, "verify and pr-check observed; independent peer PASS/release")):
            result = repo_policy.configure(REPO, apply=True, verify_pr=1)
        self.assertTrue(result["bootstrap_applied"])
        self.assertIs(result["native_auto_merge_enabled"], False)
        self.assertIn("independent peer PASS/release", result["bootstrap_verification"])
        self.assertIn("Freeze all merges", result["next_step"])
        writes = [call for call in api.call_args_list if call.kwargs.get("method")]
        self.assertEqual([call.kwargs["method"] for call in writes], ["PATCH", "PUT"])
        self.assertEqual(writes[0].kwargs["body"], {"allow_auto_merge": False})
        self.assertEqual(writes[1].kwargs["body"], repo_policy._bootstrap_protection_payload())

    def test_bootstrap_refuses_other_protected_branches_and_malformed_inventory(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": False, "default_branch": "main",
                     "permissions": {"admin": True}}
        for branches in (
            [{"name": "main", "protected": False}, {"name": "other", "protected": True}],
            [{"name": "main", "protected": False}, {"name": "main", "protected": False}],
            [{"name": "main", "protected": 0}],
            [],
        ):
            with self.subTest(branches=branches), \
                 patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
                 patch.object(github_api, "api", return_value=repo_data) as api, \
                 patch.object(repo_policy, "_active_rulesets", return_value=[]), \
                 patch.object(repo_policy, "_get_protection", return_value=None), \
                 patch.object(github_api, "pages", return_value=branches), \
                 patch.object(repo_policy, "_check_bootstrap_contexts", return_value=(True, "observed")), \
                 patch.object(repo_policy, "_ensure_workflow_permissions") as ensure:
                with self.assertRaises(ValueError):
                    repo_policy.configure(REPO, apply=True, verify_pr=1)
                ensure.assert_not_called()
                self.assertFalse(any(call.kwargs.get("method") in {"PUT", "PATCH"} for call in api.call_args_list))

    def test_bootstrap_refuses_to_overwrite_protection_created_during_preflight(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": False, "default_branch": "main",
                     "permissions": {"admin": True}}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
             patch.object(github_api, "api", return_value=repo_data) as api, \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(repo_policy, "_get_protection", side_effect=[None, repo_policy._bootstrap_protection()]), \
             patch.object(github_api, "pages", return_value=[{"name": "main", "protected": False}]), \
             patch.object(repo_policy, "_check_bootstrap_contexts", return_value=(True, "observed")), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=repo_policy.ACTIONS_WORKFLOW_POLICY):
            with self.assertRaisesRegex(ValueError, "Protection changed during bootstrap"):
                repo_policy.configure(REPO, apply=True, verify_pr=1)
        self.assertFalse(any(call.kwargs.get("method") in {"PUT", "PATCH"} for call in api.call_args_list))

    def test_unprotected_main_bootstrap_requires_context_evidence_before_any_write(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": False, "default_branch": "main",
                     "permissions": {"admin": True}}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
             patch.object(github_api, "api", return_value=repo_data) as api, \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=repo_policy.ACTIONS_WORKFLOW_POLICY), \
             patch.object(repo_policy, "_get_protection", return_value=None):
            with self.assertRaisesRegex(ValueError, "requires --verify-pr"):
                repo_policy.configure(REPO, apply=True)
            with patch.object(repo_policy, "_check_bootstrap_contexts", return_value=(False, "pr-check missing")):
                with self.assertRaisesRegex(ValueError, "pr-check missing"):
                    repo_policy.configure(REPO, apply=True, verify_pr=1)
        self.assertFalse(any(call.kwargs.get("method") in {"PUT", "PATCH"} for call in api.call_args_list))

    def test_unprotected_main_bootstrap_rejects_missing_peer_evidence_before_any_policy_write(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": False, "default_branch": "main",
                     "permissions": {"admin": True}}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
             patch.object(github_api, "api", return_value=repo_data) as api, \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=repo_policy.ACTIONS_WORKFLOW_POLICY), \
             patch.object(repo_policy, "_get_protection", return_value=None), \
             patch.object(repo_policy, "_check_bootstrap_contexts",
                          return_value=(False, "missing independent peer PASS/release")), \
             patch.object(repo_policy, "_ensure_workflow_permissions") as ensure:
            with self.assertRaisesRegex(ValueError, "missing independent peer PASS/release"):
                repo_policy.configure(REPO, apply=True, verify_pr=1)
        ensure.assert_not_called()
        self.assertFalse(any(call.kwargs.get("method") in {"PUT", "PATCH"} for call in api.call_args_list))

    def test_bootstrap_peer_failure_keeps_early_auto_merge_brake_but_performs_no_other_write(self):
        repo_data = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": True, "default_branch": "main",
                     "permissions": {"admin": True}}
        disabled = {**repo_data, "allow_auto_merge": False}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
             patch.object(github_api, "api", side_effect=[repo_data, None, disabled]) as api, \
             patch.object(github_api, "configured_producer_session",
                          side_effect=github_api.GitHubError("publisher absent")), \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(repo_policy, "_get_protection", return_value=None), \
             patch.object(repo_policy, "_check_bootstrap_contexts",
                          return_value=(False, "missing independent peer PASS/release")), \
             patch.object(repo_policy, "_ensure_workflow_permissions") as ensure:
            with self.assertRaisesRegex(ValueError, "missing independent peer PASS/release"):
                repo_policy.configure(REPO, apply=True, verify_pr=1)

        ensure.assert_not_called()
        writes = [call for call in api.call_args_list if call.kwargs.get("method")]
        self.assertEqual(len(writes), 1)
        self.assertEqual(writes[0].kwargs["method"], "PATCH")
        self.assertEqual(writes[0].kwargs["body"], {"allow_auto_merge": False})

    def test_hosted_apply_cannot_access_api_or_use_admin_credential(self):
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "true"}), patch.object(github_api, "api") as api:
            with self.assertRaisesRegex(ValueError, "Hosted policy apply"):
                repo_policy.configure(REPO, apply=True, verify_pr=1)
        api.assert_not_called()

    def test_shared_actions_app_never_enables_even_when_policy_looks_complete(self):
        enabled = {**repo_policy.REPOSITORY_SETTINGS, "permissions": {"admin": True}}
        disabled = {**enabled, "allow_auto_merge": False}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
             patch.object(github_api, "api", side_effect=[enabled, disabled, disabled, disabled]) as api, \
             patch.object(github_api, "configured_producer_session",
                           side_effect=github_api.GitHubError("producer absent")), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=repo_policy.ACTIONS_WORKFLOW_POLICY), \
             patch.object(repo_policy, "_get_protection", return_value=repo_policy.BRANCH_PROTECTION), \
             patch.object(repo_policy, "_active_rulesets", return_value=[]), \
             patch.object(repo_policy, "_check_contexts", return_value=(True, "observed")):
            with self.assertRaisesRegex(ValueError, "dedicated App installation"):
                repo_policy.configure(REPO, apply=True, verify_pr=1)
        writes = [call for call in api.call_args_list if call.kwargs.get("method")]
        self.assertEqual(len(writes), 1)
        self.assertEqual(writes[0].kwargs["body"], {"allow_auto_merge": False})

    def test_configured_app_with_invalid_local_key_disables_existing_auto_merge(self):
        enabled = {**repo_policy.REPOSITORY_SETTINGS, "allow_auto_merge": True,
                   "permissions": {"admin": True}}
        disabled = {**enabled, "allow_auto_merge": False}
        with patch.dict("os.environ", {"GITHUB_ACTIONS": "false"}), \
             patch.object(github_api, "api", side_effect=[enabled, None, disabled, disabled]) as api, \
             patch.object(github_api, "configured_producer_session", return_value=(
                 {**PRODUCER, "main_protected": False}, "app-read-token")), \
             patch.object(repo_policy, "_get_workflow_permissions", return_value=repo_policy.ACTIONS_WORKFLOW_POLICY), \
             patch.object(repo_policy, "_get_protection", return_value=repo_policy._bootstrap_protection()), \
             patch.object(repo_policy, "_active_rulesets", return_value=[]):
            with self.assertRaisesRegex(ValueError, "inject the environment-scoped publisher private key"):
                repo_policy.configure(REPO, apply=True)
        writes = [call for call in api.call_args_list if call.kwargs.get("method")]
        self.assertEqual(len(writes), 1)
        self.assertEqual(writes[0].kwargs["body"], {"allow_auto_merge": False})

    def test_untrusted_or_successful_batch_status_blocks_setup(self):
        status = {"created_at": T1, "creator": {"login": BOT_LOGIN, "id": BOT_ID}}
        checks = [{"name": name, "id": index, "head_sha": HEAD, "app": {"id": 15368}, "status": "completed", "conclusion": "success"}
                  for index, name in enumerate(("verify", "pr-check"), 1)]
        for batch in ({**status, "state": "success"},
                      {**status, "state": "failure", "creator": {"login": "wrong[bot]", "id": BOT_ID}}):
            rows = [{**status, "context": "protected-path-review", "state": "success"},
                    {**batch, "context": "stage-batch-authorization"}]
            with patch.object(github_api, "api", return_value=pr()), \
                 patch.object(github_api, "check_runs", return_value=checks), \
                 patch.object(github_api, "pages", return_value=rows), \
                 patch.object(github_api, "configured_producer_identity", return_value=PRODUCER):
                self.assertFalse(repo_policy._check_contexts(REPO, 1)[0])

    def test_batch_status_accepts_only_dedicated_bot_creator_on_exact_head(self):
        status = {"created_at": T1, "creator": {"login": BOT_LOGIN, "id": BOT_ID}}
        rows = [
            {**status, "context": "protected-path-review", "state": "success"},
            {**status, "context": "stage-batch-authorization", "state": "failure"},
        ]
        checks = [{"name": name, "id": index, "head_sha": HEAD, "app": {"id": github_api.GITHUB_ACTIONS_APP_ID},
                   "status": "completed", "conclusion": "success"}
                  for index, name in enumerate(("verify", "pr-check"), 1)]
        with patch.object(github_api, "configured_producer_identity", return_value=PRODUCER), \
             patch.object(github_api, "api", side_effect=[pr(), pr()]), \
             patch.object(github_api, "check_runs", return_value=checks), \
             patch.object(github_api, "pages", return_value=rows), \
             patch.object(protected, "evaluate", return_value=(True, [], "clear")), \
             patch.object(pr_evidence, "peer_verification", return_value=pr_evidence.PeerEvidence(
                 HEAD, "review-token", "owner", "PASS", 1, 2, 3)):
            self.assertTrue(repo_policy._check_contexts(REPO, 1)[0])

    def test_final_setup_requires_independent_peer_even_with_both_trusted_statuses(self):
        status = {"created_at": T1, "creator": {"login": BOT_LOGIN, "id": BOT_ID}}
        rows = [
            {**status, "context": "protected-path-review", "state": "success"},
            {**status, "context": "stage-batch-authorization", "state": "failure"},
        ]
        checks = [{"name": name, "id": index, "head_sha": HEAD, "app": {"id": github_api.GITHUB_ACTIONS_APP_ID},
                   "status": "completed", "conclusion": "success"}
                  for index, name in enumerate(("verify", "pr-check"), 1)]
        with patch.object(github_api, "configured_producer_identity", return_value=PRODUCER), \
             patch.object(github_api, "api", return_value=pr()), \
             patch.object(github_api, "check_runs", return_value=checks), \
             patch.object(github_api, "pages", return_value=rows), \
             patch.object(protected, "evaluate", return_value=(True, [], "clear")), \
             patch.object(pr_evidence, "peer_verification", return_value=None):
            ok, detail = repo_policy._check_contexts(REPO, 1)
        self.assertFalse(ok)
        self.assertIn("independent peer PASS and ClaimBot release", detail)


class ProtectedPathTests(unittest.TestCase):
    def test_edited_approval_and_quoted_legacy_text_do_not_authorize_open_pr(self):
        good = comment(f"/approve-protected-path {HEAD}")
        edited = comment(f"/approve-protected-path {HEAD}", T1, T2)
        quote = comment(f"Quoted: Maintainer protected-path disposition: I accept the merged PR #1 at head {HEAD}")
        legacy = comment(f"Maintainer protected-path disposition: I accept the merged PR #1 at head {HEAD}")
        legacy_55 = comment(f"Maintainer protected-path disposition: I accept the merged PR #55 at head {HEAD}")
        legacy_57 = comment(f"Maintainer protected-path disposition: I accept the merged PR #57 at head {HEAD}")
        legacy_58 = comment(f"Maintainer protected-path disposition: I accept the merged PR #58 at head {HEAD}")
        self.assertTrue(protected.has_exact_disposition(REPO, 1, HEAD, [good]))
        self.assertFalse(protected.has_exact_disposition(REPO, 1, HEAD, [edited]))
        self.assertFalse(protected.has_exact_disposition(REPO, 1, HEAD, [quote], historical=True))
        self.assertFalse(protected.has_exact_disposition(REPO, 1, HEAD, [legacy]))
        self.assertFalse(protected.has_exact_disposition(REPO, 1, HEAD, [legacy], historical=True))
        self.assertTrue(protected.has_exact_disposition(REPO, 55, HEAD, [legacy_55], historical=True))
        self.assertTrue(protected.has_exact_disposition(REPO, 57, HEAD, [legacy_57], historical=True))
        self.assertFalse(protected.has_exact_disposition(REPO, 58, HEAD, [legacy_58], historical=True))

    def test_revocation_receipt_prevents_deleted_comment_restoring_approval(self):
        receipt = {"context": "protected-path-review", "state": "failure",
                   "creator": {"login": BOT_LOGIN, "id": BOT_ID},
                   "description": f"Protected-path revocation PR #1 at {T2}"}
        first = comment(f"/approve-protected-path {HEAD}", T1)
        newer = comment(f"/approve-protected-path {HEAD}", T3)
        self.assertFalse(protected.has_exact_disposition(
            REPO, 1, HEAD, [first], statuses=[receipt], producer_identity=PRODUCER))
        self.assertTrue(protected.has_exact_disposition(
            REPO, 1, HEAD, [first, newer], statuses=[receipt], producer_identity=PRODUCER))

    def test_missing_rename_metadata_and_incomplete_file_count_fail_closed(self):
        for files in ([{"filename": "README.md", "status": "renamed"}],
                      [{"filename": "README.md"}], []):
            value = pr(count=2 if files == [{"filename": "README.md"}] else 1)
            result = protected.evaluate(REPO, value, codeowners_text="/scripts/ @owner", files=files, comments=[])
            self.assertFalse(result[0])

    def test_trusted_codeowners_requires_valid_blob_size_and_hash(self):
        data = b"/scripts/ @owner\n"
        blob = {"type": "file", "encoding": "base64", "size": len(data),
                "sha": hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest(),
                "content": base64.b64encode(data).decode()}
        with patch.object(github_api, "api", return_value=blob):
            self.assertEqual(protected._current_codeowners(REPO, BASE), data.decode())
        with patch.object(github_api, "api", return_value={**blob, "sha": HEAD}):
            with self.assertRaises(ValueError):
                protected._current_codeowners(REPO, BASE)

    def test_group_with_shared_head_and_unapproved_pr_cannot_publish_success(self):
        prs = [pr(1), pr(2)]
        with patch.object(protected, "_open_main_prs", return_value=prs), \
             patch.object(github_api, "trusted_producer_identity", return_value=PRODUCER), \
             patch.object(github_api, "comment_pages", return_value=[]), \
             patch.object(protected, "_record_revocations"), \
             patch.object(protected, "evaluate", side_effect=[(True, [], "clear"), (False, [], "blocked")]), \
             patch.object(protected, "_publish_status") as publish:
            self.assertFalse(protected.reconcile_statuses(REPO, {}))
        self.assertTrue(publish.call_args_list)
        self.assertTrue(all(call.args[2] == "failure" for call in publish.call_args_list))

    def test_push_event_does_not_publish_pr_status_on_old_main(self):
        with patch.object(protected, "_open_main_prs", return_value=[]), \
             patch.object(github_api, "trusted_producer_identity", return_value=PRODUCER), \
             patch.object(protected, "_publish_status") as publish:
            self.assertTrue(protected.reconcile_statuses(REPO, {"before": BASE, "ref": "refs/heads/main"}))
        publish.assert_not_called()

    def test_live_pr_head_change_after_file_fetch_blocks(self):
        data = [{"filename": "README.md", "status": "modified"}]
        original, changed = pr(), pr(head="c" * 40)
        with patch.object(github_api, "api", side_effect=[original, changed]), \
             patch.object(github_api, "pages", return_value=data):
            passed, _, _ = protected.evaluate(REPO, original, codeowners_text="/scripts/ @owner")
        self.assertFalse(passed)


if __name__ == "__main__":
    unittest.main()
