import { createToastNotice } from '@adea-ai/ui/lib/toast-notice'
import { createEffect, createSignal } from 'solid-js'

import { configuredSources, isEmptied } from './operations'
import type { BrainStatus } from './types'

const STORAGE_KEY = 'cortana.emptied-sources-seen.v1'

function readSeen(): string[] {
  try {
    const parsed: unknown = JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? '[]')
    return Array.isArray(parsed) ? parsed : []
  } catch {
    return []
  }
}

/**
 * Says once that a source came back empty and its documents were kept. The
 * time it was first found empty identifies the occurrence, so later syncs and
 * reloads stay quiet, while a source that recovers and empties again is news.
 */
export function createEmptiedSourceNotice(
  status: () => BrainStatus | null,
  canRemove: boolean
): void {
  const [message, setMessage] = createSignal('')
  createToastNotice(message, { persistent: true, tone: 'warning' })
  // Also kept in memory, for a webview that denies localStorage.
  let seen = readSeen()
  let shown: string[] = []
  createEffect(
    () =>
      status() &&
      configuredSources(status())
        .filter(isEmptied)
        .map((source) => ({
          name: source.name,
          key: JSON.stringify([source.project, source.source, source.sync!.emptied_since]),
        })),
    (emptied) => {
      if (!emptied) return
      const keys = emptied.map((source) => source.key)
      if (!shown.some((key) => keys.includes(key))) setMessage('')
      const fresh = emptied.filter((source) => !seen.includes(source.key))
      if (fresh.length === 0) return
      seen = keys
      shown = fresh.map((source) => source.key)
      try {
        window.localStorage.setItem(STORAGE_KEY, JSON.stringify(keys))
      } catch {
        // The notice still shows once in this window.
      }
      const one = fresh.length === 1
      setMessage(
        `The last sync found nothing in ${fresh.map((source) => source.name).join(', ')}. ${one ? 'Its' : 'Their'} documents were kept. If ${one ? 'it really is' : 'they really are'} empty, remove them in ${canRemove ? 'Sources' : 'Cortana Desktop'}.`
      )
    }
  )
}
