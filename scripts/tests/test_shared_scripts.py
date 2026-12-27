#!/usr/bin/env python3
"""Tests for the scripts the template shares with every adea-ai repository.

`scripts/preflight` must keep a policy cache that holds allowlisted, non-secret values only, and
`scripts/sync-repos` must decide from a freshly fetched remote ref and fail closed when a step it
needs fails. Both are copied verbatim into other repositories, so the coverage travels with them.

Run them from the repository root:

    python3 -m unittest discover -s scripts/tests -p 'test_*.py' -v
"""

from __future__ import annotations

import contextlib
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]
POLICY_SOURCE = """DEFAULT_TITLE_REGEX = "^x$"
DEFAULT_COMMIT_REGEX = "^fix: x$"
DEFAULT_BRANCH_REGEX = "^fix/x$"
"""
IDENTITY = {"ADEA_COMMIT_NAME": "Example User", "ADEA_COMMIT_EMAIL": "user@example.test"}
SECRET = "synthetic-secret-value-that-must-not-leak"


def load_script(name: str):
    """Import a shared script (they have no .py suffix) to exercise its functions directly."""
    module_name = name.replace("-", "_")
    path = SCRIPTS / name
    loader = importlib.machinery.SourceFileLoader(module_name, str(path))
    spec = importlib.util.spec_from_loader(module_name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class CommitIdentityTest(unittest.TestCase):
    @patch.dict(os.environ, IDENTITY)
    def test_commit_reads_and_diagnostics(self):
        module = load_script("preflight")
        fields = "user@example.test\nuser@example.test\nExample User\nExample User"
        wrong = "other@example.test\nuser@example.test\nExample User\nOther User"
        for subject, data, extra, expected, reads in (
            ("fix: a | b", fields, "", 0, 1),
            ("fix: a | b", wrong, "", 1, 1),
            ("GitButler Workspace Commit", wrong, "", 0, 1),
            ("fix: a | b", wrong, "extra output\n", 1, 3),
        ):
            with self.subTest(subject=subject, extra=extra, expected=expected):
                responses = [
                    IDENTITY["ADEA_COMMIT_EMAIL"], IDENTITY["ADEA_COMMIT_NAME"], "123456789",
                    f"{extra}\0{subject}\0{data}\0", subject, data,
                ]
                errors = io.StringIO()
                with patch.object(module, "git", side_effect=responses) as git, contextlib.redirect_stderr(errors):
                    self.assertEqual(module.check_identity("main", "HEAD"), expected)
                self.assertEqual(sum(call.args[0] == "show" for call in git.call_args_list), reads)
                if expected:
                    for field in ("email", "name"):
                        self.assertIn(f"12345678: author/committer {field} differs from policy", errors.getvalue())
                else:
                    self.assertEqual(errors.getvalue(), "")


class PolicyCacheTest(unittest.TestCase):
    """The preflight policy cache: allowlisted keys only, private files, no secret in the environment."""

    def setUp(self) -> None:
        self.module = load_script("preflight")
        self.tmp = Path(tempfile.mkdtemp())
        self.cache = self.tmp / "adea"
        self.module.CACHE = self.cache
        self.module.POLICY_PY = self.cache / "policy.py"
        self.module.POLICY_JSON = self.cache / "policy.json"
        self.saved_env = dict(os.environ)
        self.values = {key: "^x$" if key.endswith("_REGEX") else "example" for key in self.module.POLICY_KEYS}
        self.values.update(IDENTITY, ADEA_REPO_SHAPE_SKIP="files")
        self.metadata = {"variable_type": "env_var", "environment_scope": "*",
                         "masked": False, "protected": False}
        self.requests = []
        self.module.run = self.fake_run

    def tearDown(self) -> None:
        os.environ.clear()
        os.environ.update(self.saved_env)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def fake_run(self, cmd, check=False):
        self.assertEqual(cmd[:4], ["glab", "api", "--hostname", "gitlab.com"])
        path = cmd[-1]
        self.requests.append(path)
        if path == "projects/88685039/repository/files/scripts%2Fpolicy.py/raw?ref=main":
            return subprocess.CompletedProcess(cmd, 0, "HTTP/2.0 200 OK\n\n" + POLICY_SOURCE, "")
        self.assertEqual(cmd[4], "--include")
        scope, key = path.removesuffix("?filter%5Benvironment_scope%5D=%2A").split("/variables/")
        if scope == "groups/adea-ai":
            self.assertNotIn("?", path)
            self.assertIn(key, self.module.POLICY_KEYS)
            resource = "GroupVariable"
        else:
            self.assertTrue(path.endswith("?filter%5Benvironment_scope%5D=%2A"))
            self.assertEqual(scope, "projects/adea-ai%2Fexample")
            self.assertEqual(key, "ADEA_REPO_SHAPE_SKIP")
            resource = "Variable"
        if key not in self.values:
            body = json.dumps({"message": f"404 {resource} Not Found"})
            return subprocess.CompletedProcess(cmd, 1, "HTTP/2.0 404 Not Found\n\n" + body, SECRET)
        body = json.dumps({"key": key, "value": self.values[key], **self.metadata})
        return subprocess.CompletedProcess(cmd, 0, "HTTP/2.0 200 OK\n\n" + body, "")

    def test_optional_project_absence_and_required_group_policy(self):
        self.values.pop("ADEA_REPO_SHAPE_SKIP")
        os.environ.update({"ADEA_TITLE_REGEX": ".*", "ADEA_REPO_SHAPE_SKIP": "files"})
        self.module.load_policy(False)
        self.module.project_variables("adea-ai/example")
        self.assertEqual(os.environ["ADEA_TITLE_REGEX"], "^x$")
        self.assertNotIn("ADEA_REPO_SHAPE_SKIP", os.environ)
        self.assertEqual(set(self.cached()), set(self.module.POLICY_KEYS))
        self.assertEqual(len(set(self.requests)), 10)
        del self.values["ADEA_COMMIT_NAME"]
        with self.assertRaises(SystemExit):
            self.module.refresh_cache()

    def test_metadata_must_match_for_group_and_project(self):
        for field, value in (("key", "ADEA_OTHER"), ("variable_type", "file"),
                             ("environment_scope", "prod"), ("masked", True),
                             ("protected", "false"), ("hidden", True), ("value", None),
                             ("value", []), ("value", " "), ("value", "a\x00b")):
            with self.subTest(field=field):
                original = self.metadata.copy()
                self.metadata[field] = value
                with self.assertRaises(SystemExit):
                    self.module.refresh_cache()
                with self.assertRaises(SystemExit):
                    self.module.project_variables("adea-ai/example")
                self.metadata = original

    def test_invalid_refresh_does_not_replace_valid_cache(self):
        self.module.load_policy(False)
        original = self.cached()
        self.requests.clear()
        self.module.load_policy(False)
        self.assertEqual(self.requests, [])
        for value in ("[", "(" + SECRET):
            self.values["ADEA_TITLE_REGEX"] = value
            with self.assertRaises(SystemExit) as err:
                self.module.refresh_cache()
            self.assertNotIn(SECRET, str(err.exception))
            self.assertEqual(self.cached(), original)

    def test_protected_custom_pattern_and_verified_identity(self):
        self.metadata["protected"] = True
        self.values.update(ADEA_BRANCH_REGEX="^fix/strict$", ADEA_REPO_SHAPE_SKIP="mise")
        os.environ.update(IDENTITY)
        self.module.load_policy(False)
        self.module.project_variables("adea-ai/example")
        self.assertEqual(os.environ["ADEA_BRANCH_REGEX"], "^fix/strict$")
        self.assertEqual(os.environ["ADEA_REPO_SHAPE_SKIP"], "mise")
        for key, value in IDENTITY.items():
            self.assertEqual(os.environ[key], value)

    def test_explicit_refresh_reloads_complete_cache(self):
        for expired in (False, True):
            with self.subTest(expired=expired):
                self.values["ADEA_TITLE_REGEX"] = "^old$"
                self.module.refresh_cache()
                if expired:
                    os.utime(self.module.POLICY_JSON, (0, 0))
                self.requests.clear()
                self.values["ADEA_TITLE_REGEX"] = "^new$"
                self.module.load_policy(refresh=True)
                self.assertEqual(os.environ["ADEA_TITLE_REGEX"], "^new$")
                self.assertEqual(self.cached()["ADEA_TITLE_REGEX"], "^new$")
                self.assertCountEqual(self.requests, [
                    "projects/88685039/repository/files/scripts%2Fpolicy.py/raw?ref=main",
                    *(f"groups/adea-ai/variables/{key}" for key in self.module.POLICY_KEYS),
                ])

    def test_fresh_cache_reused_unless_refresh_requested(self):
        self.module.refresh_cache()
        self.requests.clear()
        self.module.load_policy(refresh=False)
        self.assertEqual(self.requests, [])
        self.metadata["masked"] = True
        with self.assertRaises(SystemExit):
            self.module.load_policy(refresh=True)

    def test_expired_cache_survives_unavailable_policy_source(self):
        self.module.refresh_cache()
        os.utime(self.module.POLICY_JSON, (0, 0))
        for code in (429, 503):
            self.module.run = lambda cmd, check: subprocess.CompletedProcess(
                cmd, 1, f"HTTP/2.0 {code}\n\n" + SECRET, SECRET)
            self.module.load_policy(False)
            self.assertEqual(os.environ["ADEA_TITLE_REGEX"], "^x$")
        self.module.run = lambda cmd, check: subprocess.CompletedProcess(cmd, 1, "", "dial: i/o timeout")
        self.module.load_policy(False)
        for code in (401, 403, 404, 400):
            self.module.run = lambda cmd, check: subprocess.CompletedProcess(
                cmd, 1, f"HTTP/2.0 {code}\n\n" + SECRET, SECRET)
            with self.assertRaises(SystemExit):
                self.module.load_policy(False)

    def test_errors_are_not_absence(self):
        for code, body in ((403, SECRET), (429, SECRET), (404, '{"message":"404 Project Not Found"}'),
                           (200, "[]"), (200, SECRET), (200, "{}")):
            with self.subTest(code=code, body=body):
                self.module.run = lambda cmd, check: subprocess.CompletedProcess(
                    cmd, int(code != 200), f"HTTP/2.0 {code}\n\n{body}", SECRET)
                with self.assertRaises((SystemExit, self.module.TransientPolicyRequest)) as err:
                    self.module.project_variables("adea-ai/example")
                self.assertNotIn(SECRET, str(err.exception))

    def test_unknown_exception_and_unlisted_key_rejected(self):
        self.values["ADEA_REPO_SHAPE_SKIP"] = "files unknown"
        with self.assertRaises(SystemExit):
            self.module.project_variables("adea-ai/example")
        self.requests.clear()
        with self.assertRaises(SystemExit):
            self.module.variable("ADEA_SECRET_TOKEN")
        self.assertEqual(self.requests, [])

    def test_invalid_cache_cannot_be_repaired_by_caller_values(self):
        self.module.refresh_cache()
        for data in ({"ADEA_COMMIT_NAME": ""}, {**IDENTITY, "ADEA_TITLE_REGEX": "["},
                     {**IDENTITY, "ADEA_COMMIT_EMAIL": False}):
            self.module.POLICY_JSON.write_text(json.dumps(data))
            os.environ.update(IDENTITY)
            with self.assertRaises(SystemExit):
                self.module.load_policy(False)

    def test_duplicate_fields_and_wrong_scope_rejected(self):
        with self.assertRaises(SystemExit):
            self.module.decode('{"key":"first","key":"second"}')
        with self.assertRaises(SystemExit):
            self.module.variable("ADEA_TITLE_REGEX", "adea-ai/example")
        self.assertEqual(self.requests, [])

    def cached(self) -> dict[str, str]:
        return json.loads(self.module.POLICY_JSON.read_text())

    def test_cache_holds_allowlisted_keys_only(self) -> None:
        self.module.refresh_cache()
        self.assertEqual(set(self.cached()), set(self.module.POLICY_KEYS))

    def test_secret_like_variable_is_not_cached_or_exported(self) -> None:
        self.module.refresh_cache()
        self.assertNotIn(SECRET, self.module.POLICY_JSON.read_text())
        self.module.load_policy(refresh=False)
        self.assertEqual(os.environ.get("ADEA_TITLE_REGEX"), "^x$")
        self.assertNotIn("ADEA_SECRET_TOKEN", os.environ)
        self.assertNotIn(SECRET, os.environ.values())

    def test_project_variables_are_filtered_too(self) -> None:
        self.module.project_variables("adea-ai/example")
        self.assertEqual(os.environ.get("ADEA_REPO_SHAPE_SKIP"), "files")
        self.assertNotIn("ADEA_PROJECT_SECRET", os.environ)
        self.assertNotIn(SECRET, os.environ.values())

    def test_resolves_exact_canonical_ci_templates_group_alias(self) -> None:
        key = self.module.CI_TEMPLATES_PROJECT_KEY
        root = self.tmp / "repo"
        root.mkdir()
        (root / ".gitlab-ci.yml").write_text(f"include: [project: '${key}']\n")
        canonical = {
            "key": key,
            "value": "adea-ai/factory/ci-templates",
            "environment_scope": "*",
            "variable_type": "env_var",
            "masked": False,
        }
        paths = []

        def respond(path: str) -> str:
            paths.append(path)
            return json.dumps(canonical)

        self.module.glab_api = respond
        os.environ[key] = "untrusted/project"
        self.module.resolve_ci_templates_project(root)
        self.assertEqual(paths, [f"groups/adea-ai/variables/{key}"])
        self.assertEqual(os.environ.get(key), canonical["value"])

    def test_ci_alias_rejects_incorrect_scoped_or_missing_group_value(self) -> None:
        key = self.module.CI_TEMPLATES_PROJECT_KEY
        root = self.tmp / "repo"
        root.mkdir()
        ci_file = root / ".gitlab-ci.yml"
        ci_file.write_text(f"include: [project: '${key}']\n")
        canonical = {
            "key": key,
            "value": "adea-ai/factory/ci-templates",
            "environment_scope": "*",
            "variable_type": "env_var",
            "masked": False,
        }
        bad_metadata = [
            {"value": "untrusted/project"},
            {"environment_scope": "production"},
            {"variable_type": "file"},
            {"masked": True},
            {"hidden": True},
            {"key": "UNRELATED_KEY"},
        ]
        for invalid in bad_metadata:
            with self.subTest(invalid=invalid):
                os.environ[key] = canonical["value"]
                self.module.glab_api = lambda _: json.dumps(canonical | invalid)
                self.module.resolve_ci_templates_project(root)
                self.assertNotIn(key, os.environ)

        def unavailable(_: str) -> str:
            raise RuntimeError("synthetic unavailable group variable")

        os.environ[key] = canonical["value"]
        self.module.glab_api = unavailable
        self.module.resolve_ci_templates_project(root)
        self.assertNotIn(key, os.environ)

    def test_ci_alias_rejects_invalid_json_and_non_object_responses(self) -> None:
        key = self.module.CI_TEMPLATES_PROJECT_KEY
        root = self.tmp / "repo"
        root.mkdir()
        (root / ".gitlab-ci.yml").write_text(f"include: [project: '${key}']\n")
        for response in ("{", "null", "[]", '"adea-ai/factory/ci-templates"'):
            with self.subTest(response=response):
                os.environ[key] = self.module.CI_TEMPLATES_PROJECT_PATH
                self.module.glab_api = lambda _: response
                self.module.resolve_ci_templates_project(root)
                self.assertNotIn(key, os.environ)

    def test_literal_ci_templates_include_does_not_fetch_an_alias(self) -> None:
        key = self.module.CI_TEMPLATES_PROJECT_KEY
        root = self.tmp / "repo"
        root.mkdir()
        (root / ".gitlab-ci.yml").write_text("include: [project: 'adea-ai/factory/ci-templates']\n")
        self.module.glab_api = lambda _: self.fail("literal include must not query group API")
        os.environ[key] = "untrusted/project"
        self.module.resolve_ci_templates_project(root)
        self.assertNotIn(key, os.environ)

    def test_recovers_template_identity_only_from_exact_verified_origin(self) -> None:
        path = "adea-ai/factory/template"
        calls = []

        def respond(endpoint: str) -> str:
            calls.append(endpoint)
            return json.dumps({"id": 88735630, "path_with_namespace": path})

        self.module.glab_api = respond
        os.environ["CI_PROJECT_ID"] = "99"
        self.module.resolve_template_project_identity(path, f"https://gitlab.com/{path}.git")
        self.assertEqual(calls, ["projects/adea-ai%2Ffactory%2Ftemplate"])
        self.assertEqual(os.environ.get("CI_PROJECT_ID"), "88735630")

    def test_template_identity_rejects_other_origins_and_caller_project_substitution(self) -> None:
        path = "adea-ai/factory/template"
        self.module.glab_api = lambda _: self.fail("must not fetch substituted projects")
        for project, origin in (
            (path, "https://gitlab.com/adea-ai/other/project.git"),
            ("adea-ai/other/project", f"https://gitlab.com/{path}.git"),
            (path, "https://gitlab.com/adea-ai/misc/template.git"),
            (path, f"https://other.example/gitlab.com/{path}.git"),
            (path, f"https://gitlab.com/{path}.git?redirect=1"),
            (path, ""),
        ):
            with self.subTest(project=project, origin=origin):
                os.environ["CI_PROJECT_ID"] = "88735630"
                self.module.resolve_template_project_identity(project, origin)
                self.assertNotIn("CI_PROJECT_ID", os.environ)

    def test_template_identity_rejects_malformed_mismatched_or_redirected_metadata(self) -> None:
        path = "adea-ai/factory/template"
        for response in (
            "null",
            "{",
            "{}",
            json.dumps({"id": "88735630", "path_with_namespace": path}),
            json.dumps({"id": 999, "path_with_namespace": path}),
            json.dumps({"id": 88735630, "path_with_namespace": "adea-ai/misc/template"}),
        ):
            with self.subTest(response=response):
                os.environ["CI_PROJECT_ID"] = "88735630"
                self.module.glab_api = lambda _: response
                self.module.resolve_template_project_identity(path, f"https://gitlab.com/{path}.git")
                self.assertNotIn("CI_PROJECT_ID", os.environ)

        def unavailable(_: str) -> str:
            raise RuntimeError("synthetic project lookup failure")

        os.environ["CI_PROJECT_ID"] = "88735630"
        self.module.glab_api = unavailable
        self.module.resolve_template_project_identity(path, f"https://gitlab.com/{path}.git")
        self.assertNotIn("CI_PROJECT_ID", os.environ)

    def test_cache_is_private(self) -> None:
        self.module.refresh_cache()
        self.assertEqual(stat.S_IMODE(self.cache.stat().st_mode), 0o700)
        for path in (self.module.POLICY_PY, self.module.POLICY_JSON):
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600, path)

    def test_legacy_cache_loses_its_extra_keys(self) -> None:
        self.cache.mkdir(parents=True)
        self.module.POLICY_PY.write_text(POLICY_SOURCE)
        self.module.POLICY_JSON.write_text(
            json.dumps({**{k: self.values[k] for k in self.module.POLICY_KEYS}, "ADEA_SECRET_TOKEN": SECRET}) + "\n"
        )
        for path in (self.module.POLICY_PY, self.module.POLICY_JSON):
            os.chmod(path, 0o644)

        self.module.load_policy(refresh=False)

        self.assertNotIn("ADEA_SECRET_TOKEN", os.environ)
        self.assertNotIn(SECRET, os.environ.values())
        self.assertNotIn(SECRET, self.module.POLICY_JSON.read_text())
        self.assertEqual(stat.S_IMODE(self.module.POLICY_JSON.stat().st_mode), 0o600)


class SyncReposTest(unittest.TestCase):
    """sync-repos: fetch before comparing, fail closed, leave dirty and unpushed work alone."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.path = self.env_path()
        self.remote = self.tmp / "remote.git"
        self.git(self.tmp, "init", "--quiet", "--bare", "--initial-branch=main", str(self.remote))
        self.seed = self.tmp / "seed"
        self.git(self.tmp, "clone", "--quiet", str(self.remote), str(self.seed))
        self.git(self.seed, "checkout", "--quiet", "-B", "main")
        self.commit(self.seed, "seed", {"file.txt": "one\n"})
        self.git(self.seed, "push", "--quiet", "origin", "main")
        self.root = self.tmp / "Adea"
        self.root.mkdir()
        self.project = self.root / "project"
        self.git(self.tmp, "clone", "--quiet", str(self.remote), str(self.project))

    def tearDown(self) -> None:
        for path in self.tmp.rglob("*"):
            # env_path() links the real git binary in here. is_file() follows symlinks, so without
            # the is_symlink() check a root run would chmod the real binary to 0644.
            if path.is_file() and not path.is_symlink():
                with contextlib.suppress(OSError):
                    os.chmod(path, 0o644)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def env_path(self) -> str:
        """A PATH without GitButler, so the tests exercise the plain-git path everywhere."""
        bindir = self.tmp / "bin"
        bindir.mkdir(exist_ok=True)
        git = shutil.which("git")
        if not git:
            self.skipTest("git is not installed")
        (bindir / "git").symlink_to(git)
        return os.pathsep.join([str(bindir), "/usr/bin", "/bin"])

    def git(self, cwd: Path, *args: str) -> str:
        proc = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, env=self.env())
        if proc.returncode != 0:
            raise AssertionError(f"git {' '.join(args)}: {proc.stderr or proc.stdout}")
        return proc.stdout.strip()

    def env(self) -> dict[str, str]:
        return {
            **os.environ,
            "PATH": self.path,
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_SYSTEM": os.devnull,
            "GIT_AUTHOR_NAME": "Test",
            "GIT_AUTHOR_EMAIL": "test@example.com",
            "GIT_COMMITTER_NAME": "Test",
            "GIT_COMMITTER_EMAIL": "test@example.com",
        }

    def commit(self, repo: Path, message: str, files: dict[str, str]) -> None:
        for name, content in files.items():
            (repo / name).write_text(content)
            self.git(repo, "add", name)
        self.git(repo, "commit", "--quiet", "-m", message)

    def advance_remote(self, content: str = "two\n") -> None:
        self.commit(self.seed, "advance", {"file.txt": content})
        self.git(self.seed, "push", "--quiet", "origin", "main")

    def sync(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, str(SCRIPTS / "sync-repos"), "--root", str(self.root), *args],
            capture_output=True,
            text=True,
            env=self.env(),
        )

    def test_gitbutler_is_not_on_the_test_path(self) -> None:
        self.assertEqual(shutil.which("but", path=self.path), None)

    def test_healthy_checkout_reports_ok(self) -> None:
        proc = self.sync()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("ok   project", proc.stdout)

    def test_upstream_advance_after_the_prior_fetch_is_pulled(self) -> None:
        first = self.sync()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("ok   project", first.stdout)

        # The checkout's origin/main is now stale: the advance happens after that fetch.
        self.advance_remote("two\n")
        second = self.sync()

        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn("pull project:", second.stdout)
        self.assertNotIn("ok   project", second.stdout)
        self.assertEqual((self.project / "file.txt").read_text(), "two\n")
        self.assertEqual(self.git(self.project, "rev-parse", "HEAD"), self.git(self.seed, "rev-parse", "HEAD"))

    def test_dirty_checkout_is_left_alone(self) -> None:
        head = self.git(self.project, "rev-parse", "HEAD")
        (self.project / "file.txt").write_text("local edit\n")
        self.advance_remote("two\n")

        proc = self.sync()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("skip project: 1 uncommitted file(s)", proc.stdout)
        self.assertEqual((self.project / "file.txt").read_text(), "local edit\n")
        self.assertEqual(self.git(self.project, "rev-parse", "HEAD"), head)

    def test_unpushed_commits_are_left_alone(self) -> None:
        self.commit(self.project, "local work", {"local.txt": "work\n"})
        head = self.git(self.project, "rev-parse", "HEAD")
        self.advance_remote("two\n")

        proc = self.sync()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("skip project: 1 unpushed commit(s)", proc.stdout)
        self.assertEqual(self.git(self.project, "rev-parse", "HEAD"), head)
        self.assertEqual((self.project / "file.txt").read_text(), "one\n")

    def test_fetch_failure_fails_closed(self) -> None:
        self.git(self.project, "remote", "set-url", "origin", str(self.tmp / "missing.git"))

        proc = self.sync()

        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("FAIL project:", proc.stdout)
        self.assertNotIn("ok   project", proc.stdout)

    def test_missing_target_branch_fails_closed(self) -> None:
        proc = self.sync("--branch", "release")

        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("FAIL project:", proc.stdout)
        self.assertNotIn("ok   project", proc.stdout)

    @unittest.skipIf(hasattr(os, "geteuid") and os.geteuid() == 0, "root can read an unreadable index")
    def test_status_failure_fails_closed(self) -> None:
        index = self.project / ".git" / "index"
        os.chmod(index, 0o000)
        try:
            proc = self.sync()
        finally:
            os.chmod(index, 0o644)

        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("FAIL project:", proc.stdout)
        self.assertNotIn("ok   project", proc.stdout)


if __name__ == "__main__":
    unittest.main()
