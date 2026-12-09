import { spawn } from 'node:child_process'
import { delimiter, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Effect } from 'effect'

const root = fileURLToPath(new URL('../..', import.meta.url))

/** @typedef {{ label: string, code: number, output: string, seconds: number }} StepResult */
/** @typedef {[string, string[]]} Step */

/** @param {string} command @param {string[]} args */
function run(command, args) {
  return /** @type {Effect.Effect<StepResult>} */ (
    Effect.callback((resume) => {
      const startedAt = performance.now()
      const env = {
        ...process.env,
        PATH: `${resolve(root, 'node_modules/.bin')}${delimiter}${process.env.PATH ?? ''}`,
      }
      // On Windows package-manager shims are .cmd files. Invoke the package
      // entrypoints directly so no command shell interprets the arguments.
      /** @type {Record<string, string>} */
      const entrypoints = {
        oxlint: 'node_modules/oxlint/bin/oxlint',
        knip: 'node_modules/knip/bin/knip.js',
      }
      const entrypoint = process.platform === 'win32' ? entrypoints[command] : undefined
      const executable = entrypoint ? process.execPath : command
      const argv = entrypoint ? [resolve(root, entrypoint), ...args] : args
      const child = spawn(executable, argv, {
        cwd: root,
        env,
        stdio: ['ignore', 'pipe', 'pipe'],
      })
      let output = ''
      child.stdout.on('data', (chunk) => (output += chunk))
      child.stderr.on('data', (chunk) => (output += chunk))
      /** @param {number} code @param {Error | undefined} error */
      const finish = (code, error) =>
        resume(
          Effect.succeed({
            label: [command, ...args].join(' '),
            code,
            output: error ? `${output}${error.message}\n` : output,
            seconds: (performance.now() - startedAt) / 1000,
          })
        )
      child.on('error', (error) => finish(1, error))
      child.on('close', (code, signal) => finish(code ?? (signal ? 1 : 0), undefined))
      return Effect.sync(() => {
        child.kill()
      })
    })
  )
}

/** @param {Step[]} steps */
function chain(steps) {
  return Effect.gen(function* () {
    /** @type {StepResult[]} */
    const results = []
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
      chain([['bun', ['scripts/checks/check-web-ui-contract.mjs']]]),
      chain([['bun', ['scripts/checks/check-privacy.mjs']]]),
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

export const runLint = () => Effect.runPromise(lintEffect)
