import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import test from 'node:test'

const root = new URL('../../', import.meta.url)
const read = (path) => readFileSync(new URL(path, root), 'utf8')
const packageManifest = JSON.parse(read('package.json'))
const mise = read('.mise.toml')
const rustToolchain = read('rust-toolchain.toml')

function tomlString(source, key) {
  // nosemgrep: javascript.lang.security.audit.detect-non-literal-regexp.detect-non-literal-regexp -- pattern built from a repo constant or escaped value, anchored; not attacker input
  const match = new RegExp(
    `^${key}\\s*=\\s*(?:"([^"]+)"|\\{\\s*version\\s*=\\s*"([^"]+)"[^\\n]*\\})$`,
    'm'
  ).exec(source)
  assert.ok(match, `expected ${key} to be a quoted TOML value`)
  return match[1] ?? match[2]
}

function workflowValues(key) {
  // Retired workflow fixtures preserve old behavior for migration tests. They cannot
  // satisfy (or fail) a check of the executable workflows shipped by this checkout.
  const workflowDir = new URL('../../.github/workflows/', import.meta.url)
  const values = []
  for (const filename of readdirSync(workflowDir).filter((name) => /\.ya?ml$/.test(name))) {
    const source = readFileSync(new URL(filename, workflowDir), 'utf8')
    // nosemgrep: javascript.lang.security.audit.detect-non-literal-regexp.detect-non-literal-regexp -- pattern built from a repo constant or escaped value, anchored; not attacker input
    const pattern = new RegExp(
      `^\\s*${key}:\\s*(?:"([^"]+)"|'([^']+)'|([^\\s#]+))\\s*(?:#.*)?$`,
      'gm'
    )
    for (const match of source.matchAll(pattern)) {
      values.push({ filename, value: match[1] ?? match[2] ?? match[3] })
    }
  }
  return values
}

function assertAllMatch(values, expected, description, { required = true } = {}) {
  if (required) assert.ok(values.length > 0, `expected at least one ${description}`)
  for (const { filename, value } of values) {
    assert.equal(value, expected, `${description} in ${filename}`)
  }
}

test('mise runtime pins match the package and Rust toolchain declarations', () => {
  const bun = /^bun@(.+)$/.exec(packageManifest.packageManager ?? '')
  assert.ok(bun, 'package.json must pin Bun through packageManager')

  assert.equal(tomlString(mise, 'node'), packageManifest.engines.node)
  assert.equal(tomlString(mise, 'bun'), bun[1])
  assert.equal(tomlString(mise, 'rust'), tomlString(rustToolchain, 'channel'))
})

test('live workflow runtime setup derives versions from package.json', () => {
  assertAllMatch(workflowValues('node-version'), packageManifest.engines.node, 'Node pins', {
    required: false,
  })
  assertAllMatch(
    workflowValues('bun-version'),
    /^bun@(.+)$/.exec(packageManifest.packageManager ?? '')?.[1],
    'Bun pins',
    { required: false }
  )
  assertAllMatch(
    workflowValues('node-version-file'),
    'package.json',
    'Node version-file references'
  )
  assertAllMatch(workflowValues('bun-version-file'), 'package.json', 'Bun version-file references')
})
