import { createComputed, createMemo, createSignal, on, onCleanup } from 'solid-js'

import { writeClipboardText } from './clipboard'
import { createLatestAsync } from './latestAsync'

export function useClipboardCopy(value: string | null | (() => string | null)) {
  const [copied, setCopied] = createSignal(false)
  const [copyError, setCopyError] = createSignal('')
  let resetTimer: number | null = null
  const latest = createLatestAsync()
  const currentValue = createMemo(() => (typeof value === 'function' ? value() : value))

  const clearTimer = () => {
    if (resetTimer === null) return
    window.clearTimeout(resetTimer)
    resetTimer = null
  }
  onCleanup(clearTimer)
  createComputed(
    on(
      currentValue,
      () => {
        latest.invalidate()
        clearTimer()
        setCopied(false)
        setCopyError('')
      },
      { defer: true }
    )
  )

  const copy = async () => {
    const current = currentValue()
    if (current === null) return
    const isCurrent = latest.start()
    clearTimer()
    setCopied(false)
    setCopyError('')
    try {
      await writeClipboardText(current)
      if (!isCurrent()) return
      setCopied(true)
      resetTimer = window.setTimeout(() => {
        if (!isCurrent()) return
        resetTimer = null
        setCopied(false)
      }, 1800)
    } catch (caught) {
      if (!isCurrent()) return
      setCopied(false)
      setCopyError(caught instanceof Error ? caught.message : 'Unable to copy context')
    }
  }

  return { copied, copyError, copy }
}
