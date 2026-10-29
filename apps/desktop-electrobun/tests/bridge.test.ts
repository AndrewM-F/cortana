import { describe, expect, test } from 'bun:test'
import { join } from 'node:path'
import { createBridgeProcess } from '../src/bun/bridge'
import { bridgeBinaryPath } from '../src/bun/bridge-binary'

const fake = [process.execPath, join(import.meta.dir, 'fixtures', 'fake-bridge.ts')]

describe('bridge process', () => {
  test('round-trips concurrent requests by id', async () => {
    const bridge = createBridgeProcess({ command: fake })
    try {
      const [first, second] = await Promise.all([
        bridge.request('echo', { value: 1 }),
        bridge.request('echo', { value: 2 }),
      ])
      expect(first).toEqual({ ok: true, value: { value: 1 } })
      expect(second).toEqual({ ok: true, value: { value: 2 } })
      expect(await bridge.request('fail')).toEqual({
        ok: false,
        error: 'settings validation failed',
      })
    } finally {
      bridge.stop()
    }
  })

  test('fails pending requests when the bridge dies and respawns on the next request', async () => {
    const logs: string[] = []
    const bridge = createBridgeProcess({ command: fake, log: (line) => logs.push(line) })
    try {
      const before = await bridge.request('pid')
      expect(await bridge.request('crash')).toEqual({
        ok: false,
        error: 'The Cortana desktop bridge stopped before replying',
      })
      const after = await bridge.request('pid')
      expect(after.ok).toBe(true)
      expect(after).not.toEqual(before)
      expect(logs).toContain('desktop bridge exited with code 3')
    } finally {
      bridge.stop()
    }
  })

  test('stops respawning after repeated crashes', async () => {
    const bridge = createBridgeProcess({ command: fake, maxRestarts: 1 })
    try {
      await bridge.request('crash')
      await bridge.request('crash')
      expect(await bridge.request('pid')).toEqual({
        ok: false,
        error:
          'The Cortana desktop bridge stopped repeatedly; try again in a minute or restart Cortana',
      })
    } finally {
      bridge.stop()
    }
  })

  test('times out a silent command and rejects oversized requests locally', async () => {
    const bridge = createBridgeProcess({ command: fake, requestTimeoutMs: 50, maxRequestBytes: 64 })
    try {
      expect(await bridge.request('hang')).toEqual({
        ok: false,
        error: 'Cortana desktop command timed out',
      })
      expect(await bridge.request('echo', { text: 'x'.repeat(100) })).toEqual({
        ok: false,
        error: 'Cortana desktop request is too large',
      })
      expect((await bridge.request('echo', {})).ok).toBe(true)
    } finally {
      bridge.stop()
    }
  })

  test('stop kills the process and refuses later requests', async () => {
    const bridge = createBridgeProcess({ command: fake })
    bridge.start()
    const pid = bridge.pid
    expect(pid).toBeNumber()
    const pending = bridge.request('hang')
    bridge.stop()
    expect(await pending).toEqual({ ok: false, error: 'The Cortana desktop bridge is shut down' })
    expect(bridge.pid).toBeUndefined()
    expect(await bridge.request('pid')).toEqual({
      ok: false,
      error: 'The Cortana desktop bridge is shut down',
    })
    // Signal 0 probes liveness; give the kill a moment to land.
    await Bun.sleep(100)
    expect(() => process.kill(pid!, 0)).toThrow()
  })

  test('reports a missing executable as a readable failure', async () => {
    const bridge = createBridgeProcess({ command: ['/nonexistent/cortana-desktop-bridge'] })
    try {
      const reply = await bridge.request('desktop_info')
      expect(reply.ok).toBe(false)
    } finally {
      bridge.stop()
    }
  })
})

describe('bridge binary location', () => {
  test('prefers the override, then the bundled copy', () => {
    expect(bridgeBinaryPath('/app', { CORTANA_DESKTOP_BRIDGE: '/dev/bridge' })).toBe('/dev/bridge')
    expect(bridgeBinaryPath('/app', {}, 'linux')).toBe('/app/bridge/cortana-desktop-bridge')
    expect(bridgeBinaryPath('/app', {}, 'win32')).toBe(
      join('/app', 'bridge', 'cortana-desktop-bridge.exe')
    )
  })
})
