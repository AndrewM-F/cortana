// A deterministic browser model of the request after a DNS rebind. The first
// attacker document is fulfilled locally; subsequent same-origin requests use
// real Chromium networking with the attacker hostname resolving to loopback.
// This does not claim to exercise a public DNS resolver's cache/TTL behavior.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtemp, writeFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createServer } from 'node:net'
import { request } from 'node:http'
import { once } from 'node:events'
import { chromium } from 'playwright'

const binary = resolve(process.argv[2] ?? 'target/debug/cortana')
const vulnerable = process.argv.includes('--expect-vulnerable')
const root = await mkdtemp(join(tmpdir(), 'cortana-rebinding-'))
const reserve = createServer()
reserve.listen(0, '127.0.0.1')
await once(reserve, 'listening')
const port = reserve.address().port
await new Promise((done) => reserve.close(done))
const config = join(root, 'config.toml')
await writeFile(
  config,
  `data_dir = ${JSON.stringify(join(root, 'data'))}\n[embedding]\nprovider = "deterministic"\ndimension = 256\n[auth]\nallow_unauthenticated_loopback = true\n`
)
const input = join(root, 'evidence.jsonl')
await writeFile(
  input,
  `${JSON.stringify({ source: 'fixture', source_id: 'one', title: 'Read-only rebinding canary', content: 'cortana-rebinding-fixture', project: 'fixture', acl: [] })}\n`
)
async function command(args) {
  const child = spawn(binary, ['--config', config, '--offline', ...args], {
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  let error = ''
  child.stderr.on('data', (value) => {
    error += value
  })
  child.stdout.resume()
  const [code] = await once(child, 'close')
  assert.equal(code, 0, error)
}
let server
let browser
try {
  await command(['ingest', input])
  server = spawn(
    binary,
    ['--config', config, '--offline', 'serve', '--address', `127.0.0.1:${port}`, '--no-web'],
    { stdio: ['ignore', 'ignore', 'pipe'] }
  )
  let diagnostics = ''
  server.stderr.on('data', (value) => {
    diagnostics += value
  })
  for (let attempt = 0; ; attempt += 1) {
    try {
      await fetch(`http://127.0.0.1:${port}/v1/status`)
      break
    } catch {}
    assert.ok(attempt < 200 && server.exitCode === null, diagnostics)
    await new Promise((done) => setTimeout(done, 50))
  }
  browser = await chromium.launch({
    headless: true,
    args: ['--no-proxy-server', '--host-resolver-rules=MAP rebind.test 127.0.0.1'],
  })
  const context = await browser.newContext({ serviceWorkers: 'block' })
  const page = await context.newPage()
  const browserErrors = []
  page.on('console', (message) => {
    if (message.type() === 'error') browserErrors.push(message.text())
  })
  const origin = `http://rebind.test:${port}`
  await page.route(`${origin}/attacker`, (route) =>
    route.fulfill({
      contentType: 'text/html',
      body: '<!doctype html><title>Read-only rebinding fixture</title>',
    })
  )
  await page.goto(`${origin}/attacker`)
  const results = await page.evaluate(async () =>
    Promise.all(
      ['/v1/documents', '/v1/graph'].map(async (path) => {
        try {
          const response = await fetch(path, { signal: AbortSignal.timeout(5_000) })
          return { path, status: response.status, body: await response.text() }
        } catch (error) {
          return { path, status: 0, body: '', error: String(error) }
        }
      })
    )
  )
  const rawResults = await Promise.all(
    ['/v1/documents', '/v1/graph'].map(
      (path) =>
        new Promise((done, reject) => {
          const call = request(
            { host: '127.0.0.1', port, path, headers: { host: `rebind.test:${port}` } },
            (response) => {
              let body = ''
              response.on('data', (value) => {
                body += value
              })
              response.on('end', () => done({ path, status: response.statusCode, body }))
            }
          )
          call.setTimeout(5_000, () => call.destroy(new Error('probe request timed out')))
          call.on('error', reject)
          call.end()
        })
    )
  )
  for (const result of rawResults) {
    if (vulnerable) {
      assert.equal(result.status, 200, JSON.stringify(result))
      assert.ok(
        result.body.includes('Read-only rebinding canary') ||
          result.body.includes('cortana-rebinding-fixture'),
        result.body
      )
    } else {
      assert.ok([403, 421].includes(result.status), JSON.stringify(result))
      assert.ok(!result.body.includes('cortana-rebinding-fixture'))
    }
  }
  if (!vulnerable) {
    for (const result of results) {
      assert.ok([0, 403, 421].includes(result.status), JSON.stringify(result))
      assert.ok(!result.body.includes('cortana-rebinding-fixture'))
    }
  }
  console.log(
    JSON.stringify(
      {
        browser: `Chromium ${browser.version()}`,
        binary,
        model: 'post-rebind same-origin browser request; local DNS mapping, no public DNS TTL test',
        expectedServerBehavior: vulnerable ? 'exposed' : 'blocked',
        rawResults: rawResults.map(({ path, status }) => ({ path, status })),
        browserResults: results.map(({ path, status, error }) => ({ path, status, error })),
        browserErrors,
      },
      null,
      2
    )
  )
} finally {
  await browser?.close()
  if (server && server.exitCode === null && server.signalCode === null) {
    server.kill('SIGTERM')
    await once(server, 'close')
  }
  await rm(root, { recursive: true, force: true })
}
