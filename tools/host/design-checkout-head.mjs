import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostSync, runHostOperation } from './operation-effect.mjs'

/** @param {string} cwd @param {AbortSignal} [signal] */
export function designCheckoutHead(cwd, signal) {
  const program = Effect.gen(function* () {
    /** @type {Buffer[]} */
    const output = []
    /** @type {Buffer[]} */
    const errors = []
    let size = 0
    const result = yield* runCiProcessEffect({
      command: 'git',
      args: ['rev-parse', 'HEAD'],
      cwd,
      env: process.env,
      timeoutMs: Infinity,
      onChunk: (stream, chunk) => {
        size += chunk.length
        if (size > 1024 * 1024) throw new Error('Git checkout output exceeded its limit')
        ;(stream === 'stdout' ? output : errors).push(chunk)
      },
    })
    return yield* hostSync(() => {
      if (result.error) throw result.error
      if (result.code !== 0)
        throw new Error(
          `Could not read checkout HEAD: ${Buffer.concat(errors).toString('utf8').trim()}`
        )
      return Buffer.concat(output).toString('utf8').trim()
    })
  })
  return runHostOperation(program, { signal })
}
