/**
 * The search field's dictation button over this window's shared voice client. The shell loads it
 * lazily, so the framework voice layer stays out of the startup chunk.
 */
import { DictationButton, type DictationButtonProps } from '@adea-ai/app-framework/voice'
import { voiceClient } from './client'

export function SearchDictationButton(props: Omit<DictationButtonProps, 'client'>) {
  return <DictationButton client={voiceClient()} {...props} />
}
