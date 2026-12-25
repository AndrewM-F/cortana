"""Protected GitLab CLI for verified hosted staging; signing and publication are separate."""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile

from hosted_desktop_release import (
    PLATFORMS, REPOSITORIES, RECIPIENT, Candidate, Refused, admission, api_client, env_number,
    github_action_credential, identifier, require, require_preview_policy,
)
from hosted_release_envelope import bounded_read, install_age, source_file
from hosted_release_intake import ArtifactReadInterrupted, artifact_download, hosted_run_attempt, intake


AGE_PINS = Path(__file__).resolve().with_name('hosted-release-age.json')
AGE_PINS_SHA256 = 'a14354df43a877b160ddd759d9c8085ffc812d35abcbb4133475d8caab05343e'
CHILD_ENV = {'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8'}
INTAKE_STAGES = frozenset(('protected-input', 'initial-admission', 'setup-crypto', 'admission',
                           'recipient', 'inventory', 'cohort-validation', 'final-readback')) | {
    f'{phase}-{platform}'
    for phase in ('download', 'ciphertext', 'decrypt') for platform in PLATFORMS
}


def refusal_message(stage, error):
    category = 'read-interrupted' if isinstance(error, ArtifactReadInterrupted) else 'validation-or-io'
    safe_stage = stage if stage in INTAKE_STAGES else 'unknown'
    return f'Hosted desktop intake refused at stage={safe_stage} ({category}).'


def strict_object(pairs):
    keys = set()
    result = {}
    for key, value in pairs:
        require(key not in keys, 'duplicate key in protected input')
        keys.add(key)
        result[key] = value
    return result


def read_record(path, max_bytes):
    with source_file(path) as source:
        value = json.loads(bounded_read(source, max_bytes), object_pairs_hook=strict_object)
    require(isinstance(value, dict), 'protected input must be a JSON object')
    return value


def protected_context(environ):
    require(environ.get('GITLAB_CI') == 'true'
            and environ.get('CI_COMMIT_REF_PROTECTED') == 'true'
            and environ.get('CI_JOB_NAME') == 'desktop-github-publish'
            and environ.get('DESKTOP_GITHUB_UNSIGNED_PREVIEW') == '1',
            'hosted intake is not armed on the protected GitLab preview job')
    project = env_number(environ, 'CI_PROJECT_ID')
    app = next((name for name, data in REPOSITORIES.items() if data[0] == project), '')
    return Candidate(app, environ.get('CI_COMMIT_TAG'), environ.get('CI_COMMIT_SHA'),
                     env_number(environ, 'CI_PIPELINE_ID'))


def private_directory(path):
    info = path.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid() and not info.st_mode & 0o077,
            'work parent must be private to the protected job')


def identity_file(path):
    with source_file(path) as handle:
        info = os.fstat(handle.fileno())
        require(0 < info.st_size <= 64 * 1024 and info.st_uid == os.getuid() and not info.st_mode & 0o077,
                'native identity file must be private and bounded')


def recover_recipient(keygen, path):
    identity_file(path)
    result = subprocess.run(
        [str(keygen), '-y', str(path)], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        stdin=subprocess.DEVNULL, env=CHILD_ENV, timeout=15, check=False,
    )
    require(result.returncode == 0 and len(result.stdout) <= 4096,
            'could not recover the pinned native age recipient')
    recipient = result.stdout.decode('ascii').removesuffix('\n')
    require(RECIPIENT.fullmatch(recipient), 'expected one hybrid native age recipient')
    return recipient


def pinned_age(pins, destination):
    with source_file(pins) as original:
        payload = bounded_read(original, 32 * 1024)
    require(sha256(payload).hexdigest() == AGE_PINS_SHA256, 'unreviewed native age pin file')
    with tempfile.TemporaryDirectory(prefix='.age-pins-', dir=destination.parent) as temp:
        copy = Path(temp) / 'verified-pins.json'
        with copy.open('xb') as file:
            file.write(payload)
        install_age(copy, destination)


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dispatch', required=True, type=Path)
    parser.add_argument('--admission', required=True, type=Path)
    parser.add_argument('--identity-file', required=True, type=Path)
    parser.add_argument('--age', required=True, type=Path)
    parser.add_argument('--pins', type=Path, default=AGE_PINS)
    parser.add_argument('--output', required=True, type=Path)
    return parser.parse_args(argv)


def main(argv=None):
    opts = arguments(argv)
    phase = 'protected-input'

    def stage(value):
        nonlocal phase
        phase = value

    try:
        environ = os.environ
        candidate = protected_context(environ)
        gh_read = github_action_credential(environ, 'DESKTOP_GITHUB_ARTIFACT_READ_TOKEN')
        gitlab_read = environ.get('DESKTOP_GITLAB_ADMISSION_READ_TOKEN', '')
        require(bool(gh_read), 'missing approved GitHub artifact access')
        # Keep HTTP read credentials in process memory, never in child crypto process environment.
        # This is a dedicated CLI process; its parent shell and later signer are not modified.
        environ.clear()
        environ.update(CHILD_ENV)
        os.umask(0o077)
        dispatch = read_record(opts.dispatch, 4096)
        require(set(dispatch) == {'githubRunId'} and identifier(dispatch['githubRunId']),
                'invalid protected GitHub dispatch receipt')
        proof = read_record(opts.admission, 32 * 1024)
        job_id = proof.get('jobId')
        require(identifier(job_id), 'invalid protected GitLab admission job ID')
        require_preview_policy(proof)
        identity = opts.identity_file.absolute()
        identity_file(identity)
        expected_age = opts.age.absolute()
        output = opts.output.absolute()
        require(expected_age.name == 'age' and not expected_age.parent.exists()
                and not expected_age.parent.is_symlink(), 'expected a fresh native age installation')
        private_directory(expected_age.parent.parent)
        private_directory(output.parent)
        require(not output.exists() and not output.is_symlink(), 'expected a fresh hosted staging path')
        gitlab = api_client('https://gitlab.com/api/v4',
                            {'PRIVATE-TOKEN': gitlab_read} if gitlab_read else {})
        github = api_client('https://api.github.com', {
            'Authorization': f'Bearer {gh_read}', 'Accept': 'application/vnd.github+json',
            'X-GitHub-Api-Version': '2026-03-10',
        })
        root = f'/projects/{candidate.project}'

        def read_admission():
            tag, pipe, job, current = (
                gitlab('GET', f'{root}/repository/tags/{candidate.tag}'),
                gitlab('GET', f'{root}/pipelines/{candidate.pipeline}'),
                gitlab('GET', f'{root}/jobs/{job_id}'),
                gitlab('GET', f'{root}/jobs/{job_id}/artifacts/desktop-release-admission.json'),
            )
            require(isinstance(job, dict) and job.get('id') == job_id and current == proof,
                    'protected GitLab admission receipt changed')
            return tag, pipe, job, current

        stage('initial-admission')
        protected_evidence = read_admission()
        admission(candidate, *protected_evidence)
        stage('setup-crypto')
        pinned_age(opts.pins, expected_age.parent)
        keygen = expected_age.with_name('age-keygen')
        require(expected_age.is_file() and not expected_age.is_symlink()
                and keygen.is_file() and not keygen.is_symlink(), 'expected pinned native age programs')
        stage('inventory')
        attempt = hosted_run_attempt(candidate, dispatch['githubRunId'], lambda path: github('GET', path))
        intake(candidate, *protected_evidence, run_id=dispatch['githubRunId'], attempt=attempt,
               github=lambda path: github('GET', path),
               download=lambda artifact_id: artifact_download(candidate.repository, gh_read, artifact_id),
               age=expected_age, identity=identity,
               recipient_of_identity=lambda path: recover_recipient(keygen, path),
               destination=output, refresh_admission=read_admission, on_stage=stage)
    except (Refused, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(refusal_message(phase, error), file=sys.stderr)
        return 1
    print('Protected hosted staging validated; no release authorization issued.')
    return 0


if __name__ == '__main__':
    sys.exit(main())
