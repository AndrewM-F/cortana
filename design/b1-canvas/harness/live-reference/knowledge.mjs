// Capture state-checked live demo-app references; this never renders canvas boards.
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import { runHostCli } from '../../../../tools/host/operation-effect.mjs'
import { captureDesignKnowledge } from '../../../../tools/host/design-knowledge.mjs'

const [appRootArg, baseUrl, outputArg, executablePath, fixtureMode] = process.argv.slice(2)
if (!appRootArg || !baseUrl || !outputArg || !executablePath)
  throw new Error(
    'Usage: node knowledge.mjs <app-checkout> <demo-base-url> <new-output-dir> <chromium>'
  )
const appRoot = resolve(appRootArg)
const { chromium } = createRequire(`${appRoot}/package.json`)('playwright')
const code = await runHostCli((signal) =>
  captureDesignKnowledge({
    appRoot,
    output: resolve(outputArg),
    baseUrl,
    executablePath,
    fixtureMode,
    chromium,
    fixturePath: new URL('./knowledge-fixture-plugin.mjs', import.meta.url),
    signal,
  })
)
if (code !== undefined) process.exitCode = code
