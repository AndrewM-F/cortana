import { createLatestAction } from '@adea-ai/ui/lib/async-action'
import { COPIED_FEEDBACK_MS, writeClipboardText } from '@adea-ai/ui/lib/clipboard'
import { createEffect, createMemo, createSignal, onCleanup } from 'solid-js'

const COPY_FAILED = 'Copy failed. Select the text and copy it.'

/**
 * A copy control for a changing value. Only the newest attempt reports, and its
 * "Copied" or error clears as soon as the value changes. ui's `createCopyFeedback`
 * reports every attempt in the order it settles, so it cannot back this yet.
 */
export function useClipboardCopy(value: string | null | (() => string | null)) {
  const [copied, setCopied] = createSignal(false)
  const [copyError, setCopyError] = createSignal('')
  const latest = createLatestAction()
  const currentValue = createMemo(() => (typeof value === 'function' ? value() : value))
  let resetTimer: ReturnType<typeof setTimeout> | undefined

  const reset = () => {
    if (resetTimer !== undefined) clearTimeout(resetTimer)
    resetTimer = undefined
    setCopied(false)
    setCopyError('')
  }
  // Disposal only stops the pending "Copied" reset; the signals go with the owner.
  onCleanup(() => {
    if (resetTimer !== undefined) clearTimeout(resetTimer)
  })
  // A changed value drops the previous attempt's report. The memo compares the
  // value, so the apply only runs when it really changed.
  createEffect(
    currentValue,
    () => {
      latest.invalidate()
      reset()
    },
    { defer: true }
  )

  const copy = async () => {
    const current = currentValue()
    if (current === null) return
    reset()
    const outcome = await latest.run(() => writeClipboardText(current))
    if (outcome.status === 'done') {
      setCopied(true)
      resetTimer = setTimeout(() => setCopied(false), COPIED_FEEDBACK_MS)
    } else if (outcome.status === 'failed') {
      const { error } = outcome
      setCopyError(error instanceof Error && error.message ? error.message : COPY_FAILED)
    }
  }

  return { copied, copyError, copy }
}
