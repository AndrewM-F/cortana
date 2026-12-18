#!/usr/bin/env node

import { createReadStream, existsSync, realpathSync, statSync } from 'node:fs'
import { realpath, stat } from 'node:fs/promises'
import { pipeline } from 'node:stream/promises'
import { createServer } from 'node:http'
import { extname, resolve, sep } from 'node:path'
import { Effect } from 'effect'
import { hostNative, hostSync, runHostOperation } from './operation-effect.ts'
import type { HostOperationFailure } from './operation-effect.ts'
import type { IncomingMessage, Server, ServerResponse } from 'node:http'

const CONTENT_TYPES: Readonly<Record<string, string>> = Object.freeze({
  '.css': 'text/css; charset=utf-8',
  '.gif': 'image/gif',
  '.html': 'text/html; charset=utf-8',
  '.ico': 'image/x-icon',
  '.jpeg': 'image/jpeg',
  '.jpg': 'image/jpeg',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.map': 'application/json; charset=utf-8',
  '.png': 'image/png',
  '.svg': 'image/svg+xml',
  '.wasm': 'application/wasm',
  '.webp': 'image/webp',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
})

export function contentTypeForPath(path: string) {
  return CONTENT_TYPES[extname(path).toLowerCase()] || 'application/octet-stream'
}

export function resolveStaticFilePath(directory: string, requestPath: string) {
  const root = resolve(directory)
  const queryStart = requestPath.search(/[?#]/)
  const rawPathname = queryStart === -1 ? requestPath : requestPath.slice(0, queryStart)
  const pathname = decodeURIComponent(rawPathname || '/')
  const requestedPath = pathname === '/' ? 'index.html' : pathname.replace(/^\/+/, '')
  const filePath = resolve(root, requestedPath)
  const rootPrefix = root.endsWith(sep) ? root : `${root}${sep}`
  if (filePath !== root && !filePath.startsWith(rootPrefix)) {
    throw new Error('static request escapes web root')
  }
  return filePath
}

export function assertStaticFileInsideRoot(root: string, filePath: string) {
  const realRoot = realpathSync(root)
  const realPath = realpathSync(filePath)
  const realPrefix = realRoot.endsWith(sep) ? realRoot : `${realRoot}${sep}`
  if (realPath !== realRoot && !realPath.startsWith(realPrefix)) {
    throw new Error('static request escapes web root')
  }
  return realPath
}

const activeRequests: WeakMap<Server, Set<Promise<void>>> = new WeakMap()

function serveRequestEffect(root: string, request: IncomingMessage, response: ServerResponse) {
  return Effect.scoped(
    Effect.gen(function* () {
      if (request.method !== 'GET' && request.method !== 'HEAD') {
        yield* hostSync(() => {
          response.writeHead(405, { allow: 'GET, HEAD' })
          response.end()
        })
        return
      }
      const filePath = yield* hostSync(() => resolveStaticFilePath(root, request.url || '/')).pipe(
        Effect.catch(() => Effect.succeed(null))
      )
      if (filePath === null) {
        yield* hostSync(() => {
          response.writeHead(400)
          response.end('invalid static request')
        })
        return
      }
      const fileStats = yield* hostNative(() => stat(filePath)).pipe(
        Effect.catch(() => Effect.succeed(null))
      )
      if (!fileStats?.isFile()) {
        yield* hostSync(() => {
          response.writeHead(404)
          response.end('not found')
        })
        return
      }
      const inside = yield* hostNative(async () => {
        const realRoot = await realpath(root)
        const realPath = await realpath(filePath)
        const realPrefix = realRoot.endsWith(sep) ? realRoot : `${realRoot}${sep}`
        return realPath === realRoot || realPath.startsWith(realPrefix)
      }).pipe(Effect.catch(() => Effect.succeed(false)))
      if (!inside) {
        yield* hostSync(() => {
          response.writeHead(400)
          response.end('invalid static request')
        })
        return
      }
      yield* hostSync(() =>
        response.writeHead(200, {
          'cache-control': 'no-store',
          'content-length': fileStats.size,
          'content-type': contentTypeForPath(filePath),
        })
      )
      if (request.method === 'HEAD') {
        yield* hostSync(() => response.end())
        return
      }
      const stream = yield* Effect.acquireRelease(
        hostSync(() => createReadStream(filePath)),
        (owned) =>
          Effect.sync(() => {
            owned.destroy()
          })
      )
      yield* hostNative((signal) => pipeline(stream, response, { signal }))
    })
  )
}

export function createStaticWebServer(options: {
  directory: string
  address?: string
  port?: number
}) {
  const { directory } = options
  if (!directory || !existsSync(directory) || !statSync(directory).isDirectory()) {
    throw new Error(`static web directory does not exist: ${directory}`)
  }
  return createStaticWebServerUnchecked(options)
}

function createStaticWebServerUnchecked({
  directory,
  address = '127.0.0.1',
  port = 0,
}: {
  directory: string
  address?: string
  port?: number
}) {
  const root = resolve(directory)
  const requests: Set<Promise<void>> = new Set()
  const server = createServer((request, response) => {
    const controller = new AbortController()
    const stop = () => controller.abort()
    response.once('close', stop)
    const running = runHostOperation(serveRequestEffect(root, request, response), {
      signal: controller.signal,
    })
      .catch(() => {
        if (!response.destroyed) response.destroy()
      })
      .finally(() => {
        response.off('close', stop)
        requests.delete(running)
      })
    requests.add(running)
  })
  activeRequests.set(server, requests)
  return server.listen(port, address)
}

function parseArguments(args: string[]) {
  const values: Record<string, string> = {}
  for (let index = 0; index < args.length; index += 1) {
    const argument = args[index]
    if (!argument.startsWith('--')) throw new Error(`unexpected argument: ${argument}`)
    const key = argument.slice(2)
    const value = args[index + 1]
    if (!value || value.startsWith('--')) throw new Error(`missing value for --${key}`)
    values[key] = value
    index += 1
  }
  return values
}

function waitForListening(server: Server): Effect.Effect<void, HostOperationFailure> {
  return Effect.callback((resume) => {
    const onListening = () => resume(Effect.void)
    const onError = (error: Error) =>
      resume(
        hostSync(() => {
          throw error
        })
      )
    server.once('listening', onListening)
    server.once('error', onError)
    if (server.listening) onListening()
    return Effect.sync(() => {
      server.off('listening', onListening)
      server.off('error', onError)
    })
  })
}

export function runStaticWebServer(args: string[], options?: { signal?: AbortSignal }) {
  const program = Effect.scoped(
    Effect.gen(function* () {
      const config = yield* hostSync(() => {
        const values = parseArguments(args)
        const directory = values.directory
        const address = values.address || '127.0.0.1'
        const port = Number(values.port || 0)
        if (!directory || !Number.isInteger(port) || port < 0 || port > 65_535)
          throw new Error(
            'usage: static-web-server.ts --directory DIR [--address ADDRESS] [--port PORT]'
          )
        return { directory, address, port }
      })
      const directory = yield* hostNative(() => stat(config.directory)).pipe(
        Effect.catch(() => Effect.succeed(undefined))
      )
      if (!directory?.isDirectory())
        return yield* hostSync(() => {
          throw new Error(`static web directory does not exist: ${config.directory}`)
        })
      const server = yield* Effect.acquireRelease(
        hostSync(() => createStaticWebServerUnchecked(config)),
        (owned) =>
          Effect.promise(async () => {
            await new Promise((done) => {
              owned.close(() => done(undefined))
              owned.closeAllConnections()
            })
            await Promise.allSettled(activeRequests.get(owned) ?? [])
          })
      )
      yield* waitForListening(server)
      const listener = server.address()
      const actualPort = typeof listener === 'object' && listener ? listener.port : config.port
      yield* Effect.sync(() =>
        console.log(`static web server listening on http://${config.address}:${actualPort}`)
      )
      return yield* Effect.never
    })
  )
  return runHostOperation(program, options)
}
