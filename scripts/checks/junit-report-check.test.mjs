import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { spawn } from 'node:child_process'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { missingReports, reportsPresent } from './junit-report-check.mjs'
import { runJsTests } from '../../tools/host/run-js-tests.mjs'
import { runUnitLanes } from '../../tools/host/run-unit-lanes.mjs'

const read = (path) =>
  readFileSync(fileURLToPath(new URL(`../../${path}`, import.meta.url)), 'utf8')
const spawnSuccessfulCommand = (_command, _args, options) =>
  spawn(process.execPath, ['-e', 'process.exit(0)'], options)

test('a report that is missing or empty is named, and a written one is not', () => {
  const directory = mkdtempSync(join(tmpdir(), 'junit-report-check-'))
  try {
    const written = join(directory, 'written.xml')
    const empty = join(directory, 'empty.xml')
    const absent = join(directory, 'absent.xml')
    writeFileSync(written, '<testsuites />')
    writeFileSync(empty, '')
    assert.deepEqual(missingReports([written, empty, absent]), [empty, absent])
    const lines = []
    assert.equal(
      reportsPresent('js', [written, absent], undefined, (line) => lines.push(line)),
      false
    )
    assert.deepEqual(lines, [`js: no JUnit report at ${absent}; the lane has failed`])
    assert.equal(
      reportsPresent('js', [written], undefined, () => assert.fail('nothing to report')),
      true
    )
    assert.equal(reportsPresent('js', []), true)
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
})

test('every lane that writes a JUnit report fails without it', () => {
  // The JS lane checks one report per test group, after the groups have run.
  const js = read('tools/host/run-js-tests.mjs')
  assert.match(
    js,
    /reportsPresentEffect\(\s*'js',\s*groups\.map\(\(_group, index\) => junitReport\(index\)\)\s*\)/u
  )
  assert.ok(js.indexOf('reportsPresentEffect(') > js.indexOf('yield* runScheduledGroupsEffect('))
  // The pytest lane checks its one report.
  const lanes = read('tools/host/run-unit-lanes.mjs')
  assert.match(lanes, /reportsPresentEffect\('pytest', \[pytestReport\]\)/u)
  // The desktop bridge suite is run by the CI job itself, which checks the file.
  const ci = read('.gitlab-ci.yml')
  assert.match(
    ci,
    /--reporter-outfile="\$CORTANA_JUNIT_DIR\/desktop-services\.xml" \|\| failed="\$failed desktop-services"\n\s+test -s "\$CORTANA_JUNIT_DIR\/desktop-services\.xml" \|\| failed="\$failed desktop-services-report"/u
  )
})

test('successful native commands still fail the actual JS and pytest callers without JUnit', async () => {
  const root = mkdtempSync(join(tmpdir(), 'cortana-junit-callers-'))
  try {
    for (const directory of [
      'apps/web/src',
      'apps/web/tooling',
      'apps/desktop-electrobun/tests',
      'scripts',
      'tools/host',
    ]) {
      mkdirSync(join(root, directory), { recursive: true })
    }
    writeFileSync(join(root, 'scripts/synthetic.test.mjs'), 'export {}\n')
    const reports = join(root, 'reports')
    const env = {
      ...process.env,
      CI: 'false',
      CORTANA_JUNIT_DIR: reports,
      CORTANA_TEST_MAX_PARALLEL: '1',
    }
    const spawnProcess = spawnSuccessfulCommand
    assert.equal(await runJsTests({ root, env, spawnProcess }), 1)
    assert.equal(await runUnitLanes({ root, env, filter: 'pytest', spawnProcess }), 1)
    writeFileSync(join(reports, 'unit-js-1.xml'), '<testsuites />')
    writeFileSync(join(reports, 'unit-pytest.xml'), '<testsuites />')
    assert.equal(await runJsTests({ root, env, spawnProcess }), 0)
    assert.equal(await runUnitLanes({ root, env, filter: 'pytest', spawnProcess }), 0)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
