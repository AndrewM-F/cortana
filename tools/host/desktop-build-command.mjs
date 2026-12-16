import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostSync, runHostCli, runHostOperation } from './operation-effect.mjs'

/** @param {readonly string[]} command @param {{cwd: string, env: Readonly<Record<string, string | undefined>>}} options @param {AbortSignal} [signal] */
export function runDesktopBuildCommand(command, options, signal) {
  const program = Effect.gen(function* () {
    const result = yield* runCiProcessEffect({
      command: command[0],
      args: command.slice(1),
      cwd: options.cwd,
      env: options.env,
      inheritStdio: true,
      timeoutMs: Infinity,
    })
    return yield* hostSync(() => {
      if (result.error) throw result.error
      return result.code ?? 1
    })
  })
  return runHostOperation(program, { signal })
}

/** @param {(signal: AbortSignal) => Promise<void>} main */
export const runDesktopBuildCli = (main) => runHostCli(main)
