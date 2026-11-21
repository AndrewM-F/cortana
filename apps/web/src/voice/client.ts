/**
 * Cortana's voice client: in Cortana Desktop the framework voice services (`voice.*`, served by
 * the shell's voice host over the shared framework connection); in a browser the web client
 * (on-device browser dictation and platform voices).
 */
import {
  createDesktopVoiceClient,
  createWebVoiceClient,
  type VoiceClient,
} from '@adea-ai/app-framework/voice'
import { connectDesktopFramework, detectDesktopShell } from '../api/desktopTransport'
import { desktopFolderPicker, voiceTransport } from './transport'

let shared: VoiceClient | undefined

/** This window's voice client, created on first use and shared by every voice control. */
export function voiceClient(): VoiceClient {
  shared ??=
    detectDesktopShell() === 'electrobun'
      ? createDesktopVoiceClient({
          transport: voiceTransport(connectDesktopFramework),
          pickFolder: desktopFolderPicker(connectDesktopFramework),
        })
      : createWebVoiceClient()
  return shared
}
