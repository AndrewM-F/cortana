import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { Effect } from 'effect'
import { previewEffect } from './hosted-preview-smoke.ts'

const sha = 'a'.repeat(40)
const repository = 'AndrewM-F/cortana'

async function checkMac(detach: (args: string[]) => number, launch = async () => {}) {
  const temp = mkdtempSync(join(tmpdir(), 'hosted-preview-'))
  const calls: string[][] = []
  const runProcess = (({ command, args }: { command: string; args: string[] }) =>
    Effect.sync(() => {
      calls.push([command.split('/').at(-1) as string, ...args])
      if (args[0] === 'attach') mkdirSync(join(args[4], 'Cortana.app'), { recursive: true })
      return { code: args[0] === 'detach' ? detach(args) : 0, timedOut: false }
    })) as never
  try {
    await Effect.runPromise(
      previewEffect({
        platform: 'darwin',
        host: { platform: 'darwin', arch: 'arm64' },
        env: {
          GITHUB_ACTIONS: 'true',
          GITHUB_EVENT_NAME: 'workflow_dispatch',
          GITHUB_REPOSITORY: repository,
          GITHUB_REF: 'refs/tags/v1.2.3',
          GITHUB_WORKFLOW_REF: `${repository}/.github/workflows/desktop-release.yml@refs/tags/v1.2.3`,
          GITHUB_SHA: sha,
          GITHUB_RUN_ID: '1',
          GITHUB_RUN_ATTEMPT: '1',
          DESKTOP_RELEASE_TAG: 'v1.2.3',
          DESKTOP_SOURCE_SHA: sha,
          DESKTOP_PLATFORM: 'macos-arm64',
          DESKTOP_GITLAB_PIPELINE_ID: '1',
          RUNNER_TEMP: temp,
        },
        runProcess,
        launch: async () => {},
        launchMac: launch,
      })
    )
  } finally {
    rmSync(temp, { recursive: true, force: true })
  }
  return calls.filter((call) => call[1] === 'detach').map((call) => call.slice(1, -1))
}

test('a disk image macOS still holds after the checks is detached by force', async () => {
  assert.deepEqual(await checkMac((args) => (args.includes('-force') ? 0 : 1)), [
    ['detach'],
    ['detach', '-force'],
  ])
  assert.deepEqual(await checkMac(() => 0), [['detach']])
})

test('an image that cannot be detached, or an app that does not start, still fails', async () => {
  await assert.rejects(checkMac(() => 1))
  await assert.rejects(
    checkMac(
      () => 0,
      async () => {
        throw new Error('no window')
      }
    )
  )
})
