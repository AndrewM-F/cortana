import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostSync, runHostOperation } from './operation-effect.mjs'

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
    const result = yield* runCiProcessEffect({
      command: command[0],
      args: command.slice(1),
      env: process.env,
      timeoutMs: Infinity,
      inheritStdio: true,
    })
    if (result.error)
      return yield* hostSync(() => {
        throw result.error
      })
    return result.code ?? 1
  })
}

/** @param {string[]} args @param {{signal?: AbortSignal}} [options] */
export function runWithDefaults(args, options) {
  return runHostOperation(runWithDefaultsEffect(args), options)
}
