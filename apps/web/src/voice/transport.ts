/** The voice services' transport over the framework desktop client Cortana Desktop provides. */
import type { VoiceTransport } from '@adea-ai/app-framework/voice'
import type { FrameworkServiceClient } from '../api/desktopTransport'

/** An error carrying the shell's typed code, which the voice client turns into a `VoiceError`. */
class VoiceTransportError extends Error {
  readonly code: string
  constructor(code: string, message: string) {
    super(message)
    this.name = 'VoiceTransportError'
    this.code = code
  }
}

/**
 * Invokes a `voice.*` service: a service error keeps its typed code and message; any other
 * failure (the service is missing, refused or broke) is `unavailable`.
 */
export function voiceTransport(connect: () => Promise<FrameworkServiceClient>): VoiceTransport {
  return {
    async invoke(name, input) {
      const result = await (await connect()).invoke(name, input)
      if (result.ok) return result.value
      if (result.code === 'service_error')
        throw new VoiceTransportError(result.error.code, result.error.message)
      throw new VoiceTransportError('unavailable', `Voice is unavailable (${result.code}).`)
    },
  }
}

/** The shell's folder picker, for a speech-model folder; undefined when the person cancels. */
export function desktopFolderPicker(connect: () => Promise<FrameworkServiceClient>) {
  return async (): Promise<string | undefined> => {
    const result = await (await connect()).invoke('desktop_path_pick', { kind: 'directory' })
    if (!result.ok)
      throw new Error(
        result.code === 'service_error' ? result.error.message : 'The folder picker failed'
      )
    return typeof result.value === 'string' && result.value ? result.value : undefined
  }
}
