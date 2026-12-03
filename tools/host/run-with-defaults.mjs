import { Cause, Effect, Exit, Result } from 'effect'

/** @param {string[]} argv */
function runWithDefaultsEffect(argv) {
  return Effect.gen(function* () {
    const sep = argv.indexOf('--')
    if (sep === -1) {
      yield* Effect.sync(() =>
        console.error(
          'usage: run-with-defaults.mjs VAR=default [VAR=default ...] -- command [args...]'
        )
      )
      return 2
    }

    for (const spec of argv.slice(0, sep)) {
      const eq = spec.indexOf('=')
      if (eq === -1) {
        yield* Effect.sync(() => console.error(`expected VAR=default, got ${spec}`))
        return 2
      }
      const key = spec.slice(0, eq)
      const fallback = spec.slice(eq + 1)
      yield* Effect.sync(() => {
        if (!process.env[key]) process.env[key] = fallback
      })
    }

    const command = argv
      .slice(sep + 1)
      .map((arg) => arg.replace(/\{([A-Z_][A-Z0-9_]*)\}/g, (_, key) => process.env[key] ?? ''))
    const child = yield* Effect.sync(() =>
      Bun.spawnSync(command, { stdio: ['inherit', 'inherit', 'inherit'], env: process.env })
    )
    return child.exitCode ?? 1
  })
}

/** @param {string[]} args */
export function runWithDefaults(args) {
  const exit = Effect.runSyncExit(runWithDefaultsEffect(args))
  if (Exit.isSuccess(exit)) return exit.value
  const defect = Cause.findDefect(exit.cause)
  if (Result.isSuccess(defect)) throw defect.success
  throw new Error('run-with-defaults: interrupted')
}
