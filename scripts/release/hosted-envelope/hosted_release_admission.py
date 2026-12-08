"""Produce the public receipt from the protected tag job's fleet evidence.

The product job must obtain the recipient from its private signing handoff.
This module never generates or receives that handoff's private identity.
"""
import argparse
import json
import os
from pathlib import Path
import sys
import time

from hosted_desktop_release import (
    ADMISSION_JOB, ADMISSION_SCHEMA, RECIPIENT, REPOSITORIES, SOURCE, UNSIGNED_PREVIEW,
    UNSIGNED_PREVIEW_EXPIRES, Candidate, Refused, api_client, env_number, identifier,
    require, require_preview_policy,
)


FLEET_DECISION_SCHEMA = 'adea-release-gate-decision/v1'


class SourceReleaseRunning(Refused):
    pass


def _admission_context(environ, recipient):
    require(environ.get('GITLAB_CI') == 'true'
            and environ.get('CI_JOB_NAME') == ADMISSION_JOB
            and environ.get('CI_COMMIT_REF_PROTECTED') == 'true'
            and environ.get('DESKTOP_GITHUB_RELEASE_ENABLED') == '1',
            'not running in the protected GitLab admission job')
    require(isinstance(recipient, str) and RECIPIENT.fullmatch(recipient),
            'missing a public hybrid artifact recipient')

    project = env_number(environ, 'CI_PROJECT_ID')
    app = next((app for app, (expected, _) in REPOSITORIES.items() if expected == project), '')
    candidate = Candidate(app, environ.get('CI_COMMIT_TAG'), environ.get('CI_COMMIT_SHA'),
                          env_number(environ, 'CI_PIPELINE_ID'))
    job = env_number(environ, 'CI_JOB_ID')
    require(identifier(job), 'invalid admission job identity')
    return candidate, job


def issue_from_protected_job(environ, recipient, release_job_id, gitlab, *, now=None, limit=1, wait=time.sleep):
    candidate, job = _admission_context(environ, recipient)
    for attempt in range(limit):
        try:
            verdict = read_protected_release_record(candidate, release_job_id, gitlab)
            break
        except SourceReleaseRunning:
            if attempt == limit - 1:
                raise
            wait(10)
    else:
        raise Refused('source release job could not be verified')
    receipt = _receipt(candidate, job, recipient, verdict)
    if environ.get('DESKTOP_GITHUB_UNSIGNED_PREVIEW') == '1':
        receipt.update(releasePolicy=UNSIGNED_PREVIEW, previewExpiresAt=UNSIGNED_PREVIEW_EXPIRES)
        require_preview_policy(receipt, now=now)
    return receipt


def _receipt(candidate, job, recipient, verdict):
    return {
        'schema': ADMISSION_SCHEMA,
        'app': candidate.app,
        'tag': candidate.tag,
        'sourceSha': candidate.source,
        'projectId': candidate.project,
        'pipelineId': candidate.pipeline,
        'jobId': job,
        'qualification': 'passed',
        'qualificationPipelineId': verdict['pipeline_id'],
        'artifactRecipient': recipient,
    }


def read_protected_release_record(candidate, release_job_id, gitlab):
    """Read the canonical decision from one successful GitLab release job.

    The transferred job ID is only a lookup hint. The caller's API client must
    be bound to GitLab; this function obtains artifact paths from no input.
    """
    require(identifier(release_job_id), 'invalid source release job')
    root = f'/projects/{candidate.project}'
    project = gitlab('GET', root)
    require(isinstance(project, dict) and project.get('id') == candidate.project,
            'wrong source release project')
    default = project.get('default_branch')
    require(default == 'main', 'unexpected source release branch')
    branch = gitlab('GET', f'{root}/repository/branches/main')
    require(isinstance(branch, dict) and branch.get('name') == default
            and branch.get('protected') is True, 'source release branch is not protected')
    job = gitlab('GET', f'{root}/jobs/{release_job_id}')
    require(isinstance(job, dict) and job.get('id') == release_job_id
            and job.get('name') == 'release' and job.get('ref') == default
            and job.get('tag') is False and job.get('allow_failure') is False,
            'source release job is not the required protected verifier')
    if job.get('status') == 'running':
        raise SourceReleaseRunning('waiting for the source release job to finish')
    require(job.get('status') == 'success', 'source release job has not passed')
    pipeline = job.get('pipeline')
    commit = job.get('commit')
    require(isinstance(pipeline, dict) and pipeline.get('project_id') == candidate.project
            and pipeline.get('ref') == default and identifier(pipeline.get('id'))
            and isinstance(pipeline.get('sha'), str) and SOURCE.fullmatch(pipeline['sha'])
            and isinstance(commit, dict) and commit.get('id') == pipeline['sha'],
            'source release pipeline does not match the release job')
    pipe = gitlab('GET', f"{root}/pipelines/{pipeline['id']}")
    require(isinstance(pipe, dict) and pipe.get('id') == pipeline['id']
            and pipe.get('project_id') == candidate.project and pipe.get('sha') == pipeline['sha']
            and pipe.get('ref') == default and pipe.get('tag') is False
            and pipe.get('source') in ('api', 'pipeline', 'push', 'schedule', 'web'),
            'source release pipeline did not run on protected main')
    ledger = gitlab('GET', f'{root}/jobs/{release_job_id}/artifacts/release-out/released.json')
    require(isinstance(ledger, dict) and isinstance(ledger.get('released'), list),
            'missing source release record')
    matches = [entry for entry in ledger['released'] if isinstance(entry, dict)
               and entry.get('tag') == candidate.tag]
    require(len(matches) == 1 and matches[0].get('sha') == candidate.source
            and matches[0].get('version') == candidate.tag[1:], 'tag is not in the source release record')
    decision = matches[0].get('qualification')
    require(isinstance(decision, dict) and decision.get('qualified') is True
            and decision.get('schema') == FLEET_DECISION_SCHEMA
            and decision.get('project_id') == candidate.project
            and decision.get('sha') == candidate.source
            and isinstance(decision.get('qualified_sha'), str) and SOURCE.fullmatch(decision['qualified_sha'])
            and identifier(decision.get('job_id')) and identifier(decision.get('pipeline_id'))
            and ((decision.get('rule') == 'exact' and decision['qualified_sha'] == candidate.source)
                 or (decision.get('rule') == 'release-only-parent'
                     and decision['qualified_sha'] != candidate.source)),
            'source release record lacks a matching fleet decision')
    return decision



def main(argv=None, environ=os.environ):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--recipient-file', required=True, type=Path)
    args = parser.parse_args(argv)
    try:
        with args.recipient_file.open('rb') as stream:
            recipient = stream.read(1962).decode('ascii').strip()
        source_job = env_number(environ, 'DESKTOP_GITHUB_SOURCE_RELEASE_JOB_ID')
        token = environ.get('DESKTOP_GITLAB_ADMISSION_READ_TOKEN')
        headers = {'PRIVATE-TOKEN': token} if token else {}
        read = api_client('https://gitlab.com/api/v4', headers)
        receipt = issue_from_protected_job(environ, recipient, source_job, read, limit=10)
        with open('desktop-release-admission.json', 'x', encoding='utf-8') as output:
            output.write(json.dumps(receipt, sort_keys=True) + '\n')
    except (Refused, OSError, UnicodeError):
        print('Desktop release admission refused; check the protected job, proof and recipient.', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
