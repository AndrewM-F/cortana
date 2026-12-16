import { readHostBytes } from './operation-effect.mjs'
import { createHash } from 'node:crypto'
import { lstat, realpath } from 'node:fs/promises'
import { join } from 'node:path'
import { Effect } from 'effect'
import { hostedDesktopIdentity } from './hosted-desktop-build.mjs'
import { hostNative, hostSync, runHostOperation } from './operation-effect.mjs'

export const intelVoiceLockHash = '4646849b4dad0f4bde533f529996cef4bc88395c2ed73ac34176e700a7bda85b'
/** @typedef {{release: boolean, env?: NodeJS.ProcessEnv, host?: {platform: string, arch: string}, signal?: AbortSignal}} VoiceOptions */

/** @param {VoiceOptions} options */
export function hostedIntelVoiceInputsEffect(options) {
  const { release, env = process.env, host = process } = options
  return Effect.gen(function* () {
    if (!release || env.GITHUB_ACTIONS !== 'true' || env.DESKTOP_PLATFORM !== 'macos-x64')
      return undefined
    yield* hostSync(() => hostedDesktopIdentity(env, host))
    if (!env.RUNNER_TEMP)
      return yield* hostSync(() => {
        throw new Error('Missing private runner scratch for Intel Voice')
      })
    const input = join(
      yield* hostNative(() => realpath(/** @type {string} */ (env.RUNNER_TEMP))),
      'cortana-intel-voice',
      'verified'
    )
    const file = join(input, 'voice-helpers.lock.json')
    const cache = join(input, 'cache')
    const inputInfo = yield* hostNative(() => lstat(input))
    if (
      !inputInfo.isDirectory() ||
      (inputInfo.mode & 0o077) !== 0 ||
      (yield* hostNative(() => realpath(input))) !== input
    )
      return yield* hostSync(() => {
        throw new Error('Missing independently verified Intel Voice lock and cache')
      })
    const fileInfo = yield* hostNative(() => lstat(file))
    if (
      !fileInfo.isFile() ||
      fileInfo.size > 16384 ||
      !(yield* hostNative(() => lstat(cache))).isDirectory()
    )
      return yield* hostSync(() => {
        throw new Error('Missing independently verified Intel Voice lock and cache')
      })
    const data = yield* hostNative((signal) => readHostBytes(file, signal))
    if (createHash('sha256').update(data).digest('hex') !== intelVoiceLockHash)
      return yield* hostSync(() => {
        throw new Error('Missing independently verified Intel Voice lock and cache')
      })
    return { appRoot: input, cacheDir: cache }
  })
}

/** @param {VoiceOptions} options */
export function runHostedIntelVoiceInputs(options) {
  return runHostOperation(hostedIntelVoiceInputsEffect(options), { signal: options.signal })
}
