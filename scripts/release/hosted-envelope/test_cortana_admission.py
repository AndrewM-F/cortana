import unittest
from copy import deepcopy
from datetime import UTC, datetime

from cortana_admission import (
    PREVIEW_CUTOFF,
    PREVIEW_POLICY,
    admitted_recipient,
    candidate_from_environment,
)
from hosted_desktop_release import ADMISSION_JOB, ADMISSION_SCHEMA, Candidate, Refused

TAG, SHA, PROJECT, PIPELINE, JOB = "v1.2.3", "a" * 40, 88668306, 88, 99
CANDIDATE = Candidate("cortana", TAG, SHA, PIPELINE)
RECIPIENT = "age1pq1" + "q" * 1952
NOW = datetime(2026, 12, 10, 16, 59, 59, tzinfo=UTC)
ROOT = f"/projects/{PROJECT}"
TAG_PATH = f"{ROOT}/repository/tags/{TAG}"
PIPELINE_PATH = f"{ROOT}/pipelines/{PIPELINE}"
JOBS_PATH = PIPELINE_PATH + "/jobs?per_page=100&include_retried=false"
JOB_PATH = f"{ROOT}/jobs/{JOB}"
PROOF_PATH = JOB_PATH + "/artifacts/desktop-release-admission.json"


class CortanaAdmission(unittest.TestCase):
    def setUp(self):
        self.responses = {
            TAG_PATH: {"name": TAG, "protected": True, "commit": {"id": SHA}},
            PIPELINE_PATH: {
                "id": PIPELINE,
                "project_id": PROJECT,
                "sha": SHA,
                "ref": TAG,
                "tag": True,
            },
            JOBS_PATH: [
                {
                    "id": JOB,
                    "name": ADMISSION_JOB,
                    "pipeline": {"id": PIPELINE},
                    "commit": {"id": SHA},
                    "ref": TAG,
                    "tag": True,
                    "status": "success",
                    "allow_failure": False,
                }
            ],
            PROOF_PATH: {
                "schema": ADMISSION_SCHEMA,
                "app": "cortana",
                "tag": TAG,
                "sourceSha": SHA,
                "projectId": PROJECT,
                "pipelineId": PIPELINE,
                "jobId": JOB,
                "qualification": "passed",
                "qualificationPipelineId": 77,
                "artifactRecipient": RECIPIENT,
                "releasePolicy": PREVIEW_POLICY,
                "previewExpiresAt": PREVIEW_CUTOFF,
            },
        }

    def test_reads_exact_approved_recipient(self):
        calls = []

        def get(path):
            calls.append(path)
            return self.responses[path]

        self.assertEqual(admitted_recipient(CANDIDATE, get, NOW), RECIPIENT)
        self.assertEqual(calls, [TAG_PATH, PIPELINE_PATH, JOBS_PATH, PROOF_PATH])

    def test_rejects_wrong_metadata_and_nonhybrid_recipient(self):
        for path, patch in [
            (TAG_PATH, {"protected": False}),
            (PIPELINE_PATH, {"tag": False}),
            (PIPELINE_PATH, {"project_id": 77}),
            (JOBS_PATH, {"id": JOB + 1}),
            (JOBS_PATH, {"id": 0}),
            (JOBS_PATH, {"tag": False}),
            (JOBS_PATH, {"ref": "main"}),
            (JOBS_PATH, {"status": "running"}),
            (JOBS_PATH, {"allow_failure": True}),
            (JOBS_PATH, {"pipeline": {"id": 77}}),
            (PROOF_PATH, {"sourceSha": "b" * 40}),
            (PROOF_PATH, {"qualification": False}),
            (PROOF_PATH, {"artifactRecipient": "age1" + "q" * 1955}),
            (PROOF_PATH, {"artifactRecipient": RECIPIENT[:-1]}),
            (PROOF_PATH, {"releasePolicy": "stable"}),
            (PROOF_PATH, {"previewExpiresAt": "2026-12-09T14:00:00Z"}),
        ]:
            with self.subTest(path=path, patch=patch.keys()):
                responses = deepcopy(self.responses)
                target = responses[path][0] if path == JOBS_PATH else responses[path]
                target.update(patch)
                if path == JOBS_PATH and patch.get("id") == JOB + 1:
                    wrong_proof_path = (
                        f"{ROOT}/jobs/{JOB + 1}/artifacts/desktop-release-admission.json"
                    )
                    responses[wrong_proof_path] = responses[PROOF_PATH]
                with self.assertRaises(Refused):
                    admitted_recipient(CANDIDATE, responses.__getitem__, NOW)

    def test_refuses_ambiguous_admission_or_truncated_listing(self):
        for listing in ([], self.responses[JOBS_PATH] * 2, [{"name": "other"}] * 100):
            with self.subTest(size=len(listing)):
                self.responses[JOBS_PATH] = listing
                with self.assertRaises(Refused):
                    admitted_recipient(CANDIDATE, self.responses.__getitem__, NOW)

    def test_preview_is_not_admitted_before_exact_opening(self):
        with self.assertRaises(Refused):
            admitted_recipient(
                CANDIDATE,
                self.responses.__getitem__,
                datetime(2026, 12, 10, 14, 59, 59, tzinfo=UTC),
            )

    def test_preview_expires_at_exact_cutoff(self):
        with self.assertRaises(Refused):
            admitted_recipient(
                CANDIDATE, self.responses.__getitem__, datetime(2026, 12, 11, 22, tzinfo=UTC)
            )

    def test_process_context_requires_exact_workflow_tag(self):
        env = {
            "DESKTOP_RELEASE_TAG": TAG,
            "DESKTOP_SOURCE_SHA": SHA,
            "DESKTOP_GITLAB_PIPELINE_ID": str(PIPELINE),
            "GITHUB_ACTIONS": "true",
            "GITHUB_EVENT_NAME": "workflow_dispatch",
            "GITHUB_REPOSITORY": CANDIDATE.repository,
            "GITHUB_REF": "refs/tags/" + TAG,
            "GITHUB_SHA": SHA,
            "GITHUB_WORKFLOW_REF": CANDIDATE.repository
            + "/.github/workflows/desktop-release.yml@refs/tags/"
            + TAG,
        }
        self.assertEqual(candidate_from_environment(env), CANDIDATE)
        for key, value in [
            ("GITHUB_REF", "refs/heads/main"),
            ("GITHUB_SHA", "b" * 40),
            ("DESKTOP_GITLAB_PIPELINE_ID", "0"),
            ("GITHUB_EVENT_NAME", "push"),
        ]:
            with self.assertRaises(Refused):
                candidate_from_environment({**env, key: value})


if __name__ == "__main__":
    unittest.main()
