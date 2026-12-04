import { expect, test } from 'bun:test'
import { appConfig, appRenderer } from '../src/app-config'
import { applicationVersion } from '../scripts/app-version'

test('the shell has its own identity, its renderers and the product version', () => {
  expect(appConfig.identifier).toMatch(/^[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)+$/)
  expect(appConfig.renderer).toEqual({ mac: 'native', win: 'cef', linux: 'native' })
  expect(appRenderer('win32')).toBe('cef')
  expect(appRenderer('darwin')).toBe('native')
  expect(appRenderer('linux')).toBe('native')
  expect(applicationVersion({})).toBe(appConfig.version)
})
