import { expect, test } from 'bun:test'
import { createRendererProfile } from '@adea-ai/app-framework/renderer-profile'
import { appConfig } from '../src/app-config'
import { applicationVersion } from '../scripts/app-version'

test('the shell has its own identity, the system webview and the product version', () => {
  expect(appConfig.identifier).toMatch(/^[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)+$/)
  expect(createRendererProfile(appConfig.renderer).build.linux.bundleCEF).toBe(false)
  expect(applicationVersion({})).toBe(appConfig.version)
})
