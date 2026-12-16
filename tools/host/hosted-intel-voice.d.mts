type VoiceOptions = {
  release: boolean
  env?: NodeJS.ProcessEnv
  host?: { platform: string; arch: string }
  signal?: AbortSignal
}
export function runHostedIntelVoiceInputs(
  options: VoiceOptions
): Promise<{ appRoot: string; cacheDir: string } | undefined>
import type { Effect } from 'effect'
import type { HostOperationFailure } from './operation-effect.mjs'

export const intelVoiceLockHash: string

export function hostedIntelVoiceInputsEffect(
  options: VoiceOptions
): Effect.Effect<{ appRoot: string; cacheDir: string } | undefined, HostOperationFailure>
