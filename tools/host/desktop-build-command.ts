import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.ts'
import { hostSync, runHostCli, runHostOperation } from './operation-effect.ts'

export function runDesktopBuildCommand(
  command: readonly string[],
  options: { cwd: string; env: Readonly<Record<string, string | undefined>> },
  signal?: AbortSignal
) {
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

export const runDesktopBuildCli = (main: (signal: AbortSignal) => Promise<void>) => runHostCli(main)
