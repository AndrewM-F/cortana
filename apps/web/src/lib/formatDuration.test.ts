import { expect, test } from 'bun:test'
import { formatDuration } from './formatDuration'

test('formats durations at minute and hour boundaries without losing seconds', () => {
  for (const [seconds, label] of [
    [0, '0s'],
    [59, '59s'],
    [60, '1m'],
    [65, '1m 5s'],
    [3599, '59m 59s'],
    [3600, '1h'],
    [3605, '1h 5s'],
    [3660, '1h 1m'],
    [3665, '1h 1m 5s'],
    [7200, '2h'],
  ] as const) {
    expect(formatDuration(seconds)).toBe(label)
  }
})
