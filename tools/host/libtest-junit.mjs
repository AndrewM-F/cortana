import { readHostText } from './operation-effect.mjs'
import { writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { hostNative, hostSync, runHostOperation } from './operation-effect.mjs'

/**
 * @template {{cases: unknown[]}[]} Suites
 * @param {string[]} args
 * @param {(text: string, metadata: any, root: string) => Suites} parse
 * @param {(suites: Suites) => string} render
 */
function libtestJunitEffect(
  [logPath, metadataPath, reportPath, root = process.cwd()],
  parse,
  render
) {
  if (!logPath || !metadataPath || !reportPath) {
    return Effect.sync(() => {
      console.error(
        'usage: libtest-junit.mjs CARGO_TEST_LOG CARGO_METADATA_JSON REPORT_XML [REPOSITORY_ROOT]'
      )
      return 2
    })
  }
  return Effect.gen(function* () {
    const log = yield* hostNative((signal) => readHostText(logPath, signal))
    const metadata = yield* hostNative((signal) => readHostText(metadataPath, signal))
    const suites = yield* hostSync(() => parse(log, JSON.parse(metadata), root))
    const report = yield* hostSync(() => {
      if (suites.length === 0) throw new Error('the log holds no test binary')
      return render(suites)
    })
    // Once a report write starts, wait for it to finish before honoring interruption.
    yield* hostNative(() => writeFile(reportPath, report)).pipe(Effect.uninterruptible)
    yield* hostSync(() => {
      const cases = suites.reduce((sum, suite) => sum + suite.cases.length, 0)
      console.log(`libtest-junit: ${suites.length} test binaries, ${cases} tests -> ${reportPath}`)
    })
    return 0
  }).pipe(
    Effect.catch((error) =>
      Effect.sync(() => {
        const original = error.original
        console.error(
          `libtest-junit: ${original instanceof Error ? original.message : String(original)}`
        )
        return 1
      })
    )
  )
}

/**
 * @template {{cases: unknown[]}[]} Suites
 * @param {string[]} args
 * @param {(text: string, metadata: any, root: string) => Suites} parse
 * @param {(suites: Suites) => string} render
 * @param {{signal?: AbortSignal}} [options]
 */
export function runLibtestJunit(args, parse, render, options) {
  return runHostOperation(libtestJunitEffect(args, parse, render), options)
}
