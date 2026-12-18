import { Effect } from 'effect'
import { hostNative, hostSync, runHostOperation } from './operation-effect.ts'

export function findCargoExecutable(
  readInput: (signal: AbortSignal) => Promise<string>,
  signal?: AbortSignal
) {
  const program = Effect.gen(function* () {
    const text = yield* hostNative(readInput)
    return yield* hostSync(() => {
      let executable = ''
      for (const line of text.split('\n')) {
        if (!line.startsWith('{')) continue
        const message = JSON.parse(line)
        if (
          message.reason === 'compiler-artifact' &&
          message.target?.name === 'cortana' &&
          message.target.kind?.includes('bin') &&
          message.executable
        )
          executable = message.executable
      }
      if (!executable) throw new Error('cargo reported no cortana executable')
      return executable
    })
  })
  return runHostOperation(program, { signal })
}
