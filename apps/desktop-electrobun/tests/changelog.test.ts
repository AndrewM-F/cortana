import { describe, expect, test } from 'bun:test'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { packagedChangelog, recentChangelog } from '../src/bun/changelog'

const changelog = [
  '# Changelog\n\n',
  '## [1.2.0](https://example.test) (2026-11-13)\n\n### Features\n\n* three\n\n',
  '## [1.1.0](https://example.test) (2026-11-12)\n\n### Bug Fixes\n\n* two\n\n',
  '## [1.0.0](https://example.test) (2026-11-11)\n\n* one\n',
].join('')

describe('packaged changelog', () => {
  test('keeps the heading and only the newest releases', () => {
    const recent = recentChangelog(changelog, 2)
    expect(recent.startsWith('# Changelog\n')).toBe(true)
    expect(recent).toContain('* three')
    expect(recent).toContain('* two')
    expect(recent).not.toContain('1.0.0')
    expect(recentChangelog(changelog, 10)).toBe(`${changelog.trimEnd()}\n`)
  })

  test('is read beside the host entry and is empty when missing', () => {
    const root = mkdtempSync(join(tmpdir(), 'changelog-'))
    try {
      mkdirSync(join(root, 'bun'))
      expect(packagedChangelog(join(root, 'bun'))).toBe('')
      writeFileSync(join(root, 'CHANGELOG.md'), '# Changelog\n')
      expect(packagedChangelog(join(root, 'bun'))).toBe('# Changelog\n')
    } finally {
      rmSync(root, { recursive: true, force: true })
    }
  })
})
