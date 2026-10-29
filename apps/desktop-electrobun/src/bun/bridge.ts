/**
 * Host side of the cortana-desktop-bridge stdio protocol
 * (apps/desktop/core/src/bridge.rs): one `{id, command, args}` JSON line per
 * request on the bridge's stdin, one `{id, ok, value | error}` line per reply
 * on its stdout.
 *
 * The host owns the process: it is spawned on first use (or `start()`),
 * respawned after an unexpected exit at most `maxRestarts` times per
 * `restartWindowMs`, and killed by `stop()`. The bridge also exits on its own
 * when the host's end of stdin closes, so it cannot outlive a crashed host.
 *
 * `request()` never throws: transport failures resolve as `{ok: false}` with a
 * readable message, the same shape as a command error, so the renderer shows
 * one kind of failure.
 */

export type BridgeReply = { ok: true; value: unknown } | { ok: false; error: string }

export type BridgeOptions = {
  /** Executable and arguments, e.g. `[path, '--desktop-version', '1.2.3']`. */
  command: readonly string[]
  env?: Record<string, string | undefined>
  /** Default 30 s: settings writes take a file lock. */
  requestTimeoutMs?: number
  /** Default 1 MiB, the bridge's own request limit. */
  maxRequestBytes?: number
  /** Default 8 MiB plus framing, the bridge's own reply limit. */
  maxReplyBytes?: number
  /** Default 3 respawns per `restartWindowMs` (default 60 s). */
  maxRestarts?: number
  restartWindowMs?: number
  /** Receives bridge stderr lines and lifecycle notes. */
  log?: (line: string) => void
}

type Pending = {
  resolve(reply: BridgeReply): void
  timer: ReturnType<typeof setTimeout>
}

type Running = {
  process: Bun.Subprocess<'pipe', 'pipe', 'pipe'>
  pending: Map<number, Pending>
}

const MAX_REQUEST_ID = Number.MAX_SAFE_INTEGER

export function createBridgeProcess(options: BridgeOptions) {
  if (!Array.isArray(options.command) || options.command.length === 0)
    throw new Error('Invalid desktop bridge command')
  const requestTimeoutMs = options.requestTimeoutMs ?? 30_000
  const maxRequestBytes = options.maxRequestBytes ?? 1024 * 1024
  const maxReplyBytes = options.maxReplyBytes ?? 8 * 1024 * 1024 + 1024
  const maxRestarts = options.maxRestarts ?? 3
  const restartWindowMs = options.restartWindowMs ?? 60_000
  const log = options.log ?? (() => {})
  const encoder = new TextEncoder()

  let running: Running | undefined
  let stopped = false
  let nextId = 1
  let spawns: number[] = []

  function failAll(state: Running, error: string) {
    for (const [id, pending] of state.pending) {
      clearTimeout(pending.timer)
      state.pending.delete(id)
      pending.resolve({ ok: false, error })
    }
  }

  function spawn(): Running | string {
    const now = performance.now()
    spawns = spawns.filter((at) => now - at < restartWindowMs)
    // The first spawn is not a restart.
    if (spawns.length > maxRestarts)
      return 'The Cortana desktop bridge stopped repeatedly; try again in a minute or restart Cortana'
    spawns.push(now)
    let process: Running['process']
    try {
      process = Bun.spawn({
        cmd: [...options.command],
        env: options.env ?? Bun.env,
        stdin: 'pipe',
        stdout: 'pipe',
        stderr: 'pipe',
      })
    } catch (error) {
      log(`desktop bridge failed to start: ${String(error)}`)
      return 'The Cortana desktop bridge could not be started'
    }
    const state: Running = { process, pending: new Map() }
    void readReplies(state)
    void readLog(process.stderr)
    void process.exited.then((code) => {
      if (running === state) running = undefined
      if (!stopped) log(`desktop bridge exited with code ${code}`)
      failAll(state, 'The Cortana desktop bridge stopped before replying')
      return null
    })
    return state
  }

  async function readReplies(state: Running) {
    const decoder = new TextDecoder()
    let buffer = ''
    try {
      for await (const chunk of state.process.stdout) {
        buffer += decoder.decode(chunk, { stream: true })
        let newline: number
        while ((newline = buffer.indexOf('\n')) !== -1) {
          const line = buffer.slice(0, newline)
          buffer = buffer.slice(newline + 1)
          if (line.trim()) deliver(state, line)
        }
        if (buffer.length > maxReplyBytes) {
          log('desktop bridge reply exceeded the host limit; restarting the bridge')
          state.process.kill()
          failAll(state, 'The Cortana desktop bridge sent an oversized reply')
          return
        }
      }
    } catch (error) {
      log(`desktop bridge stdout failed: ${String(error)}`)
    }
  }

  function deliver(state: Running, line: string) {
    let reply: unknown
    try {
      reply = JSON.parse(line)
    } catch {
      log('desktop bridge wrote a non-JSON line')
      return
    }
    if (typeof reply !== 'object' || reply === null) return
    const record = reply as Record<string, unknown>
    if (typeof record.id !== 'number') {
      log(`desktop bridge rejected a request: ${String(record.error)}`)
      return
    }
    const pending = state.pending.get(record.id)
    if (!pending) return
    state.pending.delete(record.id)
    clearTimeout(pending.timer)
    if (record.ok === true) pending.resolve({ ok: true, value: record.value ?? null })
    else
      pending.resolve({
        ok: false,
        error:
          typeof record.error === 'string' && record.error
            ? record.error
            : 'Cortana desktop command failed',
      })
  }

  async function readLog(stream: ReadableStream<Uint8Array>) {
    const decoder = new TextDecoder()
    let buffer = ''
    try {
      for await (const chunk of stream) {
        buffer += decoder.decode(chunk, { stream: true })
        const lines = buffer.split('\n')
        buffer = lines.pop() ?? ''
        // Bound what a misbehaving bridge can make the host retain.
        if (buffer.length > 64 * 1024) buffer = ''
        for (const line of lines) if (line.trim()) log(`desktop bridge: ${line.slice(0, 4096)}`)
      }
    } catch {
      /* stderr closes with the process */
    }
  }

  function ensure(): Running | string {
    if (stopped) return 'The Cortana desktop bridge is shut down'
    if (running) return running
    const state = spawn()
    if (typeof state !== 'string') running = state
    return state
  }

  return {
    /** Spawn the bridge now instead of on first request. */
    start(): void {
      const state = ensure()
      if (typeof state === 'string') log(state)
    },
    request(command: string, args: Record<string, unknown> = {}): Promise<BridgeReply> {
      const state = ensure()
      if (typeof state === 'string') return Promise.resolve({ ok: false, error: state })
      if (nextId > MAX_REQUEST_ID) nextId = 1
      const id = nextId++
      const line = JSON.stringify({ id, command, args }) + '\n'
      if (encoder.encode(line).byteLength - 1 > maxRequestBytes)
        return Promise.resolve({ ok: false, error: 'Cortana desktop request is too large' })
      return new Promise<BridgeReply>((resolve) => {
        const timer = setTimeout(() => {
          if (state.pending.delete(id))
            resolve({ ok: false, error: 'Cortana desktop command timed out' })
        }, requestTimeoutMs)
        state.pending.set(id, { resolve, timer })
        try {
          state.process.stdin.write(line)
          void state.process.stdin.flush()
        } catch {
          state.pending.delete(id)
          clearTimeout(timer)
          resolve({ ok: false, error: 'The Cortana desktop bridge is not accepting requests' })
        }
      })
    },
    /** Kill the bridge and fail outstanding requests; no further respawns. */
    stop(): void {
      stopped = true
      const state = running
      running = undefined
      if (!state) return
      failAll(state, 'The Cortana desktop bridge is shut down')
      try {
        void state.process.stdin.end()
      } catch {
        /* already closed */
      }
      state.process.kill()
    },
    get pid(): number | undefined {
      return running?.process.pid
    },
  }
}

export type BridgeProcess = ReturnType<typeof createBridgeProcess>
