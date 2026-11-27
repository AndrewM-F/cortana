import { expect, test } from 'bun:test'

import { judge, summarizeFrames } from './graph-map-perf.mjs'

test('frame summary reports nearest-rank percentiles', () => {
  const intervals = Array.from({ length: 100 }, (_, index) => (index < 95 ? 16.7 : 120))
  expect(summarizeFrames(intervals)).toEqual({
    frames: 100,
    p50_ms: 16.7,
    p95_ms: 120,
    max_ms: 120,
  })
  expect(summarizeFrames([])).toEqual({ frames: 0, p50_ms: 0, p95_ms: 0, max_ms: 0 })
})

test('judge names each phase over the frame or long-task limit', () => {
  const smooth = {
    frames: { frames: 300, p50_ms: 16.7, p95_ms: 20, max_ms: 40 },
    longest_task_ms: 60,
  }
  const janky = {
    frames: { frames: 120, p50_ms: 16.7, p95_ms: 90, max_ms: 400 },
    longest_task_ms: 400,
  }
  const limits = { maxP95Ms: 50, maxLongTaskMs: 200 }
  expect(judge({ settle: smooth, pan_zoom: smooth }, limits)).toEqual([])
  expect(judge({ settle: smooth, pan_zoom: janky }, limits)).toEqual([
    'pan_zoom: frame p95 90ms > 50ms',
    'pan_zoom: long task 400ms > 200ms',
  ])
  expect(judge({ settle: { frames: summarizeFrames([]), longest_task_ms: 0 } }, limits)).toEqual([
    'settle: no frames recorded',
  ])
})
