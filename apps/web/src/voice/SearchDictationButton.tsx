/**
 * The search field's dictation button over this window's shared voice client. The shell loads it
 * lazily, so the framework voice layer stays out of the startup chunk.
 */
import {
  createDictation,
  DictationButton,
  type Dictation,
  type DictationButtonProps,
  type DictationCallbacks,
} from '@adea-ai/app-framework/voice'
import { createEffect, flush, onCleanup, untrack } from 'solid-js'
import { voiceClient } from './client'

export type SearchDictationButtonProps = Pick<DictationButtonProps, 'disabled' | 'size'> & {
  /** The search text now. */
  query: string
  /** Whether that text is still being written: words go after it, but replace a past search. */
  draft: boolean
  /** The search text with what was heard so far. */
  onText(text: string, final: boolean): void
  /** The search text as it was, when the dictation was dropped or heard nothing. */
  onRestore(text: string, draft: boolean): void
  /** The search text to submit, when the person chose to send after dictating. */
  onFinal?(text: string): void
}

function withDictated(typed: string, words: string): string {
  return typed.trim() ? `${typed.trimEnd()} ${words}` : words
}

/**
 * A dictation that writes into the search text: each result replaces the previous one after the
 * draft as it stood at the start. Cancelled or failed, it puts the text back. An edit made while
 * it listens wins, and nothing arrives once it is cancelled or the search has closed.
 */
function createSearchDictation(props: SearchDictationButtonProps): Dictation {
  const dictation = createDictation(voiceClient())
  let closed = false
  let cancelled = false
  onCleanup(() => {
    closed = true
  })
  // Partials can arrive several to a turn, so commit the last write before reading the text.
  const query = () => {
    flush()
    return untrack(() => props.query)
  }
  const start = async (callbacks: DictationCallbacks = {}) => {
    if (dictation.state() !== 'idle') return undefined
    cancelled = false
    const before = query()
    const draft = untrack(() => props.draft)
    let shown = before
    let heard = false
    const dropped = () => closed || cancelled
    const text = await dictation.start({
      onText: (transcript, final) => {
        if (dropped() || query() !== shown) return
        const words = transcript.trim()
        heard = final && Boolean(words)
        if (!words) return
        shown = withDictated(draft ? before : '', words)
        callbacks.onText?.(shown, final)
      },
      onFinal: () => {
        if (!dropped() && heard) callbacks.onFinal?.(shown)
      },
    })
    if (!closed && !heard && shown !== before && query() === shown) props.onRestore(before, draft)
    return text
  }
  const cancel = () => {
    cancelled = true
    return dictation.cancel()
  }
  return { ...dictation, start, cancel }
}

export function SearchDictationButton(props: SearchDictationButtonProps) {
  const dictation = createSearchDictation(props)
  // Escape stops the dictation first and the search menu on the next press. The menu listens on
  // the document before the button does, so take the key while it is captured.
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing) return
    event.preventDefault()
    void dictation.cancel()
  }
  createEffect(
    () => dictation.state() !== 'idle',
    (active) => {
      if (!active) return
      document.addEventListener('keydown', onKeyDown, true)
      return () => document.removeEventListener('keydown', onKeyDown, true)
    }
  )
  return (
    <DictationButton
      dictation={dictation}
      client={voiceClient()}
      size={props.size}
      disabled={props.disabled}
      onText={(text, final) => props.onText(text, final)}
      onFinal={(text) => props.onFinal?.(text)}
    />
  )
}
