import { expect, test } from 'bun:test'
import { appConfig } from '../src/app-config'
import { applicationVersion } from '../scripts/app-version'

test('the shell has its own identity, the system webview and the product version', () => {
  expect(appConfig.identifier).toMatch(/^[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)+$/)
  expect(appConfig.renderer).toBe('native')
  expect(applicationVersion({})).toBe(appConfig.version)
})
