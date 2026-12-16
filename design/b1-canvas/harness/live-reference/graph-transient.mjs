// Run only against the opt-in live-app fixture server, never against canvas boards.
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import { runHostCli } from '../../../../tools/host/operation-effect.mjs'
import { captureDesignTransient } from '../../../../tools/host/design-transient.mjs'

const [appRootArg, baseUrl, outputArg, executablePath] = process.argv.slice(2)
if (!appRootArg || !baseUrl || !outputArg || !executablePath)
  throw new Error(
    'Usage: node graph-transient.mjs <app-checkout> <fixture-server-url> <new-output-dir> <chromium>'
  )
const appRoot = resolve(appRootArg)
const { chromium } = createRequire(`${appRoot}/package.json`)('playwright')
const code = await runHostCli((signal) =>
  captureDesignTransient({
    appRoot,
    output: resolve(outputArg),
    baseUrl,
    executablePath,
    chromium,
    fixturePath: new URL('./graph-fixture-plugin.mjs', import.meta.url),
    signal,
  })
)
if (code !== undefined) process.exitCode = code
