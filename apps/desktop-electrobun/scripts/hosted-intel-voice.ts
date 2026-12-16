import { createHash } from 'node:crypto'
import { lstatSync, readFileSync, realpathSync } from 'node:fs'
import { join } from 'node:path'
import { hostedDesktopIdentity } from '../../../scripts/release/hosted-desktop-build.mjs'
import {
  intelVoiceLockHash,
  runHostedIntelVoiceInputs,
} from '../../../tools/host/hosted-intel-voice.mjs'

export function hostedIntelVoiceInputsAsync(options: {
  release: boolean
  env?: NodeJS.ProcessEnv
  host?: { platform: string; arch: string }
  signal?: AbortSignal
}) {
  return runHostedIntelVoiceInputs(options)
}

// Other targets and local modes keep the tracked Voice lock and existing build behavior.
export function hostedIntelVoiceInputs({
  release,
  env = process.env,
  host = process,
}: {
  release: boolean
  env?: NodeJS.ProcessEnv
  host?: { platform: string; arch: string }
}) {
  if (!release || env.GITHUB_ACTIONS !== 'true' || env.DESKTOP_PLATFORM !== 'macos-x64')
    return undefined
  hostedDesktopIdentity(env, host)
  if (!env.RUNNER_TEMP) throw new Error('Missing private runner scratch for Intel Voice')
  const input = join(realpathSync(env.RUNNER_TEMP), 'cortana-intel-voice', 'verified')
  const file = join(input, 'voice-helpers.lock.json')
  const cache = join(input, 'cache')
  if (
    !lstatSync(input).isDirectory() ||
    (lstatSync(input).mode & 0o077) !== 0 ||
    realpathSync(input) !== input ||
    !lstatSync(file).isFile() ||
    lstatSync(file).size > 16384 ||
    !lstatSync(cache).isDirectory() ||
    createHash('sha256').update(readFileSync(file)).digest('hex') !== intelVoiceLockHash
  )
    throw new Error('Missing independently verified Intel Voice lock and cache')
  return { appRoot: input, cacheDir: cache }
}
