import { expect, test } from 'bun:test'
import { macosSigningEnv, signsMacosBuild } from '../scripts/macos-signing'

test('a stable macOS build with no Developer ID is signed ad-hoc', () => {
  expect(macosSigningEnv({}, 'darwin', 'stable').ELECTROBUN_DEVELOPER_ID).toBe('-')
  expect(
    macosSigningEnv({ ELECTROBUN_DEVELOPER_ID: '  ' }, 'darwin', 'stable').ELECTROBUN_DEVELOPER_ID
  ).toBe('-')
})

test('a configured Developer ID is kept, and other builds are left alone', () => {
  const identity = { ELECTROBUN_DEVELOPER_ID: 'Developer ID Application: Example (TEAM)' }
  expect(macosSigningEnv(identity, 'darwin', 'stable')).toBe(identity)
  expect(macosSigningEnv({}, 'darwin', 'dev').ELECTROBUN_DEVELOPER_ID).toBeUndefined()
  expect(macosSigningEnv({}, 'linux', 'stable').ELECTROBUN_DEVELOPER_ID).toBeUndefined()
  expect(macosSigningEnv({}, 'win32', 'stable').ELECTROBUN_DEVELOPER_ID).toBeUndefined()
})

test('electrobun signs only when an identity is configured', () => {
  expect(signsMacosBuild({})).toBe(false)
  expect(signsMacosBuild({ ELECTROBUN_DEVELOPER_ID: '-' })).toBe(true)
})
