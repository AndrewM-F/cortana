import { describe, expect, test } from 'bun:test'

import { parseShard, themesForShard } from './m7-visual-shards.mjs'

const themes = Array.from({ length: 23 }, (_, index) => `theme-${index}`)

describe('M7 visual audit shards', () => {
  for (const count of [1, 2, 3, 4]) {
    test(`${count} shard(s) audit every theme exactly once, primary on shard 1`, () => {
      const shards = Array.from({ length: count }, (_, index) =>
        themesForShard(themes, index + 1, count)
      )
      expect(shards.flat().toSorted()).toEqual(themes.toSorted())
      expect(new Set(shards.flat()).size).toBe(themes.length)
      expect(shards[0][0]).toBe(themes[0])
      for (const shard of shards.slice(1)) expect(shard).not.toContain(themes[0])
    })
  }

  test('two shards balance the lead shard checks against the other themes', () => {
    // 23 themes: shard 1 carries the primary theme, the theme-independent checks
    // (about five themes of work, measured in #2702) and eight more themes; shard 2
    // carries fourteen.
    expect(themesForShard(themes, 1, 2)).toHaveLength(9)
    expect(themesForShard(themes, 2, 2)).toHaveLength(14)
  })

  test('a single theme still runs on the lead shard', () => {
    expect(themesForShard(['nord'], 1, 2)).toEqual(['nord'])
    expect(themesForShard(['nord'], 2, 2)).toEqual([])
  })

  test('rejects malformed shard specs', () => {
    expect(parseShard(undefined)).toEqual({ index: 1, count: 1 })
    expect(parseShard('2/2')).toEqual({ index: 2, count: 2 })
    for (const value of ['0/2', '3/2', '1/0', 'a/b', '1.5/2']) {
      expect(() => parseShard(value)).toThrow(`Invalid --shard ${value}`)
    }
  })
})
