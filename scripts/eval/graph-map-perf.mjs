#!/usr/bin/env node
// Knowledge > Graph > Map frame check for #198: page the synthetic 10k-node
// graph (`?demo=graph-scale`) into the map, throttle the CPU 4x through the
// Chrome DevTools protocol, and record frame intervals and long tasks while
// the layout settles and while the viewer pans and zooms.
//
// Usage:
//   node scripts/eval/graph-map-perf.mjs [--headed] [--base-url URL] [--throttle 4]
//     [--max-p95-ms 50] [--max-long-task-ms 200] [--evidence-dir DIR]
//
// Without --base-url it starts the Vite dev server on 127.0.0.1:4184.
// Use --headed on a real machine so the canvas rasterizes on the GPU; headless
// containers use software raster and are not the acceptance environment.

import { spawn } from 'node:child_process'
import { mkdirSync, writeFileSync } from 'node:fs'
import { arch, cpus, platform, release } from 'node:os'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { parseArgs } from 'node:util'

import { chromium } from 'playwright'

import { stopDetachedChild } from '../ci/detached-child.mjs'

const ROOT = resolve(fileURLToPath(new URL('../..', import.meta.url)))
const PORT = 4184
const TARGET_NODES = 10_000

const round = (value) => Math.round(value * 10) / 10

export function summarizeFrames(intervals) {
  const sorted = intervals.toSorted((left, right) => left - right)
  const at = (fraction) =>
    sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(fraction * sorted.length))] : 0
  return {
    frames: sorted.length,
    p50_ms: round(at(0.5)),
    p95_ms: round(at(0.95)),
    max_ms: round(sorted.at(-1) ?? 0),
  }
}

export function judge(phases, limits) {
  const failures = []
  for (const [name, phase] of Object.entries(phases)) {
    if (phase.frames.frames === 0) failures.push(`${name}: no frames recorded`)
    if (phase.frames.p95_ms > limits.maxP95Ms) {
      failures.push(`${name}: frame p95 ${phase.frames.p95_ms}ms > ${limits.maxP95Ms}ms`)
    }
    if (phase.longest_task_ms > limits.maxLongTaskMs) {
      failures.push(`${name}: long task ${phase.longest_task_ms}ms > ${limits.maxLongTaskMs}ms`)
    }
  }
  return failures
}

async function waitForServer(url, timeoutMs = 60_000) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    try {
      if ((await fetch(url)).ok) return
    } catch {
      // Keep polling until Vite accepts connections.
    }
    await new Promise((resolveWait) => setTimeout(resolveWait, 200))
  }
  throw new Error('web server did not become ready')
}

// Record rAF intervals and long tasks in the page for `durationMs` while
// `action` runs alongside.
async function measure(page, durationMs, action = async () => {}) {
  await page.evaluate(() => {
    const state = { intervals: [], longTasks: [], last: 0, running: true }
    globalThis.cortanaGraphPerf = state
    try {
      state.observer = new PerformanceObserver((list) => {
        for (const entry of list.getEntries()) state.longTasks.push(entry.duration)
      })
      state.observer.observe({ type: 'longtask', buffered: false })
    } catch {
      state.observer = null
    }
    const tick = (now) => {
      if (state.last) state.intervals.push(now - state.last)
      state.last = now
      if (state.running) requestAnimationFrame(tick)
    }
    requestAnimationFrame(tick)
  })
  await Promise.all([action(), new Promise((resolveWait) => setTimeout(resolveWait, durationMs))])
  const raw = await page.evaluate(() => {
    const state = globalThis.cortanaGraphPerf
    state.running = false
    state.observer?.disconnect()
    return { intervals: state.intervals, longTasks: state.longTasks }
  })
  return {
    frames: summarizeFrames(raw.intervals),
    long_tasks: raw.longTasks.length,
    longest_task_ms: Math.round(Math.max(0, ...raw.longTasks)),
  }
}

async function mapNodeCount(page) {
  const count = await page
    .locator('canvas[data-node-count]')
    .first()
    .getAttribute('data-node-count')
  return Number(count ?? 0)
}

async function run() {
  const { values } = parseArgs({
    options: {
      headed: { type: 'boolean', default: false },
      'base-url': { type: 'string' },
      throttle: { type: 'string', default: '4' },
      'max-p95-ms': { type: 'string', default: '50' },
      'max-long-task-ms': { type: 'string', default: '200' },
      'evidence-dir': { type: 'string', default: 'artifacts/graph-map-perf' },
    },
  })
  const throttle = Number(values.throttle)
  const limits = {
    maxP95Ms: Number(values['max-p95-ms']),
    maxLongTaskMs: Number(values['max-long-task-ms']),
  }
  const base = values['base-url'] || `http://127.0.0.1:${PORT}/`
  const url = new URL('?demo=graph-scale', base).toString()
  const evidenceDirectory = resolve(ROOT, values['evidence-dir'])
  mkdirSync(evidenceDirectory, { recursive: true })

  const server = values['base-url']
    ? null
    : spawn(
        'bun',
        ['run', '--cwd', 'apps/web', 'dev', '--', '--host', '127.0.0.1', '--port', String(PORT)],
        { cwd: ROOT, detached: true, stdio: 'ignore' }
      )
  let browser
  try {
    await waitForServer(url)
    browser = await chromium.launch({ headless: !values.headed })
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } })
    const page = await context.newPage()
    const consoleErrors = []
    page.on('console', (message) => {
      if (message.type() === 'error') consoleErrors.push(message.text().slice(0, 500))
    })
    await page.goto(url, { waitUntil: 'networkidle' })
    await page.getByRole('button', { name: 'Graph', exact: true }).click()
    await page.getByRole('button', { name: 'Map layout' }).click()
    await page.locator('canvas[data-node-count]').first().waitFor()

    // Page the whole graph in, one "Load more nodes" click per page.
    const loadMore = page.getByRole('button', { name: 'Load more nodes' })
    const pagingStartedAt = Date.now()
    let loaded = await mapNodeCount(page)
    while (loaded < TARGET_NODES) {
      await loadMore.click({ timeout: 30_000 })
      const before = loaded
      const deadline = Date.now() + 30_000
      while ((loaded = await mapNodeCount(page)) === before) {
        if (Date.now() > deadline) throw new Error(`map stopped growing at ${loaded} nodes`)
        await page.waitForTimeout(50)
      }
    }
    const pagingMs = Date.now() - pagingStartedAt
    const nodes = await mapNodeCount(page)

    const cdp = await context.newCDPSession(page)
    await cdp.send('Emulation.setCPUThrottlingRate', { rate: throttle })
    const canvas = page.locator('canvas').first()
    const box = await canvas.boundingBox()
    if (!box) throw new Error('graph map canvas has no layout box')
    const centerX = box.x + box.width / 2
    const centerY = box.y + box.height / 2

    const phases = {}
    phases.settle = await measure(page, 5_000)
    phases.pan_zoom = await measure(page, 5_000, async () => {
      await page.mouse.move(centerX, centerY)
      await page.mouse.down()
      for (let step = 0; step < 40; step += 1) {
        await page.mouse.move(
          centerX + Math.sin(step / 4) * 200,
          centerY + Math.cos(step / 4) * 120
        )
      }
      await page.mouse.up()
      for (let step = 0; step < 20; step += 1) {
        await page.mouse.wheel(0, step < 10 ? -120 : 120)
      }
    })
    await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 })
    await page.screenshot({ path: resolve(evidenceDirectory, 'graph-map-10k.png') })

    const failures = judge(phases, limits)
    if (nodes < TARGET_NODES) failures.push(`map shows ${nodes} nodes, expected ${TARGET_NODES}`)
    if (consoleErrors.length) failures.push(`console errors: ${consoleErrors.length}`)
    const receipt = {
      check: 'cortana#198 graph map 10k nodes at 4x CPU throttle',
      verdict: failures.length ? 'fail' : 'pass',
      failures,
      nodes,
      paging_ms: pagingMs,
      throttle,
      limits,
      headed: values.headed,
      browser: browser.version(),
      host: { platform: platform(), release: release(), arch: arch(), cpu: cpus()[0]?.model },
      phases,
      console_errors: consoleErrors,
      recorded_at: new Date().toISOString(),
    }
    writeFileSync(
      resolve(evidenceDirectory, 'graph-map-perf.json'),
      `${JSON.stringify(receipt, null, 2)}\n`
    )
    console.log(JSON.stringify(receipt, null, 2))
    if (failures.length) process.exitCode = 1
  } finally {
    await browser?.close()
    if (server) await stopDetachedChild(server)
  }
}

if (import.meta.main ?? process.argv[1] === fileURLToPath(import.meta.url)) {
  run().catch((error) => {
    console.error(error)
    process.exit(1)
  })
}
