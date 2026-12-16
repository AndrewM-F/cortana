import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostSync, runHostOperation } from './operation-effect.mjs'

/** @param {string} executable @param {AbortSignal} [signal] */
export function verifyMlxHandshake(executable, signal) {
  const program = Effect.gen(function* () {
    /** @type {Record<'stdout' | 'stderr', Buffer[]>} */
    const chunks = { stdout: [], stderr: [] }
    const sizes = { stdout: 0, stderr: 0 }
    const result = yield* runCiProcessEffect({
      command: executable,
      args: [],
      timeoutMs: 30_000,
      onChunk(stream, chunk) {
        sizes[stream] += chunk.length
        if (sizes[stream] > 4096) throw new Error('MLX handshake output exceeded its limit')
        chunks[stream].push(chunk)
      },
    })
    yield* hostSync(() => {
      if (
        result.error ||
        result.timedOut ||
        result.code !== 2 ||
        sizes.stdout !== 0 ||
        Buffer.concat(chunks.stderr).toString('utf8').trim() !==
          '{"ok":false,"error":"INVALID_ARGUMENTS"}'
      )
        throw new Error('Native MLX argument handshake did not reach the staged executable')
    })
  })
  return runHostOperation(program, { signal })
}
