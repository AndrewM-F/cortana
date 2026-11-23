import { expect, test } from 'bun:test'
import { join } from 'node:path'
import { voiceHelpersDir } from '../src/bun/voice'

const entry = '/synthetic/Cortana.app/Contents/Resources/app/bun'

test('a packaged shell uses the helpers beside its bundle', () => {
  const packaged = join(entry, '..', 'voice-helpers')
  expect(voiceHelpersDir(entry, (path) => path === packaged)).toBe(packaged)
})

test('a shell run from source falls back to the stage directory', () => {
  const source = '/synthetic/apps/desktop-electrobun/src/bun'
  expect(voiceHelpersDir(source, () => false)).toBe(
    join('/synthetic/apps/desktop-electrobun', 'build', 'voice-helpers')
  )
})
