#!/usr/bin/env node

import { mkdirSync, readdirSync } from 'node:fs'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { buildTestGroups, resolveMaxParallel, runScheduledGroups } from './js-test-groups.mjs'
import { describeTestGroup, runTestGroup } from './js-test-group-runner.mjs'
import { reportsPresent } from '../checks/junit-report-check.mjs'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..')
const testRoots = ['apps/web/src', 'apps/web/tooling', 'apps/desktop-electrobun/tests', 'scripts']
const testSuffixes = ['.test.ts', '.test.tsx', '.test.mjs']
const streamTestProgress = process.env.CI === 'true'

function collectTests(directory) {
  const entries = readdirSync(join(root, directory), { withFileTypes: true })
  const files = []
  for (const entry of entries) {
    if (entry.name === 'node_modules' || entry.name === 'dist' || entry.name === 'target') {
      continue
    }
    const path = join(directory, entry.name)
    if (entry.isDirectory()) {
      files.push(...collectTests(path))
      continue
    }
    if (testSuffixes.some((suffix) => entry.name.endsWith(suffix))) {
      files.push(path)
    }
  }
  return files
}

const tests = testRoots.flatMap(collectTests).toSorted()
if (tests.length === 0) {
  console.error('No JavaScript test files were found.')
  process.exit(1)
}

// Bun's module mocks are process-global. These suites replace the shared API
// bridge and must not share a worker with another replacement. The remaining
// pure/component tests can stay grouped to avoid paying process-startup cost
// for every small unit file.
const bun = process.env.BUN_BIN || (process.versions.bun ? process.execPath : 'bun')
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
const webChunks = Number(process.env.JS_WEB_TEST_CHUNKS ?? 2)
if (!Number.isInteger(webChunks) || webChunks < 1) {
  console.error('JS_WEB_TEST_CHUNKS must be a positive integer')
  process.exit(2)
}
const groups = buildTestGroups(tests, isolatedNames, webChunks)
const maxParallel = resolveMaxParallel(groups.length)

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
const groupTimeoutMs = Number(process.env.JS_GROUP_TIMEOUT_MS ?? 420_000)

// Bun spawns its own worker processes, and a signal to the direct child does
// not reach them; the orphan keeps the output pipe open and `close` never
// fires, which is exactly how a timeout fails to fail. Spawn each group as
// its own process-group leader so signals reach the whole tree.
// A fleet qualification run reads one JUnit file per group. Each group is its own Bun process, so
// each needs its own file; Bun writes test files relative to the repository root, which is where
// the groups run.
const junitDirectory = process.env.CORTANA_JUNIT_DIR
if (junitDirectory) mkdirSync(junitDirectory, { recursive: true })
const junitReport = (index) => join(junitDirectory, `unit-js-${index + 1}.xml`)
const junitArgs = (index) =>
  junitDirectory ? ['--reporter=junit', `--reporter-outfile=${junitReport(index)}`] : []

function runGroup(group) {
  const labels = group.map((test) => relative(root, join(root, test)))
  if (streamTestProgress) {
    console.log(`[js-test] starting ${describeTestGroup(labels)}`)
  }
  return runTestGroup({
    labels,
    command: bun,
    args: [...bunArgs, ...junitArgs(groups.indexOf(group)), ...group],
    cwd: root,
    env: process.env,
    timeoutMs: groupTimeoutMs,
    ci: streamTestProgress,
    onTimeout: (message) => console.error(message),
  })
}

const results = await runScheduledGroups(groups, maxParallel, exclusiveNames, runGroup)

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
if (failed.length > 0) process.exit(failed[0].code || 1)
// Bun exits 0 when it cannot write a report, so a group without one has not shown its result.
if (
  junitDirectory &&
  !reportsPresent(
    'js',
    groups.map((_group, index) => junitReport(index))
  )
) {
  process.exit(1)
}

console.log(
  `\nPassed ${tests.length} JavaScript test files in ${maxParallel} parallel group(s); API-mock suites ran in isolated processes.`
)
