// Capture live demo-app states only. This does not load or render canvas boards.
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import { runHostCli } from '../../../../tools/host/operation-effect.mjs'
import { captureDesignGraph } from '../../../../tools/host/design-graph.mjs'

const [appRootArg, baseUrl, outputArg, executablePath] = process.argv.slice(2)
if (!appRootArg || !baseUrl || !outputArg || !executablePath)
  throw new Error(
    'Usage: node graph.mjs <app-checkout> <demo-base-url> <new-output-dir> <chromium>'
  )
const appRoot = resolve(appRootArg)
const { chromium } = createRequire(`${appRoot}/package.json`)('playwright')
const code = await runHostCli((signal) =>
  captureDesignGraph({
    appRoot,
    output: resolve(outputArg),
    baseUrl,
    executablePath,
    chromium,
    signal,
  })
)
if (code !== undefined) process.exitCode = code
