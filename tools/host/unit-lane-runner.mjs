import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { runHostOperation } from './operation-effect.mjs'
export { signalTree } from './ci-process.mjs'

/** @param {{output?: string, streamed?: boolean}} result @param {Pick<NodeJS.WriteStream, 'write'>} [target] */
export function replayBufferedOutput(result, target = process.stdout) {
  if (result.output && !result.streamed) target.write(result.output)
}
/** @typedef {Omit<import('./ci-process.mjs').CiProcessOptions, 'onTimeout' | 'onChunk'> & {name: string, ci?: boolean, onTimeout?: (message: string) => void, stdout?: Pick<NodeJS.WriteStream, 'write'>, stderr?: Pick<NodeJS.WriteStream, 'write'>, now?: () => number, signal?: AbortSignal}} LaneOptions */
/** @param {LaneOptions} options */
export function runUnitLaneEffect(options) {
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
/** @param {LaneOptions} options */
export const runUnitLane = (options) =>
  runHostOperation(runUnitLaneEffect(options), { signal: options.signal })
