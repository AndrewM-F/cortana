// State-checked synthetic Agent Tools and Conversations references from a fixture server.
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import { runHostCli } from '../../../../tools/host/operation-effect.mjs'
import { captureDesignUtility } from '../../../../tools/host/design-utility.mjs'

const [appRootArg, baseUrl, outputArg, executablePath] = process.argv.slice(2)
if (!appRootArg || !baseUrl || !outputArg || !executablePath)
  throw new Error(
    'Usage: node utility.mjs <app-checkout> <fixture-server-url> <new-output-dir> <chromium>'
  )
const appRoot = resolve(appRootArg)
const { chromium } = createRequire(`${appRoot}/package.json`)('playwright')
const code = await runHostCli((signal) =>
  captureDesignUtility({
    appRoot,
    output: resolve(outputArg),
    baseUrl,
    executablePath,
    chromium,
    fixturePath: new URL('./knowledge-fixture-plugin.mjs', import.meta.url),
    signal,
  })
)
if (code !== undefined) process.exitCode = code
