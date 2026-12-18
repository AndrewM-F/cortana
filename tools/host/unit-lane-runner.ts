import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.ts'
import { runHostOperation } from './operation-effect.ts'
import type { CiProcessOptions } from './ci-process.ts'
export { signalTree } from './ci-process.ts'

export function replayBufferedOutput(
  result: { output?: string; streamed?: boolean },
  target: Pick<NodeJS.WriteStream, 'write'> = process.stdout
) {
  if (result.output && !result.streamed) target.write(result.output)
}
type LaneOptions = Omit<CiProcessOptions, 'onTimeout' | 'onChunk'> & {
  name: string
  ci?: boolean
  onTimeout?: (message: string) => void
  stdout?: Pick<NodeJS.WriteStream, 'write'>
  stderr?: Pick<NodeJS.WriteStream, 'write'>
  now?: () => number
  signal?: AbortSignal
}
export function runUnitLaneEffect(options: LaneOptions) {
  return Effect.gen(function* () {
    const {
      name,
      command,
      timeoutMs,
      ci = false,
      now = () => performance.now(),
      stdout = process.stdout,
      stderr = process.stderr,
      onTimeout = console.error,
    } = options
    const startedAt = now()
    let output = ''
    const result = yield* runCiProcessEffect({
      ...options,
      onChunk: (stream, chunk) => {
        output += chunk
        if (ci) (stream === 'stdout' ? stdout : stderr).write(chunk)
      },
      onTimeout: () => {
        const progress = ci
          ? 'partial output was streamed as it arrived'
          : 'partial output will be shown when the remaining lanes settle'
        onTimeout(
          `[unit-lane] ${name} exceeded ${(timeoutMs / 1000).toFixed(0)}s; killing it — ${progress}`
        )
      },
    })
    return {
      name,
      code: result.error || result.timedOut ? 1 : (result.code ?? 1),
      timedOut: result.error ? false : result.timedOut,
      output: result.error ? `failed to start ${command}: ${result.error.message}` : output,
      streamed: result.error ? false : ci,
      durationMs: now() - startedAt,
    }
  })
}
export const runUnitLane = (options: LaneOptions) =>
  runHostOperation(runUnitLaneEffect(options), { signal: options.signal })
