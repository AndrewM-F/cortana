#!/usr/bin/env node
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { runStaticWebServer } from '../../tools/host/static-web-server.mjs'
export {
  contentTypeForPath,
  resolveStaticFilePath,
  assertStaticFileInsideRoot,
  createStaticWebServer,
} from '../../tools/host/static-web-server.mjs'

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const controller = new AbortController()
  const stop = () => controller.abort()
  process.once('SIGINT', stop)
  process.once('SIGTERM', stop)
  try {
    await runStaticWebServer(process.argv.slice(2), { signal: controller.signal })
  } catch (error) {
    if (!controller.signal.aborted) {
      console.error(error instanceof Error ? error.message : error)
      process.exitCode = 1
    }
  } finally {
    process.off('SIGINT', stop)
    process.off('SIGTERM', stop)
  }
}
