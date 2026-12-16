// Synthetic demo settings only; never connects accounts, saves settings or starts jobs.
import { createRequire } from 'node:module'
import { resolve } from 'node:path'
import { runHostCli } from '../../../../tools/host/operation-effect.mjs'
import { captureDesignSettings } from '../../../../tools/host/design-settings.mjs'

const [appRootArg, baseUrl, outputArg, executablePath, selectedBoard] = process.argv.slice(2)
if (!appRootArg || !baseUrl || !outputArg || !executablePath)
  throw new Error(
    'Usage: node settings.mjs <app-checkout> <fixture-server-url> <new-output-dir> <chromium>'
  )
const appRoot = resolve(appRootArg)
const { chromium } = createRequire(`${appRoot}/package.json`)('playwright')
const code = await runHostCli((signal) =>
  captureDesignSettings({
    appRoot,
    output: resolve(outputArg),
    baseUrl,
    executablePath,
    selectedBoard,
    chromium,
    settingsFixture: new URL('./settings-fixture-plugin.mjs', import.meta.url),
    modelFixture: new URL('./local-model-fixture-plugin.mjs', import.meta.url),
    modelData: new URL('./local-model-fixture.mjs', import.meta.url),
    signal,
  })
)
if (code !== undefined) process.exitCode = code
