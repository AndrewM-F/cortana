// Runs the independent `test:unit` lanes concurrently. The previous npm script
// chained them serially, so wall time was the sum of every lane; the lanes share
// no state, so running them together makes wall time the slowest lane.
// The bundle-budget check already runs inside `apps/web`'s build script, so the
// web lane covers the trailing budget gate from the old serial chain.
import { Effect } from 'effect'
import { runHostOperation } from './operation-effect.mjs'
import { runCiProcessEffect } from './ci-process.mjs'
import { reportsPresentEffect } from './junit-report-check.mjs'
import { replayBufferedOutput, runUnitLaneEffect } from './unit-lane-runner.mjs'

/** @typedef {{root?: string | URL, env?: NodeJS.ProcessEnv, filter?: string, signal?: AbortSignal, spawnProcess?: typeof import('node:child_process').spawn}} UnitOptions */
/** @param {UnitOptions} [options] */
function runUnitLanesEffect({
  root = new URL('../..', import.meta.url),
  env = process.env,
  filter,
  spawnProcess,
} = {}) {
  return Effect.gen(function* () {
    // Prefer nextest's process-per-test runner when it is installed: each eval
    // case is an independent `cortana` CLI invocation, so they parallelize safely.
    // CI installs it when `rust_nextest` is enabled in .github/code-foundry.yml.
    // Probed only when the eval lane runs (CI skips it, see UNIT_LANE_SKIP).
    const hasNextest = runCiProcessEffect({
      command: 'cargo',
      args: ['nextest', '--version'],
      cwd: root,
      env,
      timeoutMs: 10_000,
      spawnProcess,
    }).pipe(Effect.map((result) => result.code === 0 && !result.error && !result.timedOut))

    const pytestReport = `${env.CORTANA_JUNIT_DIR}/unit-pytest.xml`

    /** @type {[string, string[] | Effect.Effect<string[], import('./operation-effect.mjs').HostOperationFailure>][]} */
    const lanes = [
      ['js', ['bun', 'scripts/ci/run-js-tests.mjs']],
      // Fails fast when Cargo.lock member versions drift from the manifests,
      // release branches would otherwise hit this only in a later --locked build.
      // `cargo fetch --locked` first fills a cold registry (CI containers start with an
      // empty one), so the --offline check tests the lockfile, not the cache.
      [
        'lockfile',
        [
          'sh',
          '-c',
          'cargo fetch --locked --quiet && cargo metadata --format-version 1 --locked --offline >/dev/null',
        ],
      ],
      [
        'pytest',
        [
          'uv',
          'run',
          'pytest',
          '-m',
          'not integration and not smoke',
          // A fleet qualification run reads the JUnit file. xunit1 is the family that records each
          // test's file, which the report needs to name a skipped test.
          ...(env.CORTANA_JUNIT_DIR
            ? [`--junitxml=${pytestReport}`, '-o', 'junit_family=xunit1']
            : []),
        ],
      ],
      ['release', ['uv', 'run', 'python', 'scripts/release/check-release-consistency.py']],
      [
        'eval',
        hasNextest.pipe(
          Effect.map((available) =>
            available
              ? ['cargo', 'nextest', 'run', '--test', 'evaluation', '--no-capture']
              : ['cargo', 'test', '--test', 'evaluation', '--', '--nocapture']
          )
        ),
      ],
      ['web', ['bun', 'run', '--cwd', 'apps/web', 'build']],
    ]

    // CI sets UNIT_LANE_SKIP to the lanes another job already runs (eval: rust-test; web: build).
    const skip = new Set((env.UNIT_LANE_SKIP ?? '').split(/[\s,]+/).filter(Boolean))
    const selected = (filter ? lanes.filter(([name]) => name === filter) : lanes).filter(
      ([name]) => name === filter || !skip.has(name)
    )
    for (const name of skip)
      if (!filter) console.log(`[unit-lane] ${name}: skipped (UNIT_LANE_SKIP)`)
    if (selected.length === 0) {
      console.error(
        `Unknown unit lane: ${filter}. Expected one of ${lanes.map(([n]) => n).join(', ')}`
      )
      return 1
    }

    // Lane output used to be buffered until the lane closed, so a wedged lane ran
    // silently until the job's 30-minute ceiling. The per-lane ceiling below turns
    // that into a fast failure that names the lane; bun's per-test timeout does
    // not bound the transform/import phase where the observed hangs live. Ten
    // minutes is ~3.5x the slowest healthy lane (eval).
    const laneTimeoutMs = Number(env.UNIT_LANE_TIMEOUT_MS ?? 600_000)
    if (!Number.isFinite(laneTimeoutMs) || laneTimeoutMs <= 0) {
      console.error('UNIT_LANE_TIMEOUT_MS must be positive')
      return 1
    }

    const results = yield* Effect.forEach(
      selected,
      ([name, lane]) =>
        Effect.gen(function* () {
          const [command, ...args] = Array.isArray(lane) ? lane : yield* lane
          console.log(`[unit-lane] ${name}: ${command} ${args.join(' ')}`)
          return yield* runUnitLaneEffect({
            name,
            command,
            args,
            cwd: root,
            env,
            timeoutMs: laneTimeoutMs,
            ci: env.CI === 'true',
            spawnProcess,
            onTimeout: (message) => console.error(message),
          })
        }),
      { concurrency: 'unbounded' }
    )

    for (const result of results) {
      const timeoutMark = result.timedOut
        ? result.streamed
          ? ' — TIMED OUT; partial output was streamed above'
          : ' — TIMED OUT, partial output follows'
        : ''
      console.log(
        `\n=== ${result.name} (${((result.durationMs ?? 0) / 1000).toFixed(2)}s) ===${timeoutMark}`
      )
      // CI output already reached its original stream. Keep the captured copy on
      // the result for diagnosis without replaying it.
      replayBufferedOutput(result)
    }

    const failed = results.filter((result) => result.code !== 0)
    if (failed.length > 0) {
      console.error(`\nUnit lanes failed: ${failed.map((result) => result.name).join(', ')}`)
      return failed[0].code || 1
    }
    // pytest exits 0 when it cannot write its report; the JS lane checks its own (run-js-tests.mjs).
    if (
      env.CORTANA_JUNIT_DIR &&
      selected.some(([name]) => name === 'pytest') &&
      !(yield* reportsPresentEffect('pytest', [pytestReport]))
    ) {
      return 1
    }
    console.log(`\nAll ${results.length} unit lanes passed.`)

    return 0
  }).pipe(Effect.scoped)
}
/** @param {UnitOptions} [options] */
export const runUnitLanes = (options = {}) =>
  runHostOperation(runUnitLanesEffect(options), { signal: options.signal })
