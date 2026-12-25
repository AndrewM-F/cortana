import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.ts'
import { hostNative, hostSync, runHostOperation } from './operation-effect.ts'

type Options = {
  script: string
  cwd: string
  appRoot: string
  archive: string
  appName: string
  target: 'macos-arm64' | 'macos-x64' | 'linux-x64' | 'linux-arm64' | 'windows-x64'
  signal?: AbortSignal
}
export function verifyVoiceArchive(options: Options) {
  const program = Effect.scoped(
    Effect.gen(function* () {
      const scratch = yield* Effect.acquireRelease(
        hostNative(() => mkdtemp(join(tmpdir(), 'cortana-voice-gate-'))),
        (path) => Effect.promise(() => rm(path, { recursive: true, force: true }))
      )
      const result = yield* runCiProcessEffect({
        command: process.execPath,
        args: [
          options.script,
          JSON.stringify({
            appRoot: options.appRoot,
            archive: options.archive,
            appName: options.appName,
            target: options.target,
          }),
        ],
        cwd: options.cwd,
        env: { ...process.env, TMPDIR: scratch, TMP: scratch, TEMP: scratch },
        inheritStdio: true,
        timeoutMs: Infinity,
      })
      yield* hostSync(() => {
        if (result.error) throw result.error
        if (result.code !== 0) throw new Error('Voice archive verification failed')
      })
    })
  )
  return runHostOperation(program, { signal: options.signal })
}
