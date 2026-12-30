import { test, expect } from 'bun:test'
import { createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync, symlinkSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { captureContext, reportPaths } from './native-desktop-context'

const sha = 'a'.repeat(40)
const env = {
  CI_PROJECT_ID: '88668306',
  CI_JOB_NAME: 'desktop-core-test',
  CI_COMMIT_REF_NAME: 'main',
  CI_COMMIT_REF_PROTECTED: 'true',
  CI_PIPELINE_SOURCE: 'pipeline',
  CI_COMMIT_SHA: sha,
  SHADOW_EXPECTED_SHA: sha,
  CI_PIPELINE_ID: '123',
  CI_JOB_ID: '456',
  CI_RUNNER_ID: '789',
  CI_RUNNER_EXECUTABLE_ARCH: 'linux/amd64',
  CI_RUNNER_TAGS: '["linux","size-medium-plus"]',
  ADEA_RUNNER_SIZE: 'size-medium-plus',
  UNRELATED_SECRET: 'not-recorded',
}

function fixture(run: (root: string) => void) {
  const root = mkdtempSync(join(tmpdir(), 'native-context-test-'))
  try {
    mkdirSync(join(root, 'junit-reports'))
    for (const path of reportPaths) writeFileSync(join(root, path), path)
    run(root)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
}

test('captures only exact report bytes and a report-only identity', () => {
  fixture((root) => {
    const result = captureContext(root, env, sha)
    expect(result.reuse_authorized).toBe(false)
    expect(result.release_authorized).toBe(false)
    expect(result.reports).toEqual(
      reportPaths.map((path) => ({
        path,
        bytes: Buffer.byteLength(path),
        sha256: createHash('sha256').update(path).digest('hex'),
      }))
    )
    expect(JSON.stringify(result)).not.toContain('not-recorded')
    expect(result.observed.image_digest).toBeNull()
  })
})

test('refuses stale checkout, unprotected branch, invalid tags and unsafe ID', () => {
  fixture((root) => {
    expect(() => captureContext(root, env, 'b'.repeat(40))).toThrow()
    for (const change of [
      { CI_COMMIT_REF_PROTECTED: '' },
      { SHADOW_EXPECTED_SHA: 'b'.repeat(40) },
      { CI_PIPELINE_SOURCE: 'push' },
      { CI_RUNNER_TAGS: '["linux"]' },
      { CI_JOB_ID: '9999999999999999' },
    ])
      expect(() => captureContext(root, { ...env, ...change }, sha)).toThrow()
  })
})

test('refuses missing, empty and nonregular evidence', () => {
  fixture((root) => {
    const path = join(root, reportPaths[1])
    rmSync(path)
    expect(() => captureContext(root, env, sha)).toThrow()
    writeFileSync(path, '')
    expect(() => captureContext(root, env, sha)).toThrow()
    rmSync(path)
    symlinkSync(join(root, reportPaths[0]), path)
    expect(() => captureContext(root, env, sha)).toThrow()
  })
})
