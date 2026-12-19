import { runtimeExecutable } from '@adea-ai/app-framework/toolchain-identity'
import { Effect } from 'effect'
import { isAbsolute } from 'node:path'
import { runCiProcessEffect } from './ci-process.ts'
import { hostSync, runHostOperation } from './operation-effect.ts'

function orchCommandEffect(args: string[]) {
  return Effect.gen(function* () {
    const [expected, ...command] = args
    if (!expected || expected === 'unidentified' || command.length === 0) {
      yield* Effect.sync(() =>
        console.error('orch-command: identified toolchain and Bun arguments are required')
      )
      return 2
    }
    yield* Effect.sync(() => {
      process.env.ORCH_TOOLCHAIN = expected
      delete process.env.FORCE_COLOR
    })
    const executable = yield* hostSync(() => {
      const resolved = runtimeExecutable('bun')
      // A bare command name would let Windows search CWD before PATH when spawned.
      if (!isAbsolute(resolved))
        throw new Error(`\`bun\` resolved to a non-absolute path: ${resolved}`)
      return resolved
    }).pipe(
      Effect.catch((failure) =>
        Effect.sync(() => {
          console.error(
            `orch-command: ${failure.original instanceof Error ? failure.original.message : String(failure.original)}`
          )
          return undefined
        })
      )
    )
    if (!executable) return 1
    const result = yield* runCiProcessEffect({
      command: executable,
      args: command,
      timeoutMs: Infinity,
      inheritStdio: true,
    })
    if (result.error)
      yield* Effect.sync(() => console.error(`orch-command: ${result.error?.message}`))
    return result.code ?? 1
  })
}

export function runOrchCommand(args: string[], options?: { signal?: AbortSignal }) {
  return runHostOperation(orchCommandEffect(args), options)
}
