"""Read-only staged intake. A successful intake neither signs nor authorizes publication."""

from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
import json
from http.client import IncompleteRead
import os
from pathlib import Path
import re
import shutil
import stat
import tempfile
from time import monotonic, sleep
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import Request, build_opener
import zipfile

from hosted_desktop_release import (
    PLATFORMS, REPOSITORIES, WORKFLOW, Candidate, NoRedirect, Refused, admission, allowed_build_assets,
    build_cohort, env_number, identifier, require, verify_asset, MAX_ASSET,
)
from hosted_release_envelope import MANIFEST, MAX_MANIFEST, MAX_OVERHEAD, unseal


# Exact repo path is selected by Candidate; no external API path or archive origin is configurable.
WORKFLOW_PATH = f'.github/workflows/{WORKFLOW}'
RUNNERS = {
    'linux-x64': 'ubuntu-24.04',
    'linux-arm64': 'ubuntu-24.04-arm',
    'macos-arm64': 'macos-26',
    'macos-x64': 'macos-26-intel',
    'windows-x64': 'windows-2025',
}
ADEA_RUNNERS = {**RUNNERS, 'macos-arm64': 'macos-15', 'macos-x64': 'macos-15-intel'}
CIPHERTEXT_STEP = 'Hand off only ciphertext for protected qualification'
REQUIRED_STEPS = {
    'adea': ('Build and verify staged desktop files',
             'Encrypt complete staging output to the admitted GitLab recipient', CIPHERTEXT_STEP),
    'cortana': ('Require the successful protected GitLab job before building',
                'Build and measure staged desktop files',
                'Install and launch the exact unsigned preview installers',
                'Encrypt with the exact admitted public recipient', CIPHERTEXT_STEP),
}
ADEA_PREFLIGHT_STEPS = ('Require an exact tag ref before checkout',)
ARCHIVE_LIMIT = 4 * 1024 ** 3
COHORT_LIMIT = 12 * 1024 ** 3
CHUNK = 1024 ** 2
WAIT_HEARTBEAT_SECONDS = 5 * 60
# The only two GitHub annotations that prove a job lost its hosted runner. Compared exactly.
LOST_RUNNER_MESSAGES = frozenset((
    'The hosted runner lost communication with the server. Anything in your workflow that terminates '
    'the runner process, starves it for CPU/Memory, or blocks its network access can cause this error.',
    'The job was not acquired by Runner of type hosted even after multiple attempts',
))
ARTIFACT_READ_SECONDS = 600
ARTIFACT_READ_ATTEMPTS = 5
TRANSIENT_READ_HTTP = frozenset((408, 502, 503, 504))


class ArtifactReadInterrupted(Refused):
    """A transient transport interruption, never an artifact validation failure."""


def transient_http(error):
    return error.code in TRANSIENT_READ_HTTP and not (error.headers or {}).get('Retry-After')


def timestamp(value):
    require(isinstance(value, str) and re.fullmatch(
        r'\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,6})?Z', value), 'invalid hosted evidence time')
    return datetime.fromisoformat(value.replace('Z', '+00:00'))


def same_repo(meta, candidate, repository):
    return (isinstance(meta, dict) and meta.get('id') == repository
            and isinstance(meta.get('full_name'), str)
            and meta['full_name'].lower() == candidate.repository.lower())


def successful(value):
    return (isinstance(value, dict) and value.get('status') == 'completed'
            and value.get('conclusion') == 'success')


def hosted_workflow_scope(candidate, github):
    root = f'/repos/{candidate.repository}'
    workflow = github(f'{root}/actions/workflows/{WORKFLOW}')
    require(isinstance(workflow, dict), 'missing hosted workflow')
    workflow_id = workflow.get('id')
    require(identifier(workflow_id) and workflow.get('path') == WORKFLOW_PATH
            and workflow.get('state') == 'active', 'unknown or disabled hosted workflow')
    mirrored = github(f'{root}/commits/{candidate.tag}')
    require(isinstance(mirrored, dict) and mirrored.get('sha') == candidate.source,
            'the GitHub release tag no longer matches')
    return root, workflow_id


def hosted_run_repository(run):
    require(isinstance(run, dict) and isinstance(run.get('repository'), dict),
            'missing hosted repository')
    repo = run['repository'].get('id')
    require(identifier(repo), 'invalid hosted workflow repository')
    return repo


def require_bound_run(candidate, evidence, run_id, attempt, workflow_id, repo):
    require(isinstance(evidence, dict) and evidence.get('id') == run_id
            and type(evidence.get('run_attempt')) is int and evidence['run_attempt'] == attempt
            and evidence.get('workflow_id') == workflow_id
            and evidence.get('head_sha') == candidate.source and evidence.get('head_branch') == candidate.tag
            and evidence.get('event') == 'workflow_dispatch'
            and evidence.get('path') in (WORKFLOW_PATH, f'{WORKFLOW_PATH}@refs/tags/{candidate.tag}')
            and same_repo(evidence.get('repository'), candidate, repo)
            and same_repo(evidence.get('head_repository'), candidate, repo),
            'hosted workflow run or attempt does not match the accepted release')


def hosted_job_names(candidate):
    names = {f'Build {candidate.app.capitalize()} {platform}': platform for platform in PLATFORMS}
    if candidate.app == 'adea':
        names['preflight'] = 'preflight'
    return names


def hosted_run_attempt(candidate, run_id, github):
    """Name the attempt to ingest. The inventory check still has to accept it."""
    require(identifier(run_id), 'invalid expected hosted workflow run')
    run = github(f'/repos/{candidate.repository}/actions/runs/{run_id}')
    require(isinstance(run, dict) and run.get('id') == run_id
            and type(run.get('run_attempt')) is int and run['run_attempt'] in (1, 2),
            'only the first or second hosted workflow attempt can be ingested')
    return run['run_attempt']


def require_lost_runner(job, root, github):
    steps = job.get('steps')
    require(job.get('conclusion') in ('failure', 'cancelled') and isinstance(steps, list)
            and all(isinstance(step, dict) and 'conclusion' in step
                    and step['conclusion'] in (None, 'success', 'skipped') for step in steps),
            'a first-attempt hosted job failed for a reason other than a lost runner')
    notes = github(f"{root}/check-runs/{job['id']}/annotations?per_page=100")
    # GitHub adds capacity notices beside the runner failure. A full page may hide more failures.
    require(isinstance(notes, list) and 0 < len(notes) < 100
            and all(isinstance(note, dict) and note.get('annotation_level') in ('failure', 'notice')
                    for note in notes), 'missing or unexpected hosted job annotations')
    failures = [note.get('message') for note in notes if note['annotation_level'] == 'failure']
    require(len(failures) == 1 and isinstance(failures[0], str) and failures[0] in LOST_RUNNER_MESSAGES,
            'a first-attempt hosted job was not lost by its runner')


def lost_first_attempt(candidate, run_id, github, workflow_id, repo):
    """Prove that attempt 1 failed only by losing runners; return its times and passed jobs."""
    root = f'/repos/{candidate.repository}'
    path = f'{root}/actions/runs/{run_id}/attempts/1'
    first = github(path)
    require_bound_run(candidate, first, run_id, 1, workflow_id, repo)
    require(first.get('status') == 'completed' and first.get('conclusion') in ('failure', 'cancelled'),
            'the first hosted workflow attempt did not fail')
    listing = github(f'{path}/jobs?per_page=100')
    names = hosted_job_names(candidate)
    items = listing.get('jobs') if isinstance(listing, dict) else None
    require(isinstance(items, list) and listing.get('total_count') == len(names)
            and len(items) == len(names) and all(isinstance(job, dict) for job in items)
            and {job.get('name') for job in items} == set(names)
            and len({job.get('id') for job in items}) == len(names),
            'unexpected first-attempt hosted job inventory')
    passed = {}
    for job in items:
        require(identifier(job.get('id')) and job.get('run_id') == run_id
                and type(job.get('run_attempt')) is int and job['run_attempt'] == 1
                and job.get('head_sha') == candidate.source and job.get('status') == 'completed',
                'first-attempt hosted job does not match the accepted release')
        if successful(job):
            passed[job['name']] = job
        else:
            require_lost_runner(job, root, github)
    require(len(passed) < len(names), 'the first hosted workflow attempt lost no runner')
    return timestamp(first.get('run_started_at')), timestamp(first.get('updated_at')), passed


def second_attempt_job(job, run_id, source, passed):
    """Return the job that really ran: the first-attempt original when GitHub carried it over."""
    require(successful(job) and job.get('run_id') == run_id and job.get('head_sha') == source
            and type(job.get('run_attempt')) is int, 'invalid second-attempt hosted job')
    original = passed.get(job.get('name'))
    if original is None:
        require(job['run_attempt'] == 2, 'a lost hosted job did not run again')
        return job
    require(job['run_attempt'] in (1, 2)
            and all(isinstance(job.get(key), str) and job[key] == original.get(key)
                    for key in ('started_at', 'completed_at')),
            'a passed first-attempt job was run again')
    return original


def wait_for_initial_run(candidate, run_id, github, *, deadline, guard, clock=monotonic,
                         pause=sleep, heartbeat=None, rerun=None):
    """Wait for the exact first attempt, or for one second attempt after a lost runner.

    `github` only reads. `rerun` starts GitHub's re-run of the failed jobs; it is called at most
    once, and without it only the first attempt is accepted. Returns the attempt that passed.
    """
    require(identifier(run_id), 'invalid expected hosted workflow run')

    def check_window():
        guard()
        require(clock() < deadline, 'timed out waiting for the exact hosted workflow')

    def read(path):
        check_window()
        result = github(path)
        check_window()
        return result

    root, workflow_id = hosted_workflow_scope(candidate, read)
    path = f'{root}/actions/runs/{run_id}'
    repository = None
    next_heartbeat = clock()
    attempt = 1
    requested = False
    while True:
        run = read(path)
        if repository is None:
            repository = hosted_run_repository(run)
        if rerun is not None and attempt == 1 and isinstance(run, dict) and run.get('run_attempt') == 2:
            # Also reached when a person started the second attempt; the same proof is required.
            lost_first_attempt(candidate, run_id, read, workflow_id, repository)
            attempt = 2
        require_bound_run(candidate, run, run_id, attempt, workflow_id, repository)
        if run.get('status') == 'completed':
            if successful(run):
                return attempt
            require(attempt == 1, 'the second hosted workflow attempt did not pass')
            require(rerun is not None, 'the first hosted workflow attempt did not pass')
            # After the request, GitHub may still show the finished first attempt for a moment.
            if not requested:
                lost_first_attempt(candidate, run_id, read, workflow_id, repository)
                current = read(path)
                require_bound_run(candidate, current, run_id, 1, workflow_id, repository)
                require(current.get('status') == 'completed', 'the hosted workflow is already running again')
                requested = True
                rerun(f'{path}/rerun-failed-jobs')
        else:
            require(run.get('status') in ('requested', 'queued', 'pending', 'waiting', 'in_progress')
                    and 'conclusion' in run and run['conclusion'] is None,
                    'hosted workflow returned an unexpected pending state')
        now = clock()
        if heartbeat is not None and now >= next_heartbeat:
            heartbeat()
            next_heartbeat = now + WAIT_HEARTBEAT_SECONDS
        remaining = deadline - clock()
        require(remaining > 0, 'timed out waiting for the exact hosted workflow')
        pause(min(30, remaining))


def verified_inventory(candidate, run_id, attempt, github, *, now=None):
    """Accept an exact tagged run: its first attempt, or a second one after a lost runner.

    GitHub artifacts are not attempt-scoped, so each is bound to the times of the job that made it.
    """
    require(identifier(run_id) and type(attempt) is int and attempt in (1, 2),
            'only the first or second hosted workflow attempt can be ingested')
    now = now or datetime.now(timezone.utc)
    root, workflow_id = hosted_workflow_scope(candidate, github)
    path = f'{root}/actions/runs/{run_id}'
    run = github(path)
    exact_attempt = github(f'{path}/attempts/{attempt}')
    repo = hosted_run_repository(run)
    for evidence in (run, exact_attempt):
        require_bound_run(candidate, evidence, run_id, attempt, workflow_id, repo)
        require(successful(evidence), 'hosted workflow run or attempt did not pass')
    started = timestamp(run.get('run_started_at'))
    updated = timestamp(run.get('updated_at'))
    require(started <= updated <= now, 'hosted workflow completion time is inconsistent')
    first_started, first_updated, passed = started, updated, {}
    if attempt == 2:
        first_started, first_updated, passed = lost_first_attempt(
            candidate, run_id, github, workflow_id, repo)
        require(first_started <= first_updated <= now and first_started <= started,
                'hosted workflow attempt times are inconsistent')
    jobs = github(f'{path}/attempts/{attempt}/jobs?per_page=100')
    items = jobs.get('jobs')
    names = hosted_job_names(candidate)
    labels_by_platform = ADEA_RUNNERS if candidate.app == 'adea' else RUNNERS
    require(isinstance(items, list) and jobs.get('total_count') == len(names)
            and len(items) == len(names), 'unexpected hosted build job inventory')
    completed = {}
    job_ids = set()
    preflight = False
    for job in items:
        require(isinstance(job, dict), 'invalid hosted build job')
        opened, closed, ran_in = started, updated, attempt
        if attempt == 2:
            job = second_attempt_job(job, run_id, candidate.source, passed)
            if job['name'] in passed:
                opened, closed, ran_in = first_started, first_updated, 1
        platform = names.get(job.get('name'))
        label = 'ubuntu-24.04' if platform == 'preflight' else labels_by_platform.get(platform)
        require(label and platform not in completed and successful(job)
                and identifier(job.get('id')) and job['id'] not in job_ids
                and job.get('run_id') == run_id and job.get('head_sha') == candidate.source
                and identifier(job.get('runner_id')) and job.get('runner_group_name') == 'GitHub Actions'
                and job.get('labels') == [label],
                'hosted build job does not match its fixed platform runner')
        begin, finish = timestamp(job.get('started_at')), timestamp(job.get('completed_at'))
        require(opened <= begin <= finish <= closed, 'hosted build job time does not match the run')
        job_ids.add(job['id'])
        required_steps = ADEA_PREFLIGHT_STEPS if platform == 'preflight' else REQUIRED_STEPS[candidate.app]
        steps = job.get('steps')
        require(isinstance(steps, list) and all(isinstance(step, dict) for step in steps),
                'missing hosted build job steps')
        numbers = []
        for required in required_steps:
            matches = [step for step in steps if step.get('name') == required]
            require(len(matches) == 1 and successful(matches[0]) and identifier(matches[0].get('number')),
                    'required hosted job step did not pass')
            numbers.append(matches[0]['number'])
        require(all(earlier < later for earlier, later in zip(numbers, numbers[1:])),
                'required hosted job steps are out of order')
        if platform == 'preflight':
            require(not preflight, 'duplicate hosted preflight')
            preflight = True
            continue
        completed[platform] = (job['id'], begin, finish, ran_in)
    require(set(completed) == set(PLATFORMS) and (preflight or candidate.app != 'adea'),
            'hosted build job inventory is incomplete')

    listing = github(f'{path}/artifacts?per_page=100')
    assets = listing.get('artifacts')
    require(isinstance(assets, list) and listing.get('total_count') == len(PLATFORMS)
            and len(assets) == len(PLATFORMS), 'expected exactly five encrypted hosted artifacts')
    keys = {f'desktop-{platform}': platform for platform in PLATFORMS}
    verified = {}
    ids = set()
    total = 0
    for artifact in assets:
        require(isinstance(artifact, dict), 'invalid hosted artifact')
        platform = keys.get(artifact.get('name'))
        source = artifact.get('workflow_run')
        digest, size = artifact.get('digest'), artifact.get('size_in_bytes')
        require(platform and platform not in verified and identifier(artifact.get('id'))
                and artifact['id'] not in ids and artifact.get('expired') is False
                and type(size) is int and 0 < size <= ARCHIVE_LIMIT
                and isinstance(digest, str) and re.fullmatch(r'sha256:[0-9a-f]{64}', digest)
                and isinstance(source, dict) and source.get('id') == run_id
                and source.get('repository_id') == repo and source.get('head_repository_id') == repo
                and source.get('head_sha') == candidate.source and source.get('head_branch') == candidate.tag,
                'bad hosted artifact provenance, size, or digest')
        job_id, begin, finish, ran_in = completed[platform]
        created = timestamp(artifact.get('created_at'))
        require(begin <= created <= finish and created <= now < timestamp(artifact.get('expires_at')),
                'hosted artifact is expired or outside its exact job execution')
        total += size
        ids.add(artifact['id'])
        verified[platform] = (artifact['id'], job_id, size, digest, ran_in)
    require(total <= COHORT_LIMIT, 'encrypted hosted cohort exceeds its size limit')
    return verified


def save_zip(stream, destination, size, digest, *, deadline=None):
    h = hashlib.sha256()
    n = 0
    deadline = monotonic() + ARTIFACT_READ_SECONDS if deadline is None else deadline
    with destination.open('xb') as output:
        while chunk := stream.read(CHUNK):
            n += len(chunk)
            require(monotonic() <= deadline, 'hosted artifact read exceeded its time limit')
            require(n <= size, 'hosted artifact exceeds its authenticated size')
            h.update(chunk)
            output.write(chunk)
    require(n == size and f'sha256:{h.hexdigest()}' == digest,
            'hosted artifact archive size or digest does not match GitHub')


def unpack_ciphertext(candidate, platform, source, output):
    """Extract just one bounded set of flat regular ciphertext files."""
    manifest = MANIFEST + '.age'
    allowed = {name + '.age' for name in allowed_build_assets(candidate, platform)} | {manifest}
    # Screen central-directory size and member count before ZipFile allocates its metadata list.
    with source.open('rb') as handle:
        end = zipfile._EndRecData(handle)
    require(end is not None and end[1] == end[2] == 0 and end[3] == end[4]
            and 1 <= end[4] <= len(allowed) and 0 < end[5] <= 128 * 1024,
            'invalid hosted ciphertext ZIP directory')
    with zipfile.ZipFile(source) as archive:
        entries = archive.infolist()
        names = {entry.filename for entry in entries}
        require(len(entries) == len(names) and len(names) <= len(allowed) and manifest in names
                and names <= allowed, 'hosted archive has missing, extra, or duplicate ciphertext names')
        for entry in entries:
            bound = (MAX_MANIFEST if entry.filename == manifest else MAX_ASSET) + MAX_OVERHEAD
            mode = entry.external_attr >> 16
            require(entry.orig_filename == entry.filename and not entry.is_dir()
                    and stat.S_IFMT(mode) in (0, stat.S_IFREG)
                    and entry.compress_type in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
                    and entry.flag_bits & 1 == 0 and 0 < entry.file_size <= bound,
                    'invalid hosted ciphertext ZIP member type or size')
        require(sum(entry.file_size for entry in entries) <= ARCHIVE_LIMIT,
                'expanded ciphertext archive is too large')
        output.mkdir(mode=0o700)
        for entry in entries:
            count = 0
            with archive.open(entry) as original, (output / entry.filename).open('xb') as target:
                while chunk := original.read(CHUNK):
                    count += len(chunk)
                    require(count <= entry.file_size, 'ciphertext expanded beyond its ZIP declaration')
                    target.write(chunk)
            require(count == entry.file_size, 'ciphertext ZIP member is truncated')


def checked_blob(url):
    require(isinstance(url, str) and len(url) <= 8192, 'invalid hosted archive redirect')
    link = urlsplit(url)
    host = link.hostname or ''
    require(link.scheme == 'https' and link.netloc == host and not link.fragment
            and link.path.startswith('/') and not link.path.startswith('//') and bool(link.query)
            and (host == 'results-receiver.actions.githubusercontent.com'
                 or bool(re.fullmatch(r'productionresultssa[a-z0-9]+\.blob\.core\.windows\.net', host))),
            'unapproved hosted archive storage origin')
    return url


@contextmanager
def artifact_download(repository, token, artifact_id, *, opener=None):
    """One fixed authenticated Actions API read, then an anonymous HTTPS storage request."""
    require(repository in {value[1] for value in REPOSITORIES.values()}
            and identifier(artifact_id) and bool(token), 'invalid hosted artifact download request')
    opener = opener or build_opener(NoRedirect())
    try:
        request = Request(f'https://api.github.com/repos/{repository}/actions/artifacts/{artifact_id}/zip',
                          headers={'Authorization': f'Bearer {token}', 'Accept': 'application/vnd.github+json',
                                   'X-GitHub-Api-Version': '2026-03-10'})
        try:
            response = opener.open(request, timeout=30)
        except HTTPError as redirect:
            try:
                if transient_http(redirect):
                    raise ArtifactReadInterrupted('temporary GitHub artifact API failure') from None
                require(redirect.code == 302, 'hosted artifact download refused by GitHub')
                signed = checked_blob(redirect.headers.get('Location'))
            finally:
                redirect.close()
        else:
            response.close()
            raise Refused('expected an exact GitHub artifact redirect')
        with opener.open(Request(signed, headers={'Accept-Encoding': 'identity'}), timeout=60) as blob:
            require(blob.status == 200 and blob.headers.get('Content-Encoding') in (None, 'identity'),
                    'hosted artifact storage did not serve its original bytes')
            yield blob
    except HTTPError as error:
        try:
            if transient_http(error):
                raise ArtifactReadInterrupted('temporary hosted artifact storage failure') from None
            raise Refused('hosted artifact storage rejected the request') from None
        finally:
            error.close()
    except (ConnectionError, TimeoutError, IncompleteRead):
        raise ArtifactReadInterrupted('interrupted hosted artifact read') from None
    except URLError as error:
        if isinstance(error.reason, (ConnectionError, TimeoutError)):
            raise ArtifactReadInterrupted('interrupted hosted artifact request') from None
        raise Refused('could not finish the exact hosted artifact download') from None
    except (OSError, ValueError) as error:
        if isinstance(error, Refused):
            raise
        raise Refused('could not finish the exact hosted artifact download') from None


def receive_zip(active, download, artifact_id, archive, size, digest):
    """Retry an explicitly interrupted read; never retry validation or change the artifact."""
    deadline = monotonic() + ARTIFACT_READ_SECONDS
    for attempt in range(1, ARTIFACT_READ_ATTEMPTS + 1):
        active()
        require(monotonic() < deadline, 'hosted artifact read exceeded its time limit')
        try:
            with download(artifact_id) as stream:
                save_zip(stream, archive, size, digest, deadline=deadline)
            return
        except ArtifactReadInterrupted:
            if attempt == ARTIFACT_READ_ATTEMPTS or monotonic() >= deadline:
                raise
            archive.unlink(missing_ok=True)
            sleep(min(5 * attempt, max(0, deadline - monotonic())))


def intake(candidate, tag, pipeline, job, proof, *, run_id, attempt, github, download,
           age, identity, recipient_of_identity, destination, now=None, refresh_admission=None,
           on_stage=lambda stage: None):
    """Stage verified plaintext in fresh private scratch for the protected signer.

    `recipient_of_identity` is the locally trusted age-keygen recovery of the public recipient
    from the private native key. No signing or upload function can be called by this adapter.
    """
    # Shared review-time policy mandatory; absence on an older Suite revision must fail closed.
    from hosted_desktop_release import require_preview_policy

    def active():
        admission(candidate, tag, pipeline, job, proof)
        require_preview_policy(proof, now=now)
        if refresh_admission is not None:
            current = refresh_admission()
            admission(candidate, *current)
            require_preview_policy(current[3], now=now)
            require(current[3] == proof, 'the exact protected GitLab admission receipt changed')

    on_stage('admission')
    active()
    on_stage('recipient')
    require(recipient_of_identity(identity) == proof['artifactRecipient'],
            'the protected decryption key is not the admitted public recipient')
    on_stage('inventory')
    records = verified_inventory(candidate, run_id, attempt, github, now=now)
    target = Path(destination)
    parent = target.parent
    require(not target.exists() and not target.is_symlink(), 'expected a fresh hosted intake target')
    state = parent.lstat()
    require(stat.S_ISDIR(state.st_mode) and state.st_mode & 0o077 == 0 and state.st_uid == os.getuid(),
            'hosted intake target parent must be private to the protected job')
    with tempfile.TemporaryDirectory(prefix='.hosted-intake-', dir=parent) as scratch:
        scratch = Path(scratch)
        aggregate = scratch / 'staged'
        aggregate.mkdir(mode=0o700)
        manifests = []
        for platform in PLATFORMS:
            artifact_id, _, size, digest, _ = records[platform]
            archive, encrypted, result = scratch / 'artifact.zip', scratch / 'encrypted', scratch / platform
            on_stage(f'download-{platform}')
            receive_zip(active, download, artifact_id, archive, size, digest)
            on_stage(f'ciphertext-{platform}')
            try:
                unpack_ciphertext(candidate, platform, archive, encrypted)
            except (OSError, ValueError, zipfile.BadZipFile, RuntimeError):
                raise Refused('invalid hosted ciphertext archive') from None
            on_stage(f'decrypt-{platform}')
            doc = unseal(age, identity, encrypted, result)
            require(doc.get('platform') == platform, 'encrypted receipt is bound to the wrong hosted job')
            manifests.append(doc)
            archive.unlink()
            shutil.rmtree(encrypted)
        on_stage('cohort-validation')
        carried = {platform for platform, record in records.items() if record[4] != attempt}
        assets = build_cohort(candidate, run_id, attempt, manifests, carried=carried)
        for doc in manifests:
            platform = doc['platform']
            update_assets = {name for name in allowed_build_assets(candidate, platform)
                             if name.endswith('.tar.zst')}
            require(update_assets <= {asset['name'] for asset in doc['assets']},
                    'hosted cohort is missing the updater archive for a platform')
        for doc in manifests:
            for asset in doc['assets']:
                origin = scratch / doc['platform']
                verify_asset(origin, asset)
                (origin / asset['name']).rename(aggregate / asset['name'])
        on_stage('final-readback')
        active()
        require(verified_inventory(candidate, run_id, attempt, github, now=now) == records,
                'the hosted run, attempt, or artifact inventory changed during intake')
        receipt = {'schema': 'adea/hosted-desktop-intake/v1', 'app': candidate.app,
                   'sourceSha': candidate.source, 'tag': candidate.tag,
                   'gitlabPipelineId': candidate.pipeline, 'gitlabAdmissionJobId': job['id'],
                   'githubRunId': run_id, 'githubRunAttempt': attempt, 'releaseAuthorized': False,
                   'artifacts': {platform: {'id': record[0], 'jobId': record[1],
                                            'size': record[2], 'digest': record[3]}
                                 for platform, record in records.items()},
                   'assets': assets}
        with (aggregate / 'hosted-intake.json').open('x', encoding='utf-8') as output:
            json.dump(receipt, output, sort_keys=True)
            output.write('\n')
        require(not target.exists() and not target.is_symlink(), 'hosted intake target changed')
        aggregate.rename(target)
        return receipt


def protected_intake(environ, *, gitlab, github, download, age, identity, recipient_of_identity,
                     destination):
    """Adapter entry point for a dedicated artifact-intake job, not a build or signer job.

    Clients are GET-only callables accepting a fixed-origin relative path. Use separate scoped
    Actions read access, never the dispatcher or publisher token. The caller supplies the exact
    approved native age binary, its local recipient reader, and a private workspace destination.
    """
    require(environ.get('GITLAB_CI') == 'true'
            and environ.get('CI_COMMIT_REF_PROTECTED') == 'true'
            and environ.get('DESKTOP_GITHUB_UNSIGNED_PREVIEW') == '1'
            and environ.get('CI_JOB_NAME') == 'desktop-github-intake',
            'hosted intake is not armed on the protected GitLab release job')
    project = env_number(environ, 'CI_PROJECT_ID')
    app = next((item for item, value in REPOSITORIES.items() if value[0] == project), '')
    candidate = Candidate(app, environ.get('CI_COMMIT_TAG'), environ.get('CI_COMMIT_SHA'),
                          env_number(environ, 'CI_PIPELINE_ID'))
    job_id = env_number(environ, 'DESKTOP_GITHUB_ADMISSION_JOB_ID')
    run_id = env_number(environ, 'DESKTOP_GITHUB_WORKFLOW_RUN_ID')
    attempt = env_number(environ, 'DESKTOP_GITHUB_WORKFLOW_RUN_ATTEMPT')
    root = f'/projects/{project}'

    def load_admission():
        tag = gitlab(f'{root}/repository/tags/{candidate.tag}')
        pipeline = gitlab(f'{root}/pipelines/{candidate.pipeline}')
        job = gitlab(f'{root}/jobs/{job_id}')
        require(isinstance(job, dict) and job.get('id') == job_id, 'the GitLab admission job changed')
        proof = gitlab(f'{root}/jobs/{job_id}/artifacts/desktop-release-admission.json')
        return tag, pipeline, job, proof

    return intake(candidate, *load_admission(), run_id=run_id, attempt=attempt, github=github,
                  download=download, age=age, identity=identity,
                  recipient_of_identity=recipient_of_identity, destination=destination,
                  refresh_admission=load_admission)
