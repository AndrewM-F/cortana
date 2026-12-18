import { delimiter, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.ts'
import { runHostOperation } from './operation-effect.ts'

const root = fileURLToPath(new URL('../..', import.meta.url))

type StepResult = { label: string; code: number; output: string; seconds: number }
type Step = [string, string[]]

function run(command: string, args: string[]) {
  return Effect.gen(function* () {
    const startedAt = performance.now()
    const env = {
      ...process.env,
      PATH: `${resolve(root, 'node_modules/.bin')}${delimiter}${process.env.PATH ?? ''}`,
    }
    // On Windows package-manager shims are .cmd files. Invoke the package
    // entrypoints directly so no command shell interprets the arguments.
    const entrypoints: Record<string, string> = {
      oxlint: 'node_modules/oxlint/bin/oxlint',
      knip: 'node_modules/knip/bin/knip.js',
    }
    const entrypoint = process.platform === 'win32' ? entrypoints[command] : undefined
    const executable = entrypoint ? process.execPath : command
    const argv = entrypoint ? [resolve(root, entrypoint), ...args] : args
    let output = ''
    const result = yield* runCiProcessEffect({
      command: executable,
      args: argv,
      cwd: root,
      env,
      timeoutMs: Infinity,
      onChunk: (_stream, chunk) => {
        output += chunk.toString()
      },
    })
    return {
      label: [command, ...args].join(' '),
      code: result.error ? 1 : (result.code ?? 1),
      output: result.error ? `${output}${result.error.message}\n` : output,
      seconds: (performance.now() - startedAt) / 1000,
    }
  })
}

function chain(steps: Step[]) {
  return Effect.gen(function* () {
    const results: StepResult[] = []
    for (const [command, args] of steps) {
      const result = yield* run(command, args)
      results.push(result)
      if (result.code !== 0) break
    }
    return results
  })
}

const lintEffect = Effect.gen(function* () {
  const groups = yield* Effect.all(
    [
      chain([
        ['bun', ['apps/web/tooling/generate-ui-tailwind-sources.ts']],
        ['oxlint', ['--deny-warnings']],
      ]),
      chain([['bun', ['scripts/checks/check-web-ui-contract.ts']]]),
      chain([['bun', ['scripts/checks/check-privacy.ts']]]),
      chain([['knip', []]]),
    ],
    { concurrency: 'unbounded' }
  )
  return yield* Effect.sync(() => {
    const results = groups.flat()
    for (const result of results) {
      console.log(`$ ${result.label} (${result.seconds.toFixed(2)}s)`)
      if (result.output)
        process.stdout.write(result.output.endsWith('\n') ? result.output : `${result.output}\n`)
    }
    const failed = results.find((result) => result.code !== 0)
    if (!failed) return 0
    console.error(
      `lint failed: ${results
        .filter((result) => result.code !== 0)
        .map((result) => result.label)
        .join(', ')}`
    )
    return failed.code || 1
  })
})

export const runLint = (options?: { signal?: AbortSignal }) => runHostOperation(lintEffect, options)
