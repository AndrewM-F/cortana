"""Protected gate for one dispatched GitHub desktop build; never stages or publishes.

Its only write starts the second attempt of that build after GitHub lost a hosted runner.
"""

import argparse
import os
import sys
from email.utils import parsedate_to_datetime
from math import ceil
from pathlib import Path
from time import monotonic, sleep, time

from hosted_desktop_release import (
    REPOSITORIES,
    WORKFLOW,
    Candidate,
    RateLimited,
    Refused,
    admission,
    api_client,
    env_number,
    github_action_credential,
    identifier,
    prior_dispatch,
    require,
    require_preview_policy,
)
from hosted_release_intake import verified_inventory, wait_for_initial_run
from hosted_release_intake_cli import CHILD_ENV, read_record

WAIT_JOB = "desktop-github-dispatch"
WAIT_SECONDS = 210 * 60
# The dispatch job keeps its known GitHub credential, but the waiter must not receive
# the updater signing or private intake identity inputs.
PUBLISH_ONLY_INPUTS = (
    "DESKTOP_GITHUB_ARTIFACT_IDENTITY_FILE",
    "DESKTOP_UPDATE_SIGNING_KEY_B64",
    "CORTANA_ADDON_SIGNING_KEY_B64",
)


def protected_candidate(environ):
    require(
        environ.get("GITLAB_CI") == "true"
        and environ.get("CI_PIPELINE_SOURCE") == "api"
        and environ.get("CI_COMMIT_REF_PROTECTED") == "true"
        and environ.get("CI_JOB_NAME") == WAIT_JOB
        and environ.get("DESKTOP_GITHUB_RELEASE_ENABLED") == "1"
        and environ.get("DESKTOP_GITHUB_UNSIGNED_PREVIEW") == "1",
        "wait is not armed on the protected preview job",
    )
    require(
        not any(environ.get(name) for name in PUBLISH_ONLY_INPUTS),
        "hosted build waiter received private publisher inputs",
    )
    project = env_number(environ, "CI_PROJECT_ID")
    app = next((name for name, data in REPOSITORIES.items() if data[0] == project), "")
    return Candidate(
        app,
        environ.get("CI_COMMIT_TAG"),
        environ.get("CI_COMMIT_SHA"),
        env_number(environ, "CI_PIPELINE_ID"),
    )


def wait_for_release_build(
    candidate,
    dispatch,
    proof,
    gitlab,
    github,
    *,
    guard=None,
    clock=monotonic,
    pause=sleep,
    heartbeat=None,
    current_job=None,
    now=None,
):
    require(
        set(dispatch) == {"githubRunId"} and identifier(dispatch["githubRunId"]),
        "invalid protected GitHub dispatch receipt",
    )
    job_id = proof.get("jobId")
    require(identifier(job_id), "invalid protected GitLab admission job ID")
    if guard is None:

        def guard():
            require_preview_policy(proof)

    root = f"/projects/{candidate.project}"

    def verify_admission():
        guard()
        tag = gitlab("GET", f"{root}/repository/tags/{candidate.tag}")
        pipeline = gitlab("GET", f"{root}/pipelines/{candidate.pipeline}")
        job = gitlab("GET", f"{root}/jobs/{job_id}")
        current = gitlab("GET", f"{root}/jobs/{job_id}/artifacts/desktop-release-admission.json")
        require(
            isinstance(job, dict) and job.get("id") == job_id and current == proof,
            "protected GitLab admission changed while waiting for the hosted build",
        )
        admission(candidate, tag, pipeline, job, current)
        guard()

    deadline = clock() + WAIT_SECONDS

    def read(path):
        for retry in range(5):
            guard()
            require(clock() < deadline, "hosted read deadline reached")
            try:
                return github("GET", path)
            except RateLimited as error:
                if retry == 4:
                    raise
                value = error.retry_after
                delay = 60 * (2**retry)
                if value is not None:
                    if value.isascii() and value.isdecimal() and len(value) <= 9:
                        delay = max(1, int(value))
                    else:
                        try:
                            date = parsedate_to_datetime(value)
                            require(date.tzinfo is not None, "invalid Retry-After")
                            delay = max(1, ceil(date.timestamp() - time()))
                        except (ValueError, TypeError, OverflowError):
                            raise Refused("invalid Retry-After") from None
                require(clock() + delay < deadline, "rate limit exceeds hosted deadline")
                while delay:
                    guard()
                    if heartbeat:
                        heartbeat()
                    step = min(delay, 60)
                    pause(step)
                    delay -= step

    verify_admission()
    previous = (
        prior_dispatch(candidate, current_job, job_id, gitlab) if current_job is not None else None
    )
    if previous is not None:
        require(previous == dispatch["githubRunId"], "dispatch receipt changed")

    def rerun(path):
        require(previous is None, "recovery is read-only")
        verify_admission()
        # A failed or lost response is never retried: the request may already have been accepted.
        github("POST", path, expected=201)
        print("GitHub lost a hosted runner. Started the only second attempt.", flush=True)

    attempt = wait_for_initial_run(
        candidate,
        dispatch["githubRunId"],
        read,
        deadline=deadline,
        guard=guard,
        clock=clock,
        pause=pause,
        heartbeat=heartbeat,
        rerun=rerun,
    )
    if previous is not None:
        root = f"/repos/{candidate.repository}/actions/workflows/{WORKFLOW}"
        listing = read(
            f"{root}/runs?event=workflow_dispatch&head_sha={candidate.source}&per_page=2"
        )
        rows = listing.get("workflow_runs") if isinstance(listing, dict) else None
        require(
            isinstance(rows, list)
            and len(rows) == 1
            and isinstance(rows[0], dict)
            and type(listing.get("total_count")) is int
            and listing["total_count"] == 1
            and identifier(rows[0].get("id"))
            and rows[0]["id"] == previous,
            "original hosted run missing or ambiguous",
        )
        verified_inventory(candidate, previous, attempt, read, now=now)
    verify_admission()
    # An exit status is only a dependency gate. Intake independently re-verifies the candidate.
    return attempt


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dispatch", required=True, type=Path)
    parser.add_argument("--admission", required=True, type=Path)
    return parser.parse_args(argv)


def report_waiting():
    # GitLab drops silent jobs regardless of their configured timeout.
    print("Still waiting for the exact hosted desktop build.", flush=True)


def main(argv=None):
    opts = arguments(argv)
    try:
        candidate = protected_candidate(os.environ)
        gitlab_token = os.environ.get("DESKTOP_GITLAB_ADMISSION_READ_TOKEN")
        # The existing protected dispatch environment already has this credential.
        # Beside GitHub GET, the waiter can only re-run the failed jobs of the dispatched run.
        # It never receives a signing key.
        github_token = github_action_credential(os.environ, "DESKTOP_GITHUB_DISPATCH_TOKEN")
        require(
            bool(gitlab_token) and bool(github_token), "missing scoped desktop wait credentials"
        )
        current = env_number(os.environ, "CI_JOB_ID")
        os.environ.clear()
        os.environ.update(CHILD_ENV)
        dispatch = read_record(opts.dispatch, 4096)
        proof = read_record(opts.admission, 32 * 1024)
        gitlab = api_client("https://gitlab.com/api/v4", {"PRIVATE-TOKEN": gitlab_token})
        github = api_client(
            "https://api.github.com",
            {
                "Authorization": f"Bearer {github_token}",
                "Accept": "application/vnd.github+json",
                "X-GitHub-Api-Version": "2026-03-10",
            },
        )
        attempt = wait_for_release_build(
            candidate,
            dispatch,
            proof,
            gitlab,
            github,
            heartbeat=report_waiting,
            current_job=current,
        )
    except Refused as error:
        print(f"Hosted desktop build wait refused: {error}", file=sys.stderr)
        return 1
    except (OSError, ValueError, KeyError, TypeError):
        print("Hosted desktop build wait refused invalid protected input.", file=sys.stderr)
        return 1
    print(
        f"Exact hosted build attempt {attempt} completed. Intake must still verify all artifacts."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
