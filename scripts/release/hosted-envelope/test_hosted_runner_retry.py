"""One second GitHub attempt after a lost hosted runner, on two real failed release runs.

The fixtures are trimmed GitHub API responses. GitHub has no second attempt of either run, so
`second_attempt` builds one from the documented response shape.
"""

import io
import json
import unittest
from contextlib import contextmanager, redirect_stdout
from copy import deepcopy
from datetime import datetime, timedelta
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
from zipfile import ZipFile

import hosted_desktop_release
from hosted_desktop_release import (
    ADMISSION_JOB,
    ADMISSION_SCHEMA,
    BUILD_SCHEMA,
    PLATFORMS,
    UNSIGNED_PREVIEW,
    Candidate,
    Refused,
    allowed_build_assets,
    api_client,
)
from hosted_release_intake import (
    ADEA_PREFLIGHT_STEPS,
    ADEA_RUNNERS,
    CIPHERTEXT_STEP,
    REQUIRED_STEPS,
    WORKFLOW_PATH,
    hosted_run_attempt,
    intake,
    verified_inventory,
)
from hosted_release_wait_cli import WAIT_SECONDS, wait_for_release_build

FIXTURES = Path(__file__).with_name("fixtures")
LOST = ("lost-runner-v0.96.7", "macos-x64")
UNACQUIRED = ("unacquired-runner-v0.96.6", "macos-arm64")
REAL = (LOST, UNACQUIRED)
PIPELINE, ADMISSION = 81, 82
PASSED = {"status": "completed", "conclusion": "success"}


def stamp(value):
    return value.strftime("%Y-%m-%dT%H:%M:%SZ")


def parse(value):
    return datetime.fromisoformat(value)


class Hosted:
    """GitHub and GitLab for one release whose first attempt is a real failed run."""

    def __init__(self, case):
        name, self.platform = case
        record = json.loads((FIXTURES / f"{name}.json").read_text())
        self.first = record["run"]
        self.run = deepcopy(self.first)
        self.jobs = record["jobs"]
        self.annotations = record["annotations"]
        self.run_id = self.first["id"]
        self.candidate = Candidate(
            "cortana", self.first["head_branch"], self.first["head_sha"], PIPELINE
        )
        self.lost = self.job(self.platform)
        self.posts = []
        self.elapsed = 0
        self.second_jobs = self.artifacts = None
        self.now = parse(self.first["updated_at"]) + timedelta(hours=1)
        self.on_rerun = self.second_attempt
        self.proof = {
            "schema": ADMISSION_SCHEMA,
            "app": "cortana",
            "tag": self.candidate.tag,
            "sourceSha": self.candidate.source,
            "projectId": self.candidate.project,
            "pipelineId": PIPELINE,
            "jobId": ADMISSION,
            "qualification": "passed",
            "qualificationPipelineId": 77,
            "artifactRecipient": "age1pq1" + "q" * 1952,
            "releasePolicy": UNSIGNED_PREVIEW,
        }

    def job(self, platform, jobs=None):
        return next(x for x in (jobs or self.jobs)["jobs"] if x["name"].endswith(f" {platform}"))

    def notes(self):
        return self.annotations[str(self.lost["id"])]

    def second_attempt(self, conclusion="success", attempt=2):
        """What GitHub reports after re-running the failed jobs."""
        start = parse(self.first["updated_at"]) + timedelta(minutes=1)
        end = start + timedelta(minutes=20)
        self.run.update(
            run_attempt=attempt,
            run_started_at=stamp(start),
            updated_at=stamp(end),
            status="completed",
            conclusion=conclusion,
        )
        jobs = deepcopy(self.jobs)
        for job in jobs["jobs"]:
            job.update(id=job["id"] + 10**9, run_attempt=2)
        template = self.job("linux-x64")
        self.job(self.platform, jobs).update(
            **PASSED,
            started_at=stamp(start),
            completed_at=stamp(end),
            runner_id=5,
            runner_group_name="GitHub Actions",
            steps=deepcopy(template["steps"]),
        )
        self.second_jobs = jobs
        self.artifacts = [
            {
                "id": 200 + i,
                "name": f"desktop-{platform}",
                "size_in_bytes": 100,
                "digest": "sha256:" + "b" * 64,
                "expired": False,
                "created_at": self.job(platform, jobs)["completed_at"],
                "expires_at": stamp(end + timedelta(days=1)),
                "workflow_run": {
                    "id": self.run_id,
                    "repository_id": self.first["repository"]["id"],
                    "head_repository_id": self.first["repository"]["id"],
                    "head_sha": self.candidate.source,
                    "head_branch": self.candidate.tag,
                },
            }
            for i, platform in enumerate(PLATFORMS)
        ]

    def read(self, path):
        root = f"/repos/{self.candidate.repository}"
        run = f"{root}/actions/runs/{self.run_id}"
        listing = {"total_count": len(self.artifacts or ()), "artifacts": self.artifacts}
        table = {
            f"{root}/actions/workflows/desktop-release.yml": {
                "id": self.first["workflow_id"],
                "path": WORKFLOW_PATH,
                "state": "active",
            },
            f"{root}/commits/{self.candidate.tag}": {"sha": self.candidate.source},
            run: self.run,
            f"{run}/attempts/1": self.first,
            f"{run}/attempts/1/jobs?per_page=100": self.jobs,
            f"{run}/attempts/2": self.run,
            f"{run}/attempts/2/jobs?per_page=100": self.second_jobs,
            f"{run}/artifacts?per_page=100": listing,
        }
        for job, notes in self.annotations.items():
            table[f"{root}/check-runs/{job}/annotations?per_page=100"] = notes
        if path not in table:
            raise Refused("release API request failed (404)")
        return deepcopy(table[path])

    def github(self, method, path, *, expected=200):
        if method == "GET":
            return self.read(path)
        self.posts.append((method, path, expected))
        self.on_rerun()
        return None

    def evidence(self):
        commit = {"id": self.candidate.source}
        tag = {"name": self.candidate.tag, "protected": True, "commit": commit}
        pipeline = {
            "id": PIPELINE,
            "project_id": self.candidate.project,
            "ref": self.candidate.tag,
            "tag": True,
            "sha": self.candidate.source,
        }
        job = {
            "id": ADMISSION,
            "name": ADMISSION_JOB,
            "pipeline": {"id": PIPELINE},
            "commit": commit,
            "ref": self.candidate.tag,
            "tag": True,
            "status": "success",
            "allow_failure": False,
        }
        return tag, pipeline, job, self.proof

    def gitlab(self, method, path):
        assert method == "GET"
        tag, pipeline, job, proof = self.evidence()
        if "/tags/" in path:
            return tag
        if "/pipelines/" in path:
            return pipeline
        return deepcopy(proof if "/artifacts/" in path else job)

    def pause(self, seconds):
        self.elapsed += seconds

    def wait(self):
        with redirect_stdout(io.StringIO()):
            return wait_for_release_build(
                self.candidate,
                {"githubRunId": self.run_id},
                self.proof,
                self.gitlab,
                self.github,
                clock=lambda: self.elapsed,
                pause=self.pause,
            )

    def inventory(self, attempt=2):
        return verified_inventory(self.candidate, self.run_id, attempt, self.read, now=self.now)

    def rerun_path(self):
        return f"/repos/{self.candidate.repository}/actions/runs/{self.run_id}/rerun-failed-jobs"


class RecoveryTest(unittest.TestCase):
    def setUp(self):
        h = self.h = Hosted(LOST)
        h.second_attempt()
        _, self.pipeline, job, _ = h.evidence()
        self.pipeline["source"] = "api"
        self.old = {**job, "id": 90, "name": "desktop-github-dispatch", "status": "failed"}
        self.jobs = [job, self.old, {**self.old, "id": 91, "status": "running"}]
        self.receipt = {"githubRunId": h.run_id}
        self.listing = {"total_count": 1, "workflow_runs": [h.run]}
        self.env = {
            "GITLAB_CI": "true",
            "CI_COMMIT_REF_PROTECTED": "true",
            "DESKTOP_GITHUB_RELEASE_ENABLED": "1",
            "DESKTOP_GITHUB_UNSIGNED_PREVIEW": "1",
            "CI_JOB_NAME": "desktop-github-dispatch",
            "CI_JOB_ID": "91",
            "CI_PROJECT_ID": str(h.candidate.project),
            "CI_COMMIT_TAG": h.candidate.tag,
            "CI_COMMIT_SHA": h.candidate.source,
            "CI_PIPELINE_ID": str(PIPELINE),
            "DESKTOP_GITHUB_ADMISSION_JOB_ID": str(ADMISSION),
        }

    def gitlab(self, method, path):
        self.assertEqual(method, "GET")
        if path.endswith("/jobs?include_retried=true&per_page=100"):
            return self.jobs
        if path.endswith("/jobs/90/artifacts/desktop-github-run.json"):
            return self.receipt
        if path.endswith(f"/pipelines/{PIPELINE}"):
            return self.pipeline
        return self.h.gitlab(method, path)

    def github(self, method, path, **kwargs):
        self.assertEqual(method, "GET")
        if "/runs?" in path:
            return self.listing
        return self.h.github(method, path, **kwargs)

    def recover(self):
        h = self.h
        run = hosted_desktop_release.dispatch_from_gitlab(self.env, self.gitlab, self.github)
        return wait_for_release_build(
            h.candidate,
            {"githubRunId": run},
            h.proof,
            self.gitlab,
            self.github,
            clock=lambda: h.elapsed,
            pause=h.pause,
            current_job=91,
            now=h.now,
        )

    def test_recovery_reads_original_without_rerunning(self):
        self.assertEqual(self.recover(), 2)
        self.assertEqual(self.h.posts, [])

    def test_completed_first_attempt_recovers_read_only(self):
        h = self.h
        h.lost.update(h.job(h.platform, h.second_jobs), run_attempt=1)
        h.first.update({key: h.run[key] for key in ("status", "conclusion", "updated_at")})
        h.run = deepcopy(h.first)
        self.listing["workflow_runs"] = [h.run]
        self.assertEqual(self.recover(), 1)
        h.artifacts.pop()
        with self.assertRaises(Refused):
            self.recover()

    def test_lost_dispatch_response_never_reposts(self):
        calls = []

        def lost(method, path, payload=None):
            if method == "POST":
                calls.append(payload)
                raise Refused("response lost")
            if "/runs?" in path:
                return {"total_count": 0, "workflow_runs": []}
            return self.h.read(path)

        original = {**self.old, "status": "running"}
        with (
            patch.object(self, "jobs", [self.jobs[0], original]),
            patch.dict(self.env, CI_JOB_ID="90"),
            self.assertRaisesRegex(Refused, "response lost"),
        ):
            hosted_desktop_release.dispatch_from_gitlab(self.env, self.gitlab, lost)
        self.receipt = {}
        with self.assertRaises(Refused):
            hosted_desktop_release.dispatch_from_gitlab(self.env, self.gitlab, lost)
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0]["inputs"]["gitlab_pipeline_id"], str(PIPELINE))

    def test_rate_limit_header_is_only_retryable_on_reads(self):
        error = hosted_desktop_release.urllib.error.HTTPError(
            "https://api.github.com", 429, "limited", {"Retry-After": "73"}, None
        )
        with patch.object(hosted_desktop_release.urllib.request, "build_opener") as opener:
            opener.return_value.open.side_effect = error
            call = api_client("https://api.github.com", {})
            with self.assertRaises(hosted_desktop_release.RateLimited) as result:
                call("GET", "/x")
            self.assertEqual(result.exception.retry_after, "73")
            with self.assertRaises(Refused) as result:
                call("POST", "/x")
            self.assertNotIsInstance(result.exception, hosted_desktop_release.RateLimited)
            self.assertEqual(opener.return_value.open.call_count, 2)

    def test_recovery_rejects_changed_history_run_or_inventory(self):
        for obj, key, value in [
            (self.old, "ref", "other"),
            (self.old, "pipeline", {"id": 999}),
            (self.old, "commit", {"id": "a" * 40}),
            (self.receipt, "githubRunId", 999),
            (self.listing, "total_count", 2),
            (self.listing, "workflow_runs", []),
            (self.h.run, "event", "push"),
            (self.h.run, "head_sha", "e" * 40),
            (self.h.run, "head_branch", "other"),
            (self.h.run, "workflow_id", 1),
            (self.h.artifacts[0], "expired", True),
        ]:
            with self.subTest(key=key), patch.dict(obj, {key: value}), self.assertRaises(Refused):
                self.recover()
        self.jobs.append({**self.jobs[0], "id": 89})
        with self.assertRaises(Refused):
            self.recover()

    def test_rate_limit_retries_reads_only_within_deadline(self):
        get = self.github
        for delay in ("73", str(WAIT_SECONDS)):
            first = [True]

            def throttled(method, path, first=first, delay=delay, **kwargs):
                self.assertEqual(method, "GET")
                if first:
                    first.pop()
                    raise hosted_desktop_release.RateLimited(delay)
                return get(method, path, **kwargs)

            self.github = throttled
            if delay == "73":
                self.assertEqual(self.recover(), 2)
            else:
                with self.assertRaises(Refused):
                    self.recover()
            self.assertEqual(self.h.elapsed, 73)


def failed_step(h):
    h.lost["steps"] = [{"number": 1, "name": "x", "status": "completed", "conclusion": "failure"}]


def cancelled_step(h):
    h.lost["steps"] = [{"number": 1, "name": "x", "status": "completed", "conclusion": "cancelled"}]


def second_failure(h):
    """Another job fails on its own while the runner of the first one is lost."""
    job = h.job("windows-x64")
    job["conclusion"] = "failure"
    job["steps"][-1]["conclusion"] = "failure"
    h.annotations[str(job["id"])] = [
        {
            "annotation_level": "failure",
            "title": "",
            "message": "Process completed with exit code 1.",
        }
    ]


def second_failure_without_annotation(h):
    h.job("windows-x64")["conclusion"] = "failure"


def second_failure_that_claims_a_lost_runner(h):
    second_failure(h)
    job = h.job("windows-x64")
    h.annotations[str(job["id"])] = deepcopy(h.notes())


def add_failure(h):
    h.notes().append({"annotation_level": "failure", "title": "", "message": "Another error"})


# Each change makes attempt 1 something other than a run that only lost its hosted runners.
REFUSED_FIRST_ATTEMPTS = {
    "missing annotation": lambda h: h.notes().clear(),
    "unreadable annotation": lambda h: h.annotations.clear(),
    "malformed annotation": lambda h: h.annotations.update({str(h.lost["id"]): {"message": "x"}}),
    "different message": lambda h: h.notes()[0].update(message="The operation was canceled."),
    "message with extra text": lambda h: h.notes()[0].update(message=h.notes()[0]["message"] + " "),
    "message only as a notice": lambda h: h.notes()[0].update(annotation_level="notice"),
    "extra failure annotation": add_failure,
    "warning annotation": lambda h: h.notes().append(
        {"annotation_level": "warning", "title": "", "message": "x"}
    ),
    "full annotation page": lambda h: h.notes().extend(
        [{"annotation_level": "notice", "title": "", "message": "x"}] * 99
    ),
    "failed step": failed_step,
    "cancelled step": cancelled_step,
    "missing steps": lambda h: h.lost.pop("steps"),
    "second job failed": second_failure,
    "second job failed without annotation": second_failure_without_annotation,
    "second job failed a step but claims a lost runner": second_failure_that_claims_a_lost_runner,
    "timed out job": lambda h: h.lost.update(conclusion="timed_out"),
    "skipped job": lambda h: h.lost.update(conclusion="skipped"),
    "unfinished job": lambda h: h.lost.update(status="in_progress", conclusion=None),
    "job of another commit": lambda h: h.lost.update(head_sha="b" * 40),
    "job of another run": lambda h: h.lost.update(run_id=7),
    "missing job": lambda h: h.jobs["jobs"].pop(),
    "every job passed": lambda h: h.lost.update(PASSED),
    "attempt of another commit": lambda h: h.first.update(head_sha="b" * 40),
    "attempt of another workflow": lambda h: h.first.update(workflow_id=7),
    "attempt of another event": lambda h: h.first.update(event="push"),
    "attempt that passed": lambda h: h.first.update(conclusion="success"),
}


class RunnerRetryWaitTest(unittest.TestCase):
    def test_a_passed_first_attempt_needs_no_annotations_or_rerun(self):
        hosted = Hosted(LOST)
        hosted.second_attempt()
        hosted.lost.update(hosted.job(hosted.platform, hosted.second_jobs), run_attempt=1)
        times = {key: hosted.run[key] for key in ("status", "conclusion", "updated_at")}
        hosted.first.update(times)
        hosted.run = deepcopy(hosted.first)
        hosted.annotations.clear()
        self.assertEqual(hosted.wait(), 1)
        self.assertEqual(hosted.posts, [])
        self.assertEqual({record[4] for record in hosted.inventory(1).values()}, {1})
        hosted.job("linux-x64")["conclusion"] = "failure"
        with self.assertRaises(Refused):
            hosted.inventory(1)

    def test_both_real_losses_start_exactly_one_second_attempt(self):
        for case in REAL:
            with self.subTest(case=case):
                hosted = Hosted(case)
                self.assertEqual(hosted.wait(), 2)
                self.assertEqual(hosted.posts, [("POST", hosted.rerun_path(), 201)])

    def test_a_delayed_second_attempt_is_not_requested_twice(self):
        hosted = Hosted(LOST)
        hosted.on_rerun = lambda: None
        pause = hosted.pause

        def slow(seconds):
            pause(seconds)
            if hosted.elapsed == 90:
                hosted.second_attempt()

        hosted.pause = slow
        self.assertEqual(hosted.wait(), 2)
        self.assertEqual(len(hosted.posts), 1)

    def test_a_second_attempt_that_never_appears_times_out(self):
        hosted = Hosted(LOST)
        hosted.on_rerun = lambda: None
        with self.assertRaisesRegex(Refused, "timed out"):
            hosted.wait()
        self.assertEqual((len(hosted.posts), hosted.elapsed), (1, WAIT_SECONDS))

    def test_any_other_first_attempt_is_refused_without_a_rerun(self):
        for case in REAL:
            for name, change in REFUSED_FIRST_ATTEMPTS.items():
                with self.subTest(case=case, change=name):
                    hosted = Hosted(case)
                    change(hosted)
                    with self.assertRaises(Refused):
                        hosted.wait()
                    self.assertEqual(hosted.posts, [])

    def test_a_cancelled_run_without_the_message_is_refused(self):
        hosted = Hosted(UNACQUIRED)
        hosted.first["conclusion"] = hosted.run["conclusion"] = "cancelled"
        hosted.notes()[0]["message"] = "The run was canceled by @someone."
        with self.assertRaisesRegex(Refused, "not lost by its runner"):
            hosted.wait()
        self.assertEqual(hosted.posts, [])

    def test_a_second_loss_never_starts_a_third_attempt(self):
        for conclusion in ("failure", "cancelled"):
            with self.subTest(conclusion=conclusion):
                hosted = Hosted(LOST)
                hosted.on_rerun = lambda h=hosted, c=conclusion: h.second_attempt(c)
                with self.assertRaisesRegex(Refused, "second hosted workflow attempt did not pass"):
                    hosted.wait()
                self.assertEqual(len(hosted.posts), 1)

    def test_a_third_attempt_is_refused(self):
        hosted = Hosted(LOST)
        hosted.on_rerun = lambda: hosted.second_attempt(attempt=3)
        with self.assertRaises(Refused):
            hosted.wait()
        self.assertEqual(len(hosted.posts), 1)

    def test_a_second_attempt_started_by_a_person_needs_the_same_proof(self):
        hosted = Hosted(LOST)
        hosted.second_attempt()
        self.assertEqual(hosted.wait(), 2)
        self.assertEqual(hosted.posts, [])
        hosted.notes()[0]["message"] = "Process completed with exit code 1."
        with self.assertRaises(Refused):
            hosted.wait()

    def test_a_refused_rerun_request_is_not_repeated(self):
        hosted = Hosted(LOST)

        def forbidden():
            raise Refused("release API request failed (403)")

        hosted.on_rerun = forbidden
        with self.assertRaisesRegex(Refused, "403"):
            hosted.wait()
        self.assertEqual(len(hosted.posts), 1)

    def test_a_changed_admission_prevents_the_rerun(self):
        hosted = Hosted(LOST)
        hosted.gitlab = lambda _method, path, read=hosted.gitlab: (
            {**read("GET", path), "protected": hosted.elapsed < 30}
            if "/tags/" in path
            else read("GET", path)
        )
        hosted.run.update(status="in_progress", conclusion=None)
        pause = hosted.pause

        def finish(seconds):
            pause(seconds)
            hosted.run.update(status="completed", conclusion="failure")

        hosted.pause = finish
        with self.assertRaisesRegex(Refused, "not protected"):
            hosted.wait()
        self.assertEqual(hosted.posts, [])

    def test_an_accepted_rerun_has_no_json_body(self):
        class Client:
            status = 201

            def open(self, request, timeout):
                return self

            def __enter__(self):
                return self

            def __exit__(self, *_):
                return False

            def read(self, _size):
                return b""

        client = Client()
        with patch.object(
            hosted_desktop_release.urllib.request, "build_opener", return_value=client
        ):
            call = api_client("https://api.github.com", {})
            self.assertIsNone(call("POST", "/x", expected=201))
            with self.assertRaises(Refused):
                call("GET", "/x")
            client.status = 200
            with self.assertRaises(Refused):
                call("POST", "/x", expected=201)


class RunnerRetryInventoryTest(unittest.TestCase):
    def test_both_real_losses_bind_each_artifact_to_the_attempt_that_made_it(self):
        for case in REAL:
            with self.subTest(case=case):
                hosted = Hosted(case)
                hosted.second_attempt()
                self.assertEqual(
                    hosted_run_attempt(hosted.candidate, hosted.run_id, hosted.read), 2
                )
                records = hosted.inventory()
                self.assertEqual(set(records), set(PLATFORMS))
                for platform, (_, job_id, _, _, attempt) in records.items():
                    lost = platform == hosted.platform
                    source = hosted.second_jobs if lost else hosted.jobs
                    self.assertEqual(attempt, 2 if lost else 1)
                    self.assertEqual(job_id, hosted.job(platform, source)["id"])

    def test_carried_jobs_may_keep_their_first_attempt_identity(self):
        hosted = Hosted(LOST)
        hosted.second_attempt()
        for job in hosted.second_jobs["jobs"]:
            if job["name"] != hosted.lost["name"]:
                job.update(id=job["id"] - 10**9, run_attempt=1)
        self.assertEqual(set(hosted.inventory()), set(PLATFORMS))

    def test_a_green_second_attempt_never_hides_another_first_failure(self):
        for case in REAL:
            for name, change in REFUSED_FIRST_ATTEMPTS.items():
                with self.subTest(case=case, change=name):
                    hosted = Hosted(case)
                    hosted.second_attempt()
                    change(hosted)
                    with self.assertRaises(Refused):
                        hosted.inventory()

    def test_only_the_first_two_attempts_are_named(self):
        hosted = Hosted(LOST)
        hosted.second_attempt()
        for attempt in (0, 3, True, "2", None):
            with self.subTest(attempt=attempt), self.assertRaises(Refused):
                hosted.inventory(attempt)
            hosted.run["run_attempt"] = attempt
            with self.subTest(attempt=attempt), self.assertRaises(Refused):
                hosted_run_attempt(hosted.candidate, hosted.run_id, hosted.read)

    def test_inexact_second_attempt_evidence_is_refused(self):
        def artifact(h, platform):
            return next(x for x in h.artifacts if x["name"] == f"desktop-{platform}")

        def job(h, platform):
            return h.job(platform, h.second_jobs)

        start = stamp(parse(Hosted(LOST).first["updated_at"]) + timedelta(minutes=5))
        lost = LOST[1]
        changes = {
            "run failed": lambda h: h.run.update(conclusion="failure"),
            "run of another commit": lambda h: h.run.update(head_sha="b" * 40),
            "run of another tag": lambda h: h.run.update(head_branch="main"),
            "run of another event": lambda h: h.run.update(event="push"),
            "passed job ran again": lambda h: job(h, "linux-x64").update(started_at=start),
            "lost job did not run again": lambda h: job(h, lost).update(run_attempt=1),
            "lost job failed again": lambda h: job(h, lost).update(conclusion="failure"),
            "job of another commit": lambda h: job(h, "linux-x64").update(head_sha="b" * 40),
            "job of another run": lambda h: job(h, "linux-x64").update(run_id=7),
            "wrong runner": lambda h: job(h, lost).update(labels=["self-hosted"]),
            "carried job with wrong runner": lambda h: h.job("linux-x64").update(labels=["x"]),
            "missing job": lambda h: h.second_jobs["jobs"].pop(),
            "reused artifact of another commit": lambda h: artifact(h, "linux-x64")[
                "workflow_run"
            ].update(head_sha="b" * 40),
            "reused artifact of another run": lambda h: artifact(h, "linux-x64")[
                "workflow_run"
            ].update(id=7),
            "reused artifact made outside its first job": lambda h: artifact(h, "linux-x64").update(
                created_at=start
            ),
            "lost job's artifact from its first attempt": lambda h: artifact(h, lost).update(
                created_at=h.lost["completed_at"]
            ),
            "two artifacts for one platform": lambda h: h.artifacts.append(
                {**artifact(h, lost), "id": 999}
            ),
            "expired artifact": lambda h: artifact(h, "linux-x64").update(expired=True),
        }
        for name, change in changes.items():
            with self.subTest(change=name):
                hosted = Hosted(LOST)
                hosted.second_attempt()
                hosted.inventory()
                change(hosted)
                with self.assertRaises(Refused):
                    hosted.inventory()

    def test_the_receipt_names_attempt_two_and_checks_each_build_receipt(self):
        for case in REAL:
            for swapped in (None, "linux-x64", case[1]):
                with self.subTest(case=case, swapped=swapped):
                    hosted = Hosted(case)
                    hosted.second_attempt()
                    if swapped is None:
                        receipt = self.intake(hosted, swapped)
                        self.assertEqual(receipt["githubRunAttempt"], 2)
                        self.assertEqual(len(receipt["artifacts"]), 5)
                    else:
                        with self.assertRaisesRegex(Refused, "different or unauthorized cohort"):
                            self.intake(hosted, swapped)

    def intake(self, hosted, swapped):
        """Run intake with plain archives; `swapped` gets the other attempt in its receipt."""
        candidate, content, archives = hosted.candidate, b"fixture", {}
        for platform, artifact in zip(PLATFORMS, hosted.artifacts, strict=True):
            archive = io.BytesIO()
            with ZipFile(archive, "w") as bundle:
                bundle.writestr("desktop-build.json.age", b"ciphertext")
                for name in sorted(allowed_build_assets(candidate, platform)):
                    bundle.writestr(name + ".age", b"ciphertext")
            data = archives[artifact["id"]] = archive.getvalue()
            artifact.update(size_in_bytes=len(data), digest="sha256:" + sha256(data).hexdigest())

        @contextmanager
        def download(artifact_id):
            yield io.BytesIO(archives[artifact_id])

        def unseal(_age, _identity, encrypted, result):
            result.mkdir(mode=0o700)
            assets = []
            for name in sorted(x.name.removesuffix(".age") for x in encrypted.iterdir()):
                if name != "desktop-build.json":
                    (result / name).write_bytes(content)
                    digest = sha256(content).hexdigest()
                    assets.append({"name": name, "size": len(content), "sha256": digest})
            second = (result.name == hosted.platform) != (result.name == swapped)
            return {
                "schema": BUILD_SCHEMA,
                "app": candidate.app,
                "sourceSha": candidate.source,
                "tag": candidate.tag,
                "gitlabPipelineId": str(candidate.pipeline),
                "githubRunId": str(hosted.run_id),
                "githubRunAttempt": "2" if second else "1",
                "releaseAuthorized": False,
                "platform": result.name,
                "assets": assets,
            }

        with (
            TemporaryDirectory() as root,
            patch("hosted_release_intake.unseal", side_effect=unseal),
        ):
            return intake(
                candidate,
                *hosted.evidence(),
                run_id=hosted.run_id,
                attempt=2,
                github=hosted.read,
                download=download,
                age="unused",
                identity="unused",
                recipient_of_identity=lambda _: hosted.proof["artifactRecipient"],
                destination=Path(root) / "staged",
                now=hosted.now,
            )


class AdeaPreflightTest(unittest.TestCase):
    """Adea adds a preflight job that every build needs."""

    def hosted(self):
        hosted = Hosted(LOST)
        hosted.candidate = Candidate(
            "adea", hosted.candidate.tag, hosted.candidate.source, PIPELINE
        )
        for run in (hosted.first, hosted.run):
            for key in ("repository", "head_repository"):
                run[key]["full_name"] = hosted.candidate.repository
        steps = REQUIRED_STEPS["adea"]
        assert steps[-1] == CIPHERTEXT_STEP
        for job in hosted.jobs["jobs"]:
            platform = job["name"].removeprefix("Build Cortana ")
            job.update(name=f"Build Adea {platform}", labels=[ADEA_RUNNERS[platform]])
            if job is not hosted.lost:
                job["steps"] = [{**PASSED, "name": x, "number": n} for n, x in enumerate(steps, 1)]
        preflight = {
            **deepcopy(hosted.job("linux-x64")),
            "id": 9,
            "name": "preflight",
            "steps": [{**PASSED, "name": ADEA_PREFLIGHT_STEPS[0], "number": 2}],
        }
        hosted.jobs["jobs"].insert(0, preflight)
        hosted.jobs["total_count"] = 6
        return hosted

    def test_a_passed_preflight_is_carried_and_a_lost_one_is_refused(self):
        hosted = self.hosted()
        hosted.second_attempt()
        self.assertEqual(set(hosted.inventory()), set(PLATFORMS))
        # A lost preflight skips every build, and a skipped job carries no runner message.
        for job in hosted.jobs["jobs"][1:]:
            job.update(conclusion="skipped", steps=[])
        with self.assertRaises(Refused):
            hosted.inventory()


if __name__ == "__main__":
    unittest.main()
