import { mkdir, readdir } from 'node:fs/promises'
import { Effect } from 'effect'
import {
  HostOperationFailure,
  hostIo,
  hostNative,
  hostSync,
  runHostOperation,
} from './operation-effect.mjs'
import { resolveMaxParallelEffect } from './test-parallelism.mjs'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { buildTestGroups, runScheduledGroupsEffect } from './test-groups.mjs'
import { describeTestGroup, runTestGroupEffect } from './test-group-runner.mjs'
import { reportsPresentEffect } from './junit-report-check.mjs'

const repositoryRoot = resolve(dirname(fileURLToPath(import.meta.url)), '../..')
/** @typedef {{root?: string, env?: NodeJS.ProcessEnv, signal?: AbortSignal, spawnProcess?: typeof import('node:child_process').spawn}} JsOptions */
/** @param {JsOptions} [options] */
function runJsTestsEffect({ root = repositoryRoot, env = process.env, spawnProcess } = {}) {
  return Effect.gen(function* () {
    const testRoots = [
      'apps/web/src',
      'apps/web/tooling',
      'apps/desktop-electrobun/tests',
      'scripts',
      'tools/host',
    ]
    const testSuffixes = ['.test.ts', '.test.tsx', '.test.mjs']
    const streamTestProgress = env.CI === 'true'

    /** @param {string} directory @returns {Effect.Effect<string[], import('./operation-effect.mjs').HostOperationFailure>} */
    function collectTests(directory) {
      return Effect.gen(function* () {
        const entries = yield* hostIo(() => readdir(join(root, directory), { withFileTypes: true }))
        /** @type {string[]} */
        const files = []
        for (const entry of entries) {
          if (['node_modules', 'dist', 'target'].includes(entry.name)) continue
          const path = join(directory, entry.name)
          if (entry.isDirectory()) files.push(...(yield* collectTests(path)))
          else if (testSuffixes.some((suffix) => entry.name.endsWith(suffix))) files.push(path)
        }
        return files
      })
    }
    const tests = (yield* Effect.forEach(testRoots, collectTests)).flat().toSorted()

    if (tests.length === 0) {
      console.error('No JavaScript test files were found.')
      return 1
    }

    // Bun's module mocks are process-global. These suites replace the shared API
    // bridge and must not share a worker with another replacement. The remaining
    // pure/component tests can stay grouped to avoid paying process-startup cost
    // for every small unit file.
    const bun = env.BUN_BIN || (process.versions.bun ? process.execPath : 'bun')
    const bunArgs = [
      'test',
      // Solid apps must resolve the browser build of solid-js and @solidjs/web,
      // not the server build Bun picks by default in a non-browser environment.
      // Shared UI consumers resolve the installed package exports; the browser
      // condition also keeps their Solid and ui-sdk dependencies on the DOM build.
      '--conditions=browser',
      '--isolate',
      '--parallel=1',
      '--max-concurrency=1',
      '--timeout=20000',
      ...(!streamTestProgress ? ['--reporter', 'dots'] : []),
    ]
    const isolatedNames = new Set([
      'api.desktop.test.ts',
      'App.desktop.services.test.tsx',
      'App.desktop.settings.test.tsx',
      'App.desktop.shell.test.tsx',
      'App.desktop.sources.test.tsx',
      'App.desktop.updates.test.tsx',
      'App.test.tsx',
      'App.utility.graph.test.tsx',
      'App.utility.navigation.test.tsx',
      'App.utility.views.test.tsx',
      'BuzzCommunities.test.tsx',
      'DiscordChannels.test.tsx',
      'DiscordServers.test.tsx',
      'ProviderModels.test.tsx',
      'SlackWorkspaces.test.tsx',
      'SettingsView.demo.test.tsx',
      'SourceInitialSync.test.tsx',
      'sourceJobs.test.ts',
      'Workspace.sourceLink.test.tsx',
      'prepare-desktop-resources.test.mjs',
    ])
    const exclusiveNames = new Set([
      'App.desktop.services.test.tsx',
      'App.desktop.settings.test.tsx',
      'App.desktop.shell.test.tsx',
      'App.desktop.sources.test.tsx',
      'App.desktop.updates.test.tsx',
      'App.utility.graph.test.tsx',
      'App.utility.navigation.test.tsx',
      'App.utility.views.test.tsx',
      'SourceInitialSync.test.tsx',
      'sourceJobs.test.ts',
      'prepare-desktop-resources.test.mjs',
    ])
    // The shared group's web component suites run in this many groups beside its
    // scripts/tooling group; JS_WEB_TEST_CHUNKS overrides it (1 keeps one group).
    const webChunks = Number(env.JS_WEB_TEST_CHUNKS ?? 2)
    if (!Number.isInteger(webChunks) || webChunks < 1) {
      console.error('JS_WEB_TEST_CHUNKS must be a positive integer')
      return 2
    }
    const groups = yield* hostSync(() => buildTestGroups(tests, isolatedNames, webChunks))
    const maxParallel = yield* resolveMaxParallelEffect(groups.length, env).pipe(
      Effect.mapError((error) => new HostOperationFailure(error))
    )

    // Local group output is buffered until Bun exits. In CI, use Bun's named
    // console reporter and stream output so a stalled group leaves its last
    // completed test or import boundary in the Actions log. The per-group ceiling
    // still bounds transform/import stalls outside `--timeout`. Five minutes is
    // far above a healthy group wall; the whole JS lane normally settles in under
    // 150 seconds.
    // The shared non-isolated group holds ~44 files and settled in ~250s on CI
    // runners before brushing the old ceiling (three "exceeded 300s" lane kills on
    // 2026-10-05/06/07, each green on rerun; real work near the wall, not a
    // wedge). 420s restores headroom; JS_GROUP_TIMEOUT_MS still overrides.
    const groupTimeoutMs = Number(env.JS_GROUP_TIMEOUT_MS ?? 420_000)
    if (!Number.isFinite(groupTimeoutMs) || groupTimeoutMs <= 0) {
      console.error('JS_GROUP_TIMEOUT_MS must be positive')
      return 2
    }

    // Bun spawns its own worker processes, and a signal to the direct child does
    // not reach them; the orphan keeps the output pipe open and `close` never
    // fires, which is exactly how a timeout fails to fail. Spawn each group as
    // its own process-group leader so signals reach the whole tree.
    // A fleet qualification run reads one JUnit file per group. Each group is its own Bun process, so
    // each needs its own file; Bun writes test files relative to the repository root, which is where
    // the groups run.
    const junitDirectory = env.CORTANA_JUNIT_DIR
    if (junitDirectory) yield* hostNative(() => mkdir(junitDirectory, { recursive: true }))
    /** @param {number} index */
    const junitReport = (index) => join(junitDirectory ?? '', `unit-js-${index + 1}.xml`)
    /** @param {number} index */
    const junitArgs = (index) =>
      junitDirectory ? ['--reporter=junit', `--reporter-outfile=${junitReport(index)}`] : []

    /** @param {string[]} group */
    function runGroup(group) {
      return Effect.gen(function* () {
        const labels = group.map((test) => relative(root, join(root, test)))
        if (streamTestProgress) console.log(`[js-test] starting ${describeTestGroup(labels)}`)
        return yield* runTestGroupEffect({
          labels,
          command: bun,
          args: [...bunArgs, ...junitArgs(groups.indexOf(group)), ...group],
          cwd: root,
          env,
          timeoutMs: groupTimeoutMs,
          ci: streamTestProgress,
          spawnProcess,
          onTimeout: (message) => console.error(message),
        })
      })
    }

    const results = yield* runScheduledGroupsEffect(groups, maxParallel, exclusiveNames, runGroup)

    for (const result of results) {
      const timeoutMark = result.timedOut ? ' — TIMED OUT, partial output follows' : ''
      console.log(
        `\n▶ ${describeTestGroup(result.labels)} (${(result.durationMs / 1000).toFixed(2)}s)${timeoutMark}`
      )
      if (result.output && !streamTestProgress) process.stdout.write(result.output)
      if (result.code !== 0) {
        console.error(`JavaScript test group failed: ${describeTestGroup(result.labels)}`)
      }
    }

    const failed = results.filter((result) => result.code !== 0)
    if (failed.length > 0) return failed[0].code || 1
    // Bun exits 0 when it cannot write a report, so a group without one has not shown its result.
    if (
      junitDirectory &&
      !(yield* reportsPresentEffect(
        'js',
        groups.map((_group, index) => junitReport(index))
      ))
    ) {
      return 1
    }

    console.log(
      `\nPassed ${tests.length} JavaScript test files in ${maxParallel} parallel group(s); API-mock suites ran in isolated processes.`
    )

    return 0
  }).pipe(Effect.scoped)
}
/** @param {JsOptions} [options] */
export const runJsTests = (options = {}) =>
  runHostOperation(runJsTestsEffect(options), { signal: options.signal })
