"""Use only public GitLab metadata and the exact admitted encryption recipient."""

import json
import os
import re
import subprocess
import sys
from datetime import UTC, datetime
from pathlib import Path
from urllib.parse import quote, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

from hosted_desktop_release import ADMISSION_JOB, Candidate, Refused, admission, identifier, require
from hosted_release_envelope import bounded_read, install_age, seal

MAX_JSON = 2 * 1024**2
GITLAB = "https://gitlab.com/api/v4"
ARTIFACT_HOST = "cdn.artifacts.gitlab-static.net"
PREVIEW_POLICY = "github-unsigned-preview"
PREVIEW_CUTOFF = "2026-12-11T22:00:00Z"
PREVIEW_OPENING = "2026-12-10T15:00:00Z"


class GitLabRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        endpoint = urlsplit(newurl)
        require(
            endpoint.scheme == "https"
            and endpoint.netloc in ("gitlab.com", ARTIFACT_HOST)
            and "/artifacts/" in urlsplit(req.full_url).path,
            "unexpected GitLab redirect",
        )
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def read_json(path):
    request = Request(GITLAB + path, headers={"User-Agent": "cortana-desktop-admission"})
    # This anonymous client uses no credential configuration, token or cookie jar.
    with build_opener(GitLabRedirect()).open(request, timeout=30) as response:
        return json.loads(bounded_read(response, MAX_JSON))


def candidate_from_environment(env):
    pipeline = env.get("DESKTOP_GITLAB_PIPELINE_ID", "")
    require(re.fullmatch(r"[1-9][0-9]{0,15}", pipeline), "invalid GitLab pipeline id")
    candidate = Candidate(
        "cortana", env.get("DESKTOP_RELEASE_TAG"), env.get("DESKTOP_SOURCE_SHA"), int(pipeline)
    )
    require(
        env.get("GITHUB_ACTIONS") == "true"
        and env.get("GITHUB_EVENT_NAME") == "workflow_dispatch"
        and env.get("GITHUB_REPOSITORY") == candidate.repository
        and env.get("GITHUB_REF") == "refs/tags/" + candidate.tag
        and env.get("GITHUB_WORKFLOW_REF")
        == candidate.repository
        + "/.github/workflows/desktop-release.yml@refs/tags/"
        + candidate.tag
        and env.get("GITHUB_SHA") == candidate.source,
        "not the exact tagged Cortana workflow dispatch",
    )
    return candidate


def require_preview(proof, now):
    opening = datetime.fromisoformat(PREVIEW_OPENING.replace("Z", "+00:00"))
    cutoff = datetime.fromisoformat(PREVIEW_CUTOFF.replace("Z", "+00:00"))
    require(
        proof.get("releasePolicy") == PREVIEW_POLICY
        and proof.get("previewExpiresAt") == PREVIEW_CUTOFF
        and opening <= now < cutoff,
        "missing or expired Cortana preview admission",
    )


def admitted_recipient(candidate, get=read_json, now=None):
    root = f"/projects/{candidate.project}"
    tag = get(f"{root}/repository/tags/{quote(candidate.tag, safe='')}")
    pipeline = get(f"{root}/pipelines/{candidate.pipeline}")
    # Retries are excluded by default. Fail closed on a full page instead of silently
    # assuming the required job is unique when another page could contain a match.
    jobs = get(f"{root}/pipelines/{candidate.pipeline}/jobs?per_page=100&include_retried=false")
    require(
        isinstance(jobs, list) and len(jobs) < 100 and all(isinstance(job, dict) for job in jobs),
        "incomplete GitLab job listing",
    )
    matches = [job for job in jobs if job.get("name") == ADMISSION_JOB]
    require(
        len(matches) == 1 and identifier(matches[0].get("id")),
        "missing or ambiguous GitLab admission job",
    )
    # The public pipeline listing contains the full job metadata; the standalone job API
    # requires a credential. Keep the public build runner credential-free.
    job = matches[0]
    job_id = job["id"]
    proof = get(f"{root}/jobs/{job_id}/artifacts/desktop-release-admission.json")
    admission(candidate, tag, pipeline, job, proof)
    require_preview(proof, now if now is not None else datetime.now(UTC))
    return proof["artifactRecipient"]


def main():
    try:
        candidate = candidate_from_environment(os.environ)
        recipient = admitted_recipient(candidate)
        if sys.argv[1:] == ["verify"]:
            return 0
        require(sys.argv[1:] == ["seal"], "expected verify or seal")
        temp = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True)
        age_dir = temp / "cortana-age-tool"
        install_age(Path(__file__).with_name("hosted-release-age.json"), age_dir)
        executable = age_dir / ("age.exe" if os.name == "nt" else "age")
        seal(executable, recipient, temp / "cortana-desktop", temp / "cortana-desktop-ciphertext")
    except (Refused, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        # Do not include a provider response, local path or release bytes in a public log.
        print(
            "Cortana hosted release refused: exact GitLab admission or encrypted handoff unavailable.",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
