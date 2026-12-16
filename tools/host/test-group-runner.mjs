import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { runHostOperation } from './operation-effect.mjs'
import { snapshotProcessGroupAsyncEffect } from './process-snapshot.mjs'
import { createTestProgressTracker, formatGroupTimeoutDiagnostics } from './test-progress.mjs'

/** @param {readonly string[]} labels */
export function describeTestGroup(labels) {
  const first = labels[0] ?? 'unknown test group'
  return labels.length > 1 ? `${first} (+${labels.length - 1} files)` : first
}

/** @typedef {Omit<import('./ci-process.mjs').CiProcessOptions, 'onTimeout' | 'onChunk'> & { labels: string[], ci?: boolean, onTimeout?: (message: string) => void, stdout?: Pick<NodeJS.WriteStream, 'write'>, stderr?: Pick<NodeJS.WriteStream, 'write'>, processSnapshot?: typeof import('./test-process-options-runner.mjs').snapshotProcessGroup, now?: () => number, signal?: AbortSignal }} GroupOptions */
/** @param {GroupOptions} options */
export function runTestGroupEffect(options) {
  return Effect.gen(function* () {
    const {
      labels,
      ci = false,
      now = () => performance.now(),
      stdout = process.stdout,
      stderr = process.stderr,
      onTimeout = console.error,
      processSnapshot,
    } = options
    const started = now()
    const progress = createTestProgressTracker(labels)
    let stdoutText = ''
    let stderrText = ''
    const result = yield* runCiProcessEffect({
      ...options,
      onTimeout: undefined,
      onChunk: (stream, chunk) => {
        const text = Buffer.isBuffer(chunk) ? chunk.toString('utf8') : String(chunk)
        if (stream === 'stdout') stdoutText += text
        else stderrText += text
        progress.push(text)
        if (ci) (stream === 'stdout' ? stdout : stderr).write(chunk)
      },
      onTimeoutEffect: (child) =>
        Effect.gen(function* () {
          const snapshot = processSnapshot
            ? yield* Effect.try({
                try: () => processSnapshot(child.pid ?? 0),
                catch: () => undefined,
              }).pipe(
                Effect.catch(() =>
                  Effect.succeed({
                    available: false,
                    reason: 'process list unavailable',
                    members: [],
                    total: 0,
                  })
                )
              )
            : yield* snapshotProcessGroupAsyncEffect(child.pid ?? 0)
          yield* Effect.sync(() =>
            onTimeout(
              formatGroupTimeoutDiagnostics({
                groupFiles: labels,
                timeoutMs: options.timeoutMs,
                progress: progress.snapshot(),
                snapshot,
              })
            )
          )
        }),
    })
    return {
      labels,
      code: result.error || result.timedOut ? 1 : (result.code ?? 1),
      timedOut: result.error ? false : result.timedOut,
      output: result.error
        ? `Failed to start test runner: ${result.error.message}`
        : `${stdoutText}${stderrText}`,
      durationMs: now() - started,
    }
  })
}
/** @param {GroupOptions} options */
export const runTestGroup = (options) =>
  runHostOperation(runTestGroupEffect(options), { signal: options.signal })
