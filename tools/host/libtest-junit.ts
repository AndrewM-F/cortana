import { readHostText } from './operation-effect.ts'
import { writeFile } from 'node:fs/promises'
import { Effect } from 'effect'
import { hostNative, hostSync, runHostOperation } from './operation-effect.ts'

function libtestJunitEffect<Suites extends readonly { cases: readonly unknown[] }[]>(
  [logPath, metadataPath, reportPath, root = process.cwd()]: string[],
  parse: (text: string, metadata: unknown, root: string) => Suites,
  render: (suites: Suites) => string
) {
  if (!logPath || !metadataPath || !reportPath) {
    return Effect.sync(() => {
      console.error(
        'usage: libtest-junit.ts CARGO_TEST_LOG CARGO_METADATA_JSON REPORT_XML [REPOSITORY_ROOT]'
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

export function runLibtestJunit<Suites extends readonly { cases: readonly unknown[] }[]>(
  args: string[],
  parse: (text: string, metadata: unknown, root: string) => Suites,
  render: (suites: Suites) => string,
  options?: { signal?: AbortSignal }
) {
  return runHostOperation(libtestJunitEffect(args, parse, render), options)
}
