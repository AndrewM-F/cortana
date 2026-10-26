import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { readFileSync, readdirSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const config = readFileSync(new URL('../.github/code-foundry.yml', import.meta.url), 'utf8')
const declaration = /^codeql_rust_shards:\s*'([^']+)'$/m.exec(config)
assert.ok(declaration, 'source config must declare the Rust scan scopes')
const scopes = JSON.parse(declaration[1])
assert.ok(
  Array.isArray(scopes) && scopes.every((scope) => typeof scope === 'string' && scope.length > 0)
)
const rust = execFileSync('git', ['ls-files', '-z', '--', '*.rs'], { cwd: root, encoding: 'utf8' })
  .split('\0')
  .filter(Boolean)

function uncoveredFiles(roots) {
  return rust.filter(
    (path) => !roots.some((scope) => path === scope || path.startsWith(scope + '/'))
  )
}

test('declared CodeQL scopes cover every tracked Rust source', () => {
  assert.ok(rust.length > 0, 'the inventory must read tracked Rust sources')
  assert.deepEqual(
    uncoveredFiles(scopes),
    [],
    'tracked Rust sources must not escape CodeQL extraction'
  )
  console.log(
    `CodeQL scope inventory: ${rust.length} tracked Rust files covered by ${scopes.length} scopes`
  )
})

test('every generated caller uses the source-configured Rust scopes', () => {
  const workflows = new URL('../.github/workflows/', import.meta.url)
  const callers = []
  for (const filename of readdirSync(workflows).filter((name) => /\.ya?ml$/.test(name))) {
    const source = readFileSync(new URL(filename, workflows), 'utf8')
    for (const match of source.matchAll(/^\s+rust-shards:\s*'([^']+)'$/gm)) {
      callers.push(filename)
      assert.deepEqual(JSON.parse(match[1]), scopes, `generated caller drift: ${filename}`)
    }
  }
  assert.ok(callers.length > 0, 'at least one CodeQL caller must consume the scopes')
})

test('removing the updater scope exposes its six tracked files', () => {
  const missing = uncoveredFiles(
    scopes.filter((scope) => scope !== 'third_party/tauri-plugin-updater-2.10.1')
  )
  assert.deepEqual(missing.toSorted(), [
    'third_party/tauri-plugin-updater-2.10.1/build.rs',
    'third_party/tauri-plugin-updater-2.10.1/src/commands.rs',
    'third_party/tauri-plugin-updater-2.10.1/src/config.rs',
    'third_party/tauri-plugin-updater-2.10.1/src/error.rs',
    'third_party/tauri-plugin-updater-2.10.1/src/lib.rs',
    'third_party/tauri-plugin-updater-2.10.1/src/updater.rs',
  ])
})
