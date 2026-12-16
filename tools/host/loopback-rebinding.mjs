import assert from 'node:assert/strict'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { request } from 'node:http'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Effect } from 'effect'
import { browserStep } from './browser-lifecycle.mjs'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostNative, hostSync, runHostOperation } from './operation-effect.mjs'
import { withPublicationResponse } from './publication-http.mjs'

/** @typedef {{path: string, status: number, body: string, error?: string}} ProbeResult */
/** @typedef {{binary: string, signal?: AbortSignal, launchBrowser: () => Promise<import('playwright').Browser>, browserProbe: (browser: import('playwright').Browser, port: number) => Promise<{results: ProbeResult[], browserErrors: string[]}>, validate: (browser: import('playwright').Browser, results: ProbeResult[], rawResults: ProbeResult[], browserErrors: string[]) => void}} RebindingOptions */

/** @param {number} port @param {string} path */
function rawProbe(port, path) {
  return hostNative(
    (signal) =>
      new Promise((resolve, reject) => {
        const call = request(
          { host: '127.0.0.1', port, path, headers: { host: `rebind.test:${port}` }, signal },
          (response) => {
            let body = ''
            response.on('data', (value) => {
              body += value
            })
            response.on('error', reject)
            response.on('end', () => resolve({ path, status: response.statusCode ?? 0, body }))
          }
        )
        call.setTimeout(5_000, () => call.destroy(new Error('probe request timed out')))
        call.on('error', reject)
        call.end()
      })
  )
}

function reservePort() {
  return Effect.acquireUseRelease(
    hostNative(
      () =>
        new Promise((resolve, reject) => {
          const server = createServer()
          server.once('error', reject)
          server.listen(0, '127.0.0.1', () => resolve(server))
        })
    ),
    (server) =>
      hostSync(() => {
        const address = server.address()
        if (!address || typeof address === 'string') throw new Error('missing reserved port')
        return address.port
      }),
    (server) => Effect.promise(() => new Promise((resolve) => server.close(() => resolve())))
  )
}

/** @param {RebindingOptions} options */
export function runLoopbackRebinding(options) {
  const program = Effect.scoped(
    Effect.gen(function* () {
      const root = yield* Effect.acquireRelease(
        hostNative(() => mkdtemp(join(tmpdir(), 'cortana-rebinding-'))),
        (path) => Effect.promise(() => rm(path, { recursive: true, force: true }))
      )
      const port = yield* reservePort()
      const config = join(root, 'config.toml')
      const input = join(root, 'evidence.jsonl')
      yield* hostNative(() =>
        writeFile(
          config,
          `data_dir = ${JSON.stringify(join(root, 'data'))}\n[embedding]\nprovider = "deterministic"\ndimension = 256\n[auth]\nallow_unauthenticated_loopback = true\n`
        )
      )
      yield* hostNative(() =>
        writeFile(
          input,
          `${JSON.stringify({ source: 'fixture', source_id: 'one', title: 'Read-only rebinding canary', content: 'cortana-rebinding-fixture', project: 'fixture', acl: [] })}\n`
        )
      )
      let diagnostics = ''
      const ingest = yield* runCiProcessEffect({
        command: options.binary,
        args: ['--config', config, '--offline', 'ingest', input],
        timeoutMs: Infinity,
        onChunk: (stream, chunk) => {
          if (stream === 'stderr') diagnostics += chunk
        },
      })
      yield* hostSync(() => {
        if (ingest.error) throw ingest.error
        assert.equal(ingest.code, 0, diagnostics)
      })
      diagnostics = ''
      /** @type {import('node:child_process').ChildProcess | undefined} */ let server
      yield* Effect.forkScoped(
        runCiProcessEffect({
          command: options.binary,
          args: [
            '--config',
            config,
            '--offline',
            'serve',
            '--address',
            `127.0.0.1:${port}`,
            '--no-web',
          ],
          timeoutMs: Infinity,
          onChild: (child) => {
            server = child
          },
          onChunk: (stream, chunk) => {
            if (stream === 'stderr') diagnostics += chunk
          },
        })
      )
      for (let attempt = 0; ; attempt += 1) {
        const ready = yield* withPublicationResponse(
          `http://127.0.0.1:${port}/v1/status`,
          {},
          () => Effect.succeed(true),
          { timeoutMs: 5_000 }
        ).pipe(Effect.catch(() => Effect.succeed(false)))
        if (ready) break
        yield* hostSync(() =>
          assert.ok(
            attempt < 200 && (!server || (server.exitCode === null && server.signalCode === null)),
            diagnostics
          )
        )
        yield* Effect.sleep(50)
      }
      const browser = yield* Effect.acquireRelease(
        hostNative(() => options.launchBrowser()),
        (owned) => Effect.promise(() => owned.close())
      )
      const { results, browserErrors } = yield* browserStep(browser, () =>
        options.browserProbe(browser, port)
      )
      const rawResults = yield* Effect.forEach(
        ['/v1/documents', '/v1/graph'],
        (path) => rawProbe(port, path),
        { concurrency: 2 }
      )
      yield* hostSync(() => options.validate(browser, results, rawResults, browserErrors))
    })
  )
  return runHostOperation(program, { signal: options.signal })
}
