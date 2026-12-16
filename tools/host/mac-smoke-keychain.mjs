import { randomBytes } from 'node:crypto'
import { mkdir } from 'node:fs/promises'
import { join } from 'node:path'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostNative, hostSync } from './operation-effect.mjs'

/** @param {string[]} args @param {NodeJS.ProcessEnv} env @param {number} timeoutMs @param {typeof runCiProcessEffect} runProcess */
function security(args, env, timeoutMs, runProcess) {
  return Effect.gen(function* () {
    let output = ''
    let bytes = 0
    const result = yield* runProcess({
      command: '/usr/bin/security',
      args,
      env,
      timeoutMs,
      onChunk: (stream, chunk) => {
        if (stream !== 'stdout') return
        bytes += chunk.length
        if (bytes > 1024 * 1024) throw new Error('Keychain command output exceeded limit')
        output += chunk.toString('utf8')
      },
    })
    return { code: result.error || result.timedOut ? null : result.code, output }
  }).pipe(Effect.catch(() => Effect.succeed({ code: null, output: '' })))
}

/** @param {string} home @param {typeof runCiProcessEffect} [runProcess] */
export function prepareMacSmokeKeychainEffect(home, runProcess = runCiProcessEffect) {
  return Effect.gen(function* () {
    const preferences = join(home, 'Library', 'Preferences')
    const keychains = join(home, 'Library', 'Keychains')
    for (const directory of [preferences, keychains])
      yield* hostNative(() => mkdir(directory, { recursive: true, mode: 0o700 }))
    const env = { ...process.env, HOME: home }
    const defaultArgs = ['default-keychain', '-d', 'user']
    if ((yield* security(defaultArgs, env, 5_000, runProcess)).code !== 1)
      return yield* hostSync(() => {
        throw new Error('Expected the macOS smoke profile to have no default Keychain')
      })
    const keychain = join(keychains, 'cortana-smoke.keychain-db')
    const password = yield* hostSync(() => randomBytes(24).toString('hex'))
    for (const args of [
      ['create-keychain', '-p', password, keychain],
      ['list-keychains', '-d', 'user', '-s', keychain],
      [...defaultArgs, '-s', keychain],
      ['unlock-keychain', '-p', password, keychain],
    ]) {
      if ((yield* security(args, env, 5_000, runProcess)).code !== 0)
        return yield* hostSync(() => {
          throw new Error('Could not provision the macOS smoke Keychain')
        })
    }
    const result = yield* security(defaultArgs, env, 5_000, runProcess)
    if (result.code !== 0 || result.output.trim() !== `"${keychain}"`)
      return yield* hostSync(() => {
        throw new Error('The macOS smoke profile did not select its disposable Keychain')
      })
  })
}

/** @param {NodeJS.ProcessEnv} env @param {typeof runCiProcessEffect} [runProcess] */
export function macDefaultKeychainEffect(env, runProcess = runCiProcessEffect) {
  return security(['default-keychain', '-d', 'user'], env, 2_000, runProcess).pipe(
    Effect.map((result) =>
      result.code === null ? 'inconclusive' : result.code === 0 ? 'available' : 'unavailable'
    )
  )
}
