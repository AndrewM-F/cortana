/**
 * Cortana's speech: the framework voice host over the pinned Voice helpers scripts/stage.ts
 * stages (voice-helpers.lock.json) and electrobun.config.ts copies to `Resources/app/voice-helpers`.
 * The `voice.*` services are registered in the framework service registry, not the bridge.
 */
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { createVoiceHost, registerVoiceServices } from '@adea-ai/app-framework/voice-host'
import { resolveVoiceHelperPaths } from '@adea-ai/app-framework/voice-build'
import type { createServiceRegistry } from '@adea-ai/app-framework/service-registry'

/**
 * Where the staged helpers are: beside the packaged bundle (`Resources/app/voice-helpers`, i.e.
 * `../voice-helpers` from the host entry), or, for a shell run from source, the stage directory
 * `apps/desktop-electrobun/build/voice-helpers`.
 */
export function voiceHelpersDir(
  entryDirectory: string,
  exists: (path: string) => boolean = existsSync
): string {
  const packaged = join(entryDirectory, '..', 'voice-helpers')
  if (exists(packaged)) return packaged
  return join(entryDirectory, '..', '..', 'build', 'voice-helpers')
}

/** Creates the voice host and registers its services; returns the host for shutdown. */
export function startVoice(options: {
  entryDirectory: string
  services: ReturnType<typeof createServiceRegistry<string>>
  authorize: (principal: string) => boolean
  log?: (message: string) => void
}) {
  const paths = resolveVoiceHelperPaths(voiceHelpersDir(options.entryDirectory))
  const host = createVoiceHost({
    helpers: { voice: paths.voice, transcribe: paths.transcribe, tts: paths.tts },
    ...(options.log ? { log: options.log } : {}),
  })
  if (paths.unavailable) options.log?.(`voice unavailable in this build: ${paths.unavailable}`)
  registerVoiceServices({
    services: options.services,
    host,
    authorize: (principal) => options.authorize(principal),
  })
  return host
}
