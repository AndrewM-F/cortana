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
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]
POLICY_SOURCE = "POLICY_MARKER = True\n"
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
        self.group_variables = [
            {"key": "ADEA_TITLE_REGEX", "value": "^x$"},
            {"key": "ADEA_COMMIT_NAME", "value": "A. Mahoney-Fernandes"},
            # A secret that happens to share the policy prefix: never policy data.
            {"key": "ADEA_SECRET_TOKEN", "value": SECRET},
            {"key": "GITLAB_OBSERVABILITY_EXPORT", "value": "1"},
        ]
        self.project_variables = [
            {"key": "ADEA_REPO_SHAPE_SKIP", "value": "files"},
            {"key": "ADEA_PROJECT_SECRET", "value": SECRET},
        ]
        self.module.glab_api = self.fake_api

    def tearDown(self) -> None:
        os.environ.clear()
        os.environ.update(self.saved_env)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def fake_api(self, path: str) -> str:
        if "policy.py" in path:
            return POLICY_SOURCE
        if path.startswith("projects/"):
            return json.dumps(self.project_variables)
        return json.dumps(self.group_variables)

    def cached(self) -> dict[str, str]:
        return json.loads(self.module.POLICY_JSON.read_text())

    def test_cache_holds_allowlisted_keys_only(self) -> None:
        self.module.refresh_cache()
        self.assertEqual(set(self.cached()), {"ADEA_TITLE_REGEX", "ADEA_COMMIT_NAME"})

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

    def test_cache_is_private(self) -> None:
        self.module.refresh_cache()
        self.assertEqual(stat.S_IMODE(self.cache.stat().st_mode), 0o700)
        for path in (self.module.POLICY_PY, self.module.POLICY_JSON):
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600, path)

    def test_legacy_cache_loses_its_extra_keys(self) -> None:
        self.cache.mkdir(parents=True)
        self.module.POLICY_PY.write_text(POLICY_SOURCE)
        self.module.POLICY_JSON.write_text(
            json.dumps({"ADEA_TITLE_REGEX": "^x$", "ADEA_SECRET_TOKEN": SECRET}) + "\n"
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
