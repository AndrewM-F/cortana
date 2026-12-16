// A deterministic browser model of the request after a DNS rebind. The first
// attacker document is fulfilled locally; subsequent same-origin requests use
// real Chromium networking with the attacker hostname resolving to loopback.
// This does not claim to exercise a public DNS resolver's cache/TTL behavior.
import assert from 'node:assert/strict'
import { resolve } from 'node:path'
import { chromium } from 'playwright'
import { runHostCli } from '../../tools/host/operation-effect.mjs'
import { runLoopbackRebinding } from '../../tools/host/loopback-rebinding.mjs'

const binary = resolve(process.argv[2] ?? 'target/debug/cortana')
const vulnerable = process.argv.includes('--expect-vulnerable')
await runHostCli((signal) =>
  runLoopbackRebinding({
    binary,
    signal,
    launchBrowser: () =>
      chromium.launch({
        headless: true,
        args: ['--no-proxy-server', '--host-resolver-rules=MAP rebind.test 127.0.0.1'],
      }),
    browserProbe,
    validate,
  })
)

async function browserProbe(browser, port) {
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
  return { results, browserErrors }
}

function validate(browser, results, rawResults, browserErrors) {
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
}
