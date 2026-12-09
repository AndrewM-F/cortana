#!/usr/bin/env node

// Turns the human-readable output of `cargo test` into a JUnit report.
//
// Cargo has no JUnit reporter on a stable toolchain, and CI installs no extra test runner. The job
// pipes `cargo test` through `tee`, so its log and exit status are untouched, and this script reads
// the saved copy afterwards.
//
// What is read: the `Running ...` or `Doc-tests ...` line that opens each test binary, each
// `test <name> ... ok | FAILED | ignored` line, and the `test result:` line that closes the binary.
// The counts on the closing line must equal what was read. When they do not (a binary whose
// closing line never came, a line this parser did not understand), the script exits non-zero
// rather than write a report that leaves a test out.
//
// Every case carries a repository-relative `file`, resolved through `cargo metadata`: cargo prints
// a test binary's source path relative to its own package, which is not unique across a workspace.

import { readFileSync, writeFileSync } from 'node:fs'
import { relative, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const RUNNING = /^\s*Running (?:unittests )?(\S+) \((\S+)\)\s*$/u
const DOC_TESTS = /^\s*Doc-tests (\S+)\s*$/u
const COUNT = /^running (\d+) tests?$/u
const CASE = /^test (.+?) \.\.\. (ok|FAILED|ignored|bench)(?:, (.*))?$/u
const RESULT =
  /^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out/u
const SHOULD_PANIC = / - should panic$/u

const posix = (path) => path.split(sep).join('/')

/** Target name of a test binary: `target/debug/deps/cortana_core-0f3a…` is `cortana_core`. */
function binaryTarget(binaryPath) {
  const stem = binaryPath.split(/[\\/]/u).pop() ?? ''
  return stem.replace(/-[0-9a-f]{8,}(?:\.exe)?$/u, '')
}

/**
 * Index `cargo metadata --no-deps` by target and by package, with paths relative to `root`. A
 * manifest outside the main workspace (apps/desktop/core) has its own workspace root, so the
 * command passes the repository root instead.
 */
export function targetIndex(metadata, root = metadata.workspace_root) {
  const byTarget = new Map()
  const packageDirectories = new Map()
  for (const pkg of metadata.packages) {
    const directory = posix(relative(root, pkg.manifest_path.replace(/[\\/]Cargo\.toml$/u, '')))
    packageDirectories.set(pkg.name.replaceAll('-', '_'), directory)
    for (const target of pkg.targets) {
      const key = target.name.replaceAll('-', '_')
      const entry = { file: posix(relative(root, target.src_path)), kind: target.kind.join(',') }
      byTarget.set(key, [...(byTarget.get(key) ?? []), entry])
    }
  }
  return { byTarget, packageDirectories }
}

/** The repository-relative source file of one test binary, or null when it cannot be told apart. */
function sourceOf(index, target, printedPath) {
  const candidates = (index.byTarget.get(target) ?? []).filter((entry) =>
    entry.file.endsWith(posix(printedPath))
  )
  return candidates.length === 1 ? candidates[0].file : null
}

/**
 * Parse `cargo test` output into suites: one per test binary, in the order they ran.
 * Throws when a binary's cases do not add up to its own `test result:` line.
 */
export function parseLibtest(text, metadata, root = metadata.workspace_root) {
  const index = targetIndex(metadata, root)
  const suites = []
  let current = null
  const close = (line) => {
    const [, , passed, failed, ignored] = RESULT.exec(line).map((value, at) =>
      at > 1 ? Number(value) : value
    )
    const count = (status) => current.cases.filter((item) => item.status === status).length
    if (
      current.declared !== current.cases.length ||
      count('passed') !== passed ||
      count('failed') !== failed ||
      count('skipped') !== ignored
    ) {
      throw new Error(
        `${current.name}: read ${count('passed')} passed, ${count('failed')} failed, ${count('skipped')} ignored ` +
          `of ${current.declared} declared; cargo reported ${passed}, ${failed}, ${ignored}`
      )
    }
    suites.push(current)
    current = null
  }
  for (const raw of text.split(/\r?\n/u)) {
    const line = raw.trimEnd()
    const running = RUNNING.exec(line)
    const docs = running ? null : DOC_TESTS.exec(line)
    if (running || docs) {
      if (current && current.declared !== null) {
        throw new Error(`${current.name}: no test result line before the next binary`)
      }
      if (running) {
        const target = binaryTarget(running[2])
        const file = sourceOf(index, target, running[1])
        if (file === null)
          throw new Error(`cannot tell which source file ${running[1]} (${target}) is`)
        current = { name: target, file, doc: false, declared: null, nested: 0, cases: [] }
      } else {
        const target = docs[1].replaceAll('-', '_')
        if (!index.packageDirectories.has(target))
          throw new Error(`unknown doc-test package ${docs[1]}`)
        current = {
          name: `${target} (doc-tests)`,
          file: null,
          doc: true,
          directory: index.packageDirectories.get(target),
          declared: null,
          nested: 0,
          cases: [],
        }
      }
      continue
    }
    if (!current) continue
    const count = COUNT.exec(line)
    if (count) {
      // A test may start its own test binary again as a child process (to run one helper test in
      // a separate process). The child prints a whole run of its own into the same output, between
      // the parent's lines: `running 1 test`, the helper's line, and a `test result:` line.
      if (current.declared === null) current.declared = Number(count[1])
      else current.nested += 1
      continue
    }
    if (current.declared === null) continue
    // After `failures:` cargo replays what the failed tests printed. Nothing there is a test line,
    // whatever it looks like.
    if (line === 'failures:') current.replay = true
    const item = current.replay ? null : CASE.exec(line)
    if (item) {
      const [, name, outcome, note] = item
      // A line printed while a child run is open may be the child's or the parent's (they share
      // the output and the parent keeps running other tests). The child only ever runs tests of
      // this same binary, which the parent reports too, so such a line is kept once per test name
      // and the parent's own line wins.
      const cleanName = name.replace(SHOULD_PANIC, '')
      const seen = current.cases.findIndex((entry) => entry.name === cleanName)
      if (seen !== -1 && (current.nested > 0 || current.cases[seen].nested)) {
        if (current.nested === 0) current.cases.splice(seen, 1)
        else continue
      }
      const status = outcome === 'ok' ? 'passed' : outcome === 'FAILED' ? 'failed' : 'skipped'
      let file = current.file
      if (current.doc) {
        // A doc-test is named `src/lib.rs - module::item (line 12)`, relative to its package.
        const path = name.split(' - ')[0]
        file = current.directory ? `${current.directory}/${path}` : path
      }
      current.cases.push({
        name: cleanName,
        status,
        note: note ?? '',
        file,
        nested: current.nested > 0,
      })
      continue
    }
    if (RESULT.test(line)) {
      // The result line of a child run closes that child, not this binary.
      if (current.nested > 0) current.nested -= 1
      else close(line)
    }
  }
  if (current && current.declared !== null) {
    throw new Error(`${current.name}: the output ends before its test result line`)
  }
  return suites
}

// XML 1.0 allows tab, line feed and carriage return among the control characters, and no others.
const allowedInXml = (character) => {
  const code = character.codePointAt(0)
  return code >= 0x20 || code === 0x09 || code === 0x0a || code === 0x0d
}

const escape = (value) =>
  [...String(value)]
    .filter(allowedInXml)
    .join('')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')

/** One JUnit document: a testsuite per test binary, ignored tests as skipped with their names. */
export function toJunit(suites) {
  const total = (status) =>
    suites.reduce(
      (sum, suite) => sum + suite.cases.filter((item) => item.status === status).length,
      0
    )
  const all = suites.reduce((sum, suite) => sum + suite.cases.length, 0)
  const lines = [
    '<?xml version="1.0" encoding="UTF-8"?>',
    `<testsuites tests="${all}" failures="${total('failed')}" skipped="${total('skipped')}">`,
  ]
  for (const suite of suites) {
    const count = (status) => suite.cases.filter((item) => item.status === status).length
    lines.push(
      `  <testsuite name="${escape(suite.name)}" tests="${suite.cases.length}" failures="${count('failed')}" skipped="${count('skipped')}">`
    )
    for (const item of suite.cases) {
      const open = `    <testcase name="${escape(item.name)}" classname="${escape(suite.name)}" file="${escape(item.file)}"`
      if (item.status === 'passed') lines.push(`${open} />`)
      else if (item.status === 'failed') {
        lines.push(
          `${open}>`,
          '      <failure message="the test failed; see the job log" />',
          '    </testcase>'
        )
      } else {
        lines.push(
          `${open}>`,
          `      <skipped message="${escape(item.note || 'ignored')}" />`,
          '    </testcase>'
        )
      }
    }
    lines.push('  </testsuite>')
  }
  lines.push('</testsuites>', '')
  return lines.join('\n')
}

function main([logPath, metadataPath, reportPath, root = process.cwd()]) {
  if (!logPath || !metadataPath || !reportPath) {
    console.error(
      'usage: libtest-junit.mjs CARGO_TEST_LOG CARGO_METADATA_JSON REPORT_XML [REPOSITORY_ROOT]'
    )
    return 2
  }
  try {
    const suites = parseLibtest(
      readFileSync(logPath, 'utf8'),
      JSON.parse(readFileSync(metadataPath, 'utf8')),
      root
    )
    if (suites.length === 0) throw new Error('the log holds no test binary')
    writeFileSync(reportPath, toJunit(suites))
    const cases = suites.reduce((sum, suite) => sum + suite.cases.length, 0)
    console.log(`libtest-junit: ${suites.length} test binaries, ${cases} tests -> ${reportPath}`)
    return 0
  } catch (error) {
    console.error(`libtest-junit: ${error.message}`)
    return 1
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.exit(main(process.argv.slice(2)))
