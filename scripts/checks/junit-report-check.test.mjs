import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { missingReports, reportsPresent } from './junit-report-check.mjs'

const read = (path) =>
  readFileSync(fileURLToPath(new URL(`../../${path}`, import.meta.url)), 'utf8')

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
  const js = read('scripts/ci/run-js-tests.mjs')
  assert.match(
    js,
    /reportsPresent\(\s*'js',\s*groups\.map\(\(_group, index\) => junitReport\(index\)\)\s*\)/u
  )
  assert.ok(js.indexOf('reportsPresent(') > js.indexOf('await runScheduledGroups('))
  // The pytest lane checks its one report.
  const lanes = read('scripts/ci/run-unit-lanes.mjs')
  assert.match(lanes, /reportsPresent\('pytest', \[pytestReport\]\)/u)
  // The desktop bridge suite is run by the CI job itself, which checks the file.
  const ci = read('.gitlab-ci.yml')
  assert.match(
    ci,
    /--reporter-outfile="\$CORTANA_JUNIT_DIR\/desktop-services\.xml" \|\| failed="\$failed desktop-services"\n\s+test -s "\$CORTANA_JUNIT_DIR\/desktop-services\.xml" \|\| failed="\$failed desktop-services-report"/u
  )
})
