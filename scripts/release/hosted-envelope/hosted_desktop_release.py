"""Strict handoff contracts for GitLab-qualified, GitHub-hosted desktop builds.

Nothing in this module dispatches on import, signs or publishes. A GitLab
caller must first obtain a successful job and its exact admission artifact.
A GitHub build receipt is explicitly not release authorization.
"""
from dataclasses import dataclass
import hashlib
import json
import os
import re
import stat
import sys
import urllib.error
import urllib.request

REPOSITORIES = {
    'adea': (88672280, 'AndrewM-F/adea'),
    'cortana': (88668306, 'AndrewM-F/cortana'),
}
WORKFLOW = 'desktop-release.yml'
ADMISSION_JOB = 'desktop-github-release-admission'
ADMISSION_SCHEMA = 'adea/hosted-desktop-admission/v1'
UNSIGNED_PREVIEW = 'github-unsigned-preview'
BUILD_SCHEMA = 'adea/hosted-desktop-build/v1'
PLATFORMS = ('linux-x64', 'linux-arm64', 'macos-arm64', 'macos-x64', 'windows-x64')
TAG = re.compile(r'v(?:0|[1-9]\d{0,9})\.(?:0|[1-9]\d{0,9})\.(?:0|[1-9]\d{0,9})')
SOURCE = re.compile(r'[0-9a-f]{40}')
DIGEST = re.compile(r'[0-9a-f]{64}')
# age 1.4 native hybrid recipient, not an SSH/plugin/alternate input.
RECIPIENT = re.compile(r'age1pq1[023456789acdefghjklmnpqrstuvwxyz]{1952}')
NAME = re.compile(r'[A-Za-z0-9][A-Za-z0-9._-]{0,199}')
MAX_ASSET = 2 * 1024 ** 3


class Refused(ValueError):
    """The evidence is insufficient for the requested handoff."""


def require(condition, message):
    if not condition:
        raise Refused(message)


def identifier(value):
    return type(value) is int and 0 < value < 2 ** 53


@dataclass(frozen=True)
class Candidate:
    app: str
    tag: str
    source: str
    pipeline: int

    def __post_init__(self):
        require(isinstance(self.app, str) and self.app in REPOSITORIES, 'unsupported product')
        require(isinstance(self.tag, str) and TAG.fullmatch(self.tag), 'invalid release tag')
        require(isinstance(self.source, str) and SOURCE.fullmatch(self.source), 'invalid source')
        require(identifier(self.pipeline), 'invalid GitLab pipeline id')

    @property
    def project(self):
        return REPOSITORIES[self.app][0]

    @property
    def repository(self):
        return REPOSITORIES[self.app][1]


def require_preview_policy(proof, *, now=None):
    """The proof names the unsigned GitHub route. It carries no time window: the daily release is
    authorized by fleet qualification of its exact commit, not by a deadline."""
    del now
    require(proof.get('releasePolicy') == UNSIGNED_PREVIEW and 'previewExpiresAt' not in proof,
            'no unsigned-preview release policy')


def admission(candidate, tag, pipeline, job, proof):
    """Bind a pre-dispatch handoff to exact GitLab tag, pipeline, and proof job."""
    require(all(isinstance(x, dict) for x in (tag, pipeline, job, proof)),
            'missing GitLab admission evidence')
    tag_commit = tag.get('commit')
    require(tag.get('name') == candidate.tag and tag.get('protected') is True
            and isinstance(tag_commit, dict) and tag_commit.get('id') == candidate.source,
            'the GitLab tag is not protected at the expected commit')
    require(pipeline.get('id') == candidate.pipeline
            and pipeline.get('project_id') == candidate.project
            and pipeline.get('ref') == candidate.tag and pipeline.get('tag') is True
            and pipeline.get('sha') == candidate.source,
            'the GitLab pipeline does not bind this release')
    job_pipeline = job.get('pipeline')
    commit = job.get('commit')
    require(isinstance(job_pipeline, dict) and job_pipeline.get('id') == candidate.pipeline
            and isinstance(commit, dict) and commit.get('id') == candidate.source
            and identifier(job.get('id')) and job.get('name') == ADMISSION_JOB
            and job.get('tag') is True and job.get('ref') == candidate.tag
            and job.get('allow_failure') is False and job.get('status') == 'success',
            'the required GitLab admission job has not passed')
    require(proof.get('schema') == ADMISSION_SCHEMA and proof.get('app') == candidate.app
            and proof.get('sourceSha') == candidate.source and proof.get('tag') == candidate.tag
            and proof.get('projectId') == candidate.project
            and proof.get('pipelineId') == candidate.pipeline
            and proof.get('jobId') == job.get('id')
            and proof.get('qualification') == 'passed'
            and identifier(proof.get('qualificationPipelineId'))
            and isinstance(proof.get('artifactRecipient'), str)
            and RECIPIENT.fullmatch(proof['artifactRecipient']),
            'the admission artifact does not authorize this exact release')


def dispatch(candidate, tag, pipeline, job, proof, github, *, preview=False, now=None):
    """One tagged workflow dispatch after exact admission and mirrored SHA verification.

    The injected GitHub client is tied to the target repository and fixed API
    origin. Calls below never contain a credential or a user-controlled URL.
    Never retry the POST automatically when a response is missing.
    """
    admission(candidate, tag, pipeline, job, proof)
    if preview:
        require_preview_policy(proof, now=now)
    else:
        require('releasePolicy' not in proof and 'previewExpiresAt' not in proof,
                'an unsigned preview cannot use the normal dispatch path')
    root = f'/repos/{candidate.repository}'
    workflow = f'{root}/actions/workflows/{WORKFLOW}'
    mirrored = github('GET', f'{root}/commits/{candidate.tag}')
    require(isinstance(mirrored, dict) and mirrored.get('sha') == candidate.source,
            'GitHub does not have the exact release tag')
    listing = github('GET', f'{workflow}/runs?event=workflow_dispatch'
                     f'&head_sha={candidate.source}&per_page=1')
    require(isinstance(listing, dict) and type(listing.get('total_count')) is int
            and listing['total_count'] == 0 and listing.get('workflow_runs') == [],
            'an existing or ambiguous GitHub run must be resolved before dispatch')
    result = github('POST', f'{workflow}/dispatches', {
        'ref': candidate.tag,
        'inputs': {
            'tag': candidate.tag,
            'source_sha': candidate.source,
            'gitlab_pipeline_id': str(candidate.pipeline),
        },
    })
    require(isinstance(result, dict) and identifier(result.get('workflow_run_id')),
            'GitHub did not return an exact run id; do not retry blindly')
    return result['workflow_run_id']


def minimum_installers(candidate, platform):
    """The full first-release matrix, unavailable formats are not opt-outs."""
    stem = f'{candidate.app.capitalize()}-{candidate.tag}-{platform}'
    if platform.startswith('macos-'):
        return {stem + '.dmg'}
    if platform == 'windows-x64':
        return {stem + '-Setup.exe'}
    return {stem + '.AppImage', stem + '.deb'}


def allowed_build_assets(candidate, platform):
    stem = f'{candidate.app.capitalize()}-{candidate.tag}-{platform}'
    updater = '.app.tar.zst' if candidate.app == 'adea' and platform.startswith('macos-') else '.tar.zst'
    cli = f'{candidate.app}-cli-{candidate.tag}-{platform}'
    names = minimum_installers(candidate, platform) | {stem + updater}
    if platform == 'windows-x64':
        return names | {stem + '-Setup.zip', cli + '.zip'}
    if platform.startswith('linux-'):
        names |= {stem + '-Setup.tar.gz'}
    return names | {cli + '.tar.gz'}


def build_cohort(candidate, run_id, run_attempt, manifests, *, carried=()):
    """Validate exact build worker receipts. The output still cannot authorize publishing.

    `carried` names the platforms whose first-attempt job is reused by the second attempt.
    """
    require(identifier(run_id) and identifier(run_attempt), 'invalid GitHub workflow identity')
    require(isinstance(manifests, list) and len(manifests) == len(PLATFORMS),
            'the full five-platform cohort is required')
    platforms = set()
    all_assets = {}
    for manifest in manifests:
        require(isinstance(manifest, dict), 'malformed hosted build receipt')
        platform = manifest.get('platform')
        require(isinstance(platform, str) and platform in PLATFORMS and platform not in platforms,
                'duplicate or unsupported hosted build platform')
        platforms.add(platform)
        require(manifest.get('schema') == BUILD_SCHEMA and manifest.get('app') == candidate.app
                and manifest.get('sourceSha') == candidate.source
                and manifest.get('tag') == candidate.tag
                and manifest.get('gitlabPipelineId') == str(candidate.pipeline)
                and manifest.get('githubRunId') == str(run_id)
                and manifest.get('githubRunAttempt') == str(1 if platform in carried else run_attempt)
                and manifest.get('releaseAuthorized') is False,
                'a hosted build receipt belongs to a different or unauthorized cohort')
        assets = manifest.get('assets')
        require(isinstance(assets, list) and 0 < len(assets) < 20, 'invalid hosted build asset list')
        installers = set()
        allowed = allowed_build_assets(candidate, platform)
        for asset in assets:
            require(isinstance(asset, dict) and set(asset) == {'name', 'size', 'sha256'},
                    'invalid hosted build asset')
            name = asset['name']
            require(isinstance(name, str) and NAME.fullmatch(name)
                    and name in allowed and name not in all_assets,
                    'unexpected or duplicate hosted build asset name')
            require(type(asset['size']) is int and 0 < asset['size'] < MAX_ASSET
                    and isinstance(asset['sha256'], str) and DIGEST.fullmatch(asset['sha256']),
                    'invalid hosted build asset size or SHA-256')
            installers.add(name)
            all_assets[name] = asset
        require(minimum_installers(candidate, platform) <= installers,
                'hosted build is missing a required native installer format')
    return tuple(all_assets[name] for name in sorted(all_assets))

def verify_asset(directory, asset):
    """Compare actual extracted bytes against a validated build receipt.

    A successful hash is only a transport check; it is not signature, native
    installation or fleet qualification evidence. Do not follow an asset link.
    """
    name = asset.get('name')
    require(isinstance(name, str) and NAME.fullmatch(name), 'invalid local asset name')
    require(type(asset.get('size')) is int and 0 < asset['size'] < MAX_ASSET
            and isinstance(asset.get('sha256'), str) and DIGEST.fullmatch(asset['sha256']),
            'invalid local asset declaration')
    try:
        fd = os.open(os.path.join(directory, name), os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, 'rb') as file:
            state = os.fstat(file.fileno())
            require(stat.S_ISREG(state.st_mode) and state.st_size == asset['size'],
                    'unexpected local asset type or size')
            digest = hashlib.sha256()
            count = 0
            for chunk in iter(lambda: file.read(1024 * 1024), b''):
                count += len(chunk)
                require(count <= asset['size'], 'local asset exceeded its declared size')
                digest.update(chunk)
            require(count == asset['size'] and digest.hexdigest() == asset['sha256'],
                    'local asset checksum or size mismatch')
    except OSError as error:
        raise Refused('verified local asset could not be read') from error

class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Never forward a release credential to an upstream-selected destination."""
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class RateLimited(Refused):
    def __init__(self, retry_after):
        super().__init__('release API read rate limited (429)')
        self.retry_after = retry_after


def api_client(origin, headers):
    opener = urllib.request.build_opener(NoRedirect())

    def call(method, path, payload=None, *, expected=200):
        require(isinstance(path, str) and path.startswith('/') and not path.startswith('//'),
                'invalid release API path')
        request = urllib.request.Request(
            origin + path,
            data=json.dumps(payload).encode('utf-8') if payload is not None else None,
            method=method,
            headers=headers,
        )
        try:
            with opener.open(request, timeout=20) as response:
                require(response.status == expected, 'release API did not return the expected status')
                if expected == 201:
                    return None  # GitHub documents no response body for an accepted re-run.
                body = response.read(1024 * 1024 + 1)
        except (urllib.error.URLError, TimeoutError) as error:
            status = getattr(error, 'code', None)
            if isinstance(error, urllib.error.HTTPError):
                error.close()
            if method == 'GET' and status == 429:
                raise RateLimited((error.headers or {}).get('Retry-After')) from None
            detail = f' ({status})' if isinstance(status, int) else ''
            raise Refused(f'release API request failed{detail}; check the exact run before retry') from None
        require(len(body) <= 1024 * 1024, 'release API response is larger than its bound')
        try:
            return json.loads(body)
        except (ValueError, UnicodeError):
            raise Refused('release API did not return JSON') from None

    return call


def env_number(environ, name):
    value = environ.get(name, '')
    require(isinstance(value, str) and re.fullmatch(r'[1-9][0-9]{0,15}', value),
            f'invalid {name}')
    return int(value)


def protected_candidate(environ):
    require(environ.get('GITLAB_CI') == 'true' and environ.get('CI_COMMIT_REF_PROTECTED') == 'true'
            and environ.get('DESKTOP_GITHUB_RELEASE_ENABLED') == '1'
            and environ.get('CI_JOB_NAME') == 'desktop-github-dispatch',
            'dispatch is not armed on the protected GitLab release job')
    project = env_number(environ, 'CI_PROJECT_ID')
    app = next((key for key, value in REPOSITORIES.items() if value[0] == project), '')
    return Candidate(app, environ.get('CI_COMMIT_TAG'), environ.get('CI_COMMIT_SHA'),
                     env_number(environ, 'CI_PIPELINE_ID'))


def prior_dispatch(candidate, current, admission_id, gitlab):
    """Only the first protected job may POST. Retries must have its original receipt."""
    root = f'/projects/{candidate.project}'
    jobs = gitlab('GET', f'{root}/pipelines/{candidate.pipeline}/jobs?include_retried=true&per_page=100')
    require(isinstance(jobs, list) and len(jobs) < 100
            and all(isinstance(row, dict) and identifier(row.get('id'))
                    and isinstance(row.get('name'), str) for row in jobs)
            and len({row['id'] for row in jobs}) == len(jobs), 'incomplete dispatch history')
    require([row['id'] for row in jobs if row['name'] == ADMISSION_JOB] == [admission_id],
            'admission changed or is ambiguous')
    attempts = [row for row in jobs if row['name'] == 'desktop-github-dispatch']
    require(any(row['id'] == current for row in attempts), 'missing current dispatch')
    for row in attempts:
        require(row.get('ref') == candidate.tag and row.get('tag') is True
                and row.get('allow_failure') is False and row['id'] <= current
                and row.get('status') == ('running' if row['id'] == current else 'failed')
                and isinstance(row.get('pipeline'), dict) and row['pipeline'].get('id') == candidate.pipeline
                and isinstance(row.get('commit'), dict) and row['commit'].get('id') == candidate.source,
                'dispatch history does not match this release')
    original = min(row['id'] for row in attempts)
    if original == current:
        return None
    receipt = gitlab('GET', f'{root}/jobs/{original}/artifacts/desktop-github-run.json')
    require(isinstance(receipt, dict) and set(receipt) == {'githubRunId'}
            and identifier(receipt['githubRunId']), 'missing original dispatch receipt')
    return receipt['githubRunId']


def dispatch_from_gitlab(environ, gitlab, github):
    candidate = protected_candidate(environ)
    job_id = env_number(environ, 'DESKTOP_GITHUB_ADMISSION_JOB_ID')
    root = f'/projects/{candidate.project}'
    tag_info = gitlab('GET', f'{root}/repository/tags/{candidate.tag}')
    pipeline = gitlab('GET', f'{root}/pipelines/{candidate.pipeline}')
    job = gitlab('GET', f'{root}/jobs/{job_id}')
    require(isinstance(job, dict) and job.get('id') == job_id,
            'the fetched GitLab job does not match the configured admission job')
    proof = gitlab('GET', f'{root}/jobs/{job_id}/artifacts/desktop-release-admission.json')
    if candidate.app == 'cortana':
        admission(candidate, tag_info, pipeline, job, proof)
        previous = prior_dispatch(candidate, env_number(environ, 'CI_JOB_ID'), job_id, gitlab)
        if previous is not None:
            require(environ.get('DESKTOP_GITHUB_UNSIGNED_PREVIEW') == '1'
                    and pipeline.get('source') == 'api', 'recovery requires protected preview admission')
            require_preview_policy(proof)
            return previous
    return dispatch(candidate, tag_info, pipeline, job, proof, github,
                    preview=environ.get('DESKTOP_GITHUB_UNSIGNED_PREVIEW') == '1')


def github_action_credential(environ, slot):
    """Use the owner's existing protected token only for the approved preview jobs."""
    jobs = {'DESKTOP_GITHUB_DISPATCH_TOKEN': 'desktop-github-dispatch',
            'DESKTOP_GITHUB_ARTIFACT_READ_TOKEN': 'desktop-github-publish'}
    require(slot in jobs, 'unsupported GitHub Actions credential slot')
    scoped = environ.get(slot)
    if scoped:
        return scoped
    if (environ.get('DESKTOP_GITHUB_UNSIGNED_PREVIEW') == '1'
            and environ.get('CI_JOB_NAME') == jobs[slot]
            and environ.get('CI_COMMIT_REF_PROTECTED') == 'true'
            and environ.get('GITLAB_CI') == 'true'
            and environ.get('DESKTOP_GITHUB_RELEASE_ENABLED') == '1'):
        return environ.get('ADEA_GITHUB_RELEASE_TOKEN')
    return None


def main(environ=os.environ):
    try:
        protected_candidate(environ)
        gitlab_token = environ.get('DESKTOP_GITLAB_ADMISSION_READ_TOKEN')
        github_token = github_action_credential(environ, 'DESKTOP_GITHUB_DISPATCH_TOKEN')
        preview = environ.get('DESKTOP_GITHUB_UNSIGNED_PREVIEW') == '1'
        require(bool(github_token) and (bool(gitlab_token) or preview), 'missing scoped release dispatch credential')
        # Release receipt and provenance are public metadata for the two known products.
        gitlab = api_client('https://gitlab.com/api/v4', {'PRIVATE-TOKEN': gitlab_token} if gitlab_token else {})
        github = api_client('https://api.github.com', {
            'Authorization': f'Bearer {github_token}',
            'Accept': 'application/vnd.github+json',
            'Content-Type': 'application/json',
            'X-GitHub-Api-Version': '2026-03-10',
        })
        run_id = dispatch_from_gitlab(environ, gitlab, github)
        print(json.dumps({'githubRunId': run_id}))
        return 0
    except Refused as error:
        print(f'Desktop GitHub dispatch refused: {error}', file=sys.stderr)
        return 1


if __name__ == '__main__':
    sys.exit(main())
