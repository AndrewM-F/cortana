import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { parseLibtest, toJunit } from './libtest-junit.mjs'

const script = fileURLToPath(new URL('./libtest-junit.mjs', import.meta.url))

// The shape `cargo metadata --no-deps --format-version 1` has, for a workspace whose root package
// and one member both have a `src/lib.rs`.
const metadata = {
  workspace_root: '/work/repo',
  packages: [
    {
      name: 'cortana',
      manifest_path: '/work/repo/Cargo.toml',
      targets: [
        { name: 'cortana', kind: ['lib'], src_path: '/work/repo/src/lib.rs' },
        { name: 'cortana', kind: ['bin'], src_path: '/work/repo/src/main.rs' },
        { name: 'hardware_cli', kind: ['test'], src_path: '/work/repo/tests/hardware_cli.rs' },
      ],
    },
    {
      name: 'cortana-core',
      manifest_path: '/work/repo/crates/core/Cargo.toml',
      targets: [
        { name: 'cortana_core', kind: ['lib'], src_path: '/work/repo/crates/core/src/lib.rs' },
      ],
    },
  ],
}

const log = `
   Compiling cortana-core v0.1.0 (/work/repo/crates/core)
    Finished \`test\` profile [unoptimized] target(s) in 4.21s
     Running unittests src/lib.rs (target/debug/deps/cortana_core-0f3a9c1d2e4b5a67)

running 4 tests
test hardware::tests::detects_memory ... ok
test hardware::tests::needs_a_gpu ... ignored, requires a GPU
test hardware::tests::rejects_bad_input - should panic ... ok
test hardware::tests::plain_ignore ... ignored

test result: ok. 2 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; finished in 0.02s

     Running unittests src/lib.rs (target/debug/deps/cortana-9b8a7c6d5e4f3a21)

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/hardware_cli.rs (target/debug/deps/hardware_cli-1122334455667788)

running 2 tests
test reports <json> & "quotes" ... ok
test fails_loudly ... FAILED

failures:

---- fails_loudly stdout ----
thread 'fails_loudly' panicked at tests/hardware_cli.rs:9:5:
test output that looks like a result line:
test not_a_test ... ok

failures:
    fails_loudly

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s

   Doc-tests cortana_core

running 1 test
test src/lib.rs - hardware::probe (line 12) ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.30s
`

test('each test binary becomes a suite with repository-relative files', () => {
  const suites = parseLibtest(log, metadata)
  assert.deepEqual(
    suites.map((suite) => [suite.name, suite.cases.length]),
    [
      ['cortana_core', 4],
      ['cortana', 0],
      ['hardware_cli', 2],
      ['cortana_core (doc-tests)', 1],
    ]
  )
  // Two packages print `src/lib.rs`; the report says which one each test is in.
  assert.equal(suites[0].cases[0].file, 'crates/core/src/lib.rs')
  assert.equal(suites[2].cases[0].file, 'tests/hardware_cli.rs')
  assert.equal(suites[3].cases[0].file, 'crates/core/src/lib.rs')
})

test('ignored tests are skipped with their names and reasons; a should-panic test keeps its name', () => {
  const [core] = parseLibtest(log, metadata)
  assert.deepEqual(
    core.cases.map((item) => [item.name, item.status, item.note]),
    [
      ['hardware::tests::detects_memory', 'passed', ''],
      ['hardware::tests::needs_a_gpu', 'skipped', 'requires a GPU'],
      ['hardware::tests::rejects_bad_input', 'passed', ''],
      ['hardware::tests::plain_ignore', 'skipped', ''],
    ]
  )
  const xml = toJunit(parseLibtest(log, metadata))
  assert.match(xml, /<testsuites tests="7" failures="1" skipped="2">/u)
  assert.match(
    xml,
    /<testcase name="hardware::tests::needs_a_gpu" classname="cortana_core" file="crates\/core\/src\/lib\.rs">\n {6}<skipped message="requires a GPU" \/>/u
  )
  assert.match(xml, /<skipped message="ignored" \/>/u)
  assert.match(xml, /<testcase name="fails_loudly"[^>]*>\n {6}<failure /u)
  assert.match(xml, /name="reports &lt;json&gt; &amp; &quot;quotes&quot;"/u)
  // A control character XML does not allow is dropped rather than written.
  const [suite] = parseLibtest(log, metadata)
  suite.cases[0].name = 'bell\u0007here'
  assert.match(toJunit([suite]), /name="bellhere"/u)
})

test('a manifest outside the main workspace is reported relative to the repository root', () => {
  const core = {
    workspace_root: '/work/repo/apps/desktop/core',
    packages: [
      {
        name: 'desktop-core',
        manifest_path: '/work/repo/apps/desktop/core/Cargo.toml',
        targets: [
          {
            name: 'desktop_core',
            kind: ['lib'],
            src_path: '/work/repo/apps/desktop/core/src/lib.rs',
          },
        ],
      },
    ],
  }
  const output = [
    '     Running unittests src/lib.rs (target/debug/deps/desktop_core-0f3a9c1d2e4b5a67)',
    'running 1 test',
    'test starts ... ok',
    'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s',
  ].join('\n')
  assert.equal(parseLibtest(output, core)[0].cases[0].file, 'src/lib.rs')
  assert.equal(
    parseLibtest(output, core, '/work/repo')[0].cases[0].file,
    'apps/desktop/core/src/lib.rs'
  )
})

test('a child run a test starts in the same output does not count twice or close the binary', () => {
  // From a real run (cortana pipeline 3074102104): a test re-runs its own binary for one helper
  // test, and the parent keeps printing other tests while the child run is open.
  const output = [
    '     Running unittests src/lib.rs (target/debug/deps/cortana_core-0f3a9c1d2e4b5a67)',
    'running 5 tests',
    'test migration::tests::migration_external_writer_helper ... ok',
    'test supervisor::tests::restarts ... ok',
    '',
    'running 1 test',
    'test supervisor::tests::probe_credentials ... ok',
    'test supervisor::tests::proxy_bypass_subprocess_child ... ok',
    '',
    'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.03s',
    '',
    'test supervisor::tests::proxy_bypass_subprocess_child ... ok',
    'running 1 test',
    'test migration::tests::migration_external_writer_helper ... ok',
    'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.01s',
    'test supervisor::tests::runtime_probe ... ok',
    'test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.65s',
  ].join('\n')
  const [suite, ...rest] = parseLibtest(output, metadata)
  assert.equal(rest.length, 0)
  assert.deepEqual(suite.cases.map((item) => item.name).toSorted(), [
    'migration::tests::migration_external_writer_helper',
    'supervisor::tests::probe_credentials',
    'supervisor::tests::proxy_bypass_subprocess_child',
    'supervisor::tests::restarts',
    'supervisor::tests::runtime_probe',
  ])
  // A child run that names a test the parent never reports still fails the count.
  const stray = output.replace(
    'test supervisor::tests::proxy_bypass_subprocess_child ... ok\n\ntest result',
    'test supervisor::tests::not_in_the_parent ... ok\n\ntest result'
  )
  assert.throws(() => parseLibtest(stray, metadata), /cortana_core: read 6 passed/u)
})

test('a binary that does not add up to its own result line is refused', () => {
  // A line printed by a failing test that looks like a result is counted, and then the totals differ.
  // Here the real cause is simulated directly: one case line is missing.
  const missing = log.replace('test hardware::tests::detects_memory ... ok\n', '')
  assert.throws(() => parseLibtest(missing, metadata), /cortana_core: read 1 passed/u)
  const cutShort = log.slice(0, log.indexOf('test result: FAILED'))
  assert.throws(() => parseLibtest(cutShort, metadata), /hardware_cli: the output ends before/u)
  const noResult = log.replace(/test result: ok\. 2 passed[^\n]*\n/u, '')
  assert.throws(
    () => parseLibtest(noResult, metadata),
    /no test result line before the next binary/u
  )
  const unknown = log.replace('cortana_core-0f3a9c1d2e4b5a67', 'somewhere_else-0f3a9c1d2e4b5a67')
  assert.throws(() => parseLibtest(unknown, metadata), /cannot tell which source file/u)
})

test('output a failing test printed is not mistaken for a test of its own', () => {
  const suites = parseLibtest(log, metadata)
  assert.deepEqual(
    suites[2].cases.map((item) => item.name),
    ['reports <json> & "quotes"', 'fails_loudly']
  )
})

test('the command writes the report, and fails without writing one when the log does not add up', () => {
  const directory = mkdtempSync(join(tmpdir(), 'libtest-junit-'))
  try {
    const paths = ['log.txt', 'metadata.json', 'report.xml'].map((name) => join(directory, name))
    writeFileSync(paths[1], JSON.stringify(metadata))
    writeFileSync(paths[0], log)
    const passed = spawnSync(process.execPath, [script, ...paths], { encoding: 'utf8' })
    assert.equal(passed.status, 0, passed.stderr)
    assert.match(passed.stdout, /4 test binaries, 7 tests/u)
    assert.match(
      readFileSync(paths[2], 'utf8'),
      /<testsuite name="hardware_cli" tests="2" failures="1" skipped="0">/u
    )

    const other = join(directory, 'other.xml')
    writeFileSync(paths[0], log.replace('test fails_loudly ... FAILED\n', ''))
    const refused = spawnSync(process.execPath, [script, paths[0], paths[1], other], {
      encoding: 'utf8',
    })
    assert.equal(refused.status, 1)
    assert.match(refused.stderr, /libtest-junit: hardware_cli: read 1 passed, 0 failed/u)
    assert.throws(() => readFileSync(other))

    writeFileSync(paths[0], 'error: could not compile `cortana`\n')
    const empty = spawnSync(process.execPath, [script, paths[0], paths[1], other], {
      encoding: 'utf8',
    })
    assert.equal(empty.status, 1)
    assert.match(empty.stderr, /holds no test binary/u)
    assert.equal(spawnSync(process.execPath, [script], { encoding: 'utf8' }).status, 2)
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
})
