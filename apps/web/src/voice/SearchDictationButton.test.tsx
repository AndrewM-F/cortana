import { afterEach, beforeEach, expect, mock, test } from 'bun:test'
import type { VoiceClient } from '@adea-ai/app-framework/voice'
import { createSignal, flush, Show } from 'solid-js'
import { cleanup, fireEvent, render, screen, waitFor } from '../test/render'

type Session = {
  partial(text: string): void
  finish(text: string): void
  fail(error: Error): void
  cancelled: boolean
}
let session: Session | undefined
let autoSend = false
/** Whether the engine still delivers the final text of a dictation cancelled while it finishes. */
let finalAfterCancel = false

// A synthetic voice client: the framework's real dictation button drives it.
const client = {
  platform: 'desktop',
  settings: { read: () => ({ settings: { dictation: { autoSend } } }), subscribe: () => () => {} },
  capabilities: async () => ({
    platform: 'desktop',
    speechToText: { route: {}, availability: { status: 'available' } },
    textToSpeech: { route: {}, availability: { status: 'available' } },
  }),
  permission: async () => ({ state: 'granted', microphone: 'granted', speech: 'granted' }),
  async dictate(options: { onPartial?: (text: string) => void } = {}) {
    let settle!: { resolve(text: string): void; reject(error: Error): void }
    const result = new Promise<string>((resolve, reject) => (settle = { resolve, reject }))
    result.catch(() => undefined)
    const current: Session = {
      partial: (text) => options.onPartial?.(text),
      finish: (text) => settle.resolve(text),
      fail: (error) => settle.reject(error),
      cancelled: false,
    }
    session = current
    return {
      result,
      end: async () => {},
      cancel: async () => {
        current.cancelled = true
        if (!finalAfterCancel)
          settle.reject(Object.assign(new Error('Dictation was cancelled.'), { code: 'cancelled' }))
      },
    }
  },
} as unknown as VoiceClient

mock.module('./client', () => ({ voiceClient: () => client }))
const { SearchDictationButton } = await import('./SearchDictationButton')

beforeEach(() => {
  session = undefined
  autoSend = false
  finalAfterCancel = false
})
afterEach(cleanup)

function renderSearch(initial: string, draft = true) {
  const [query, setQuery] = createSignal(initial)
  const [open, setOpen] = createSignal(true)
  const submitted: string[] = []
  const restored: boolean[] = []
  render(() => (
    <Show when={open()}>
      <SearchDictationButton
        query={query()}
        draft={draft}
        onText={(text) => setQuery(text)}
        onRestore={(text, wasDraft) => {
          setQuery(text)
          restored.push(wasDraft)
        }}
        onFinal={(text) => submitted.push(text)}
      />
    </Show>
  ))
  const type = (text: string) => {
    setQuery(text)
    flush()
  }
  const close = () => {
    setOpen(false)
    flush()
  }
  return { query, type, close, submitted, restored }
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 10))

async function dictate(): Promise<Session> {
  const button = await screen.findByRole('button', { name: 'Dictate' })
  await waitFor(() => expect(button.getAttribute('aria-disabled')).not.toBe('true'))
  await settle()
  fireEvent.click(button)
  await screen.findByRole('button', { name: 'Stop dictation' })
  return session!
}

test('dictation adds to the typed search text', async () => {
  const { query } = renderSearch('notes about')
  const running = await dictate()
  running.partial('reliable')
  flush()
  expect(query()).toBe('notes about reliable')
  running.partial('reliable releases')
  running.finish('reliable releases')
  await waitFor(() => expect(query()).toBe('notes about reliable releases'))
})

test('dictation replaces the text of a past search, and dropping it brings that back', async () => {
  const { query, restored } = renderSearch('last search', false)
  const running = await dictate()
  running.partial('reliable')
  flush()
  expect(query()).toBe('reliable')
  running.fail(Object.assign(new Error('The microphone went away.'), { code: 'failed' }))
  await waitFor(() => expect(query()).toBe('last search'))
  expect(restored).toEqual([false])
})

test('Escape drops the dictated words, keeps the typed text and leaves the search open', async () => {
  const { query } = renderSearch('notes about')
  let escaped = 0
  // The search menu listens on the document from before the dictation starts.
  const menu = (event: KeyboardEvent) => {
    if (event.key === 'Escape' && !event.defaultPrevented) escaped += 1
  }
  document.addEventListener('keydown', menu)
  try {
    const running = await dictate()
    running.partial('reliable releases')
    flush()
    fireEvent.keyDown(document.body, { key: 'Escape' })
    await waitFor(() => expect(running.cancelled).toBe(true))
    await waitFor(() => expect(query()).toBe('notes about'))
    expect(escaped).toBe(0)
    await screen.findByRole('button', { name: 'Dictate' })
    fireEvent.keyDown(document.body, { key: 'Escape' })
    expect(escaped).toBe(1)
  } finally {
    document.removeEventListener('keydown', menu)
  }
})

test('a dictation that fails puts the typed text back', async () => {
  const { query } = renderSearch('notes about')
  const running = await dictate()
  running.partial('reliable')
  flush()
  expect(query()).toBe('notes about reliable')
  running.fail(Object.assign(new Error('The microphone went away.'), { code: 'failed' }))
  await waitFor(() => expect(query()).toBe('notes about'))
})

test('typing while dictating wins over the dictated text and is not sent', async () => {
  autoSend = true
  const { query, type, submitted } = renderSearch('')
  const running = await dictate()
  running.partial('reliable')
  flush()
  type('something else')
  running.partial('reliable releases')
  running.finish('reliable releases')
  await screen.findByRole('button', { name: 'Dictate' })
  expect(query()).toBe('something else')
  expect(submitted).toEqual([])
})

test('auto-send searches the typed and dictated text together', async () => {
  autoSend = true
  const { submitted } = renderSearch('notes about')
  const running = await dictate()
  running.finish('reliable releases')
  await waitFor(() => expect(submitted).toEqual(['notes about reliable releases']))
})

test('auto-send does not repeat a typed search when nothing was heard', async () => {
  autoSend = true
  const { query, submitted } = renderSearch('notes about')
  const running = await dictate()
  running.finish(' ')
  await screen.findByRole('button', { name: 'Dictate' })
  expect(query()).toBe('notes about')
  expect(submitted).toEqual([])
})

test('a final text that arrives after the search closed changes and sends nothing', async () => {
  autoSend = true
  finalAfterCancel = true
  const { query, type, close, submitted } = renderSearch('')
  const running = await dictate()
  fireEvent.click(screen.getByRole('button', { name: 'Stop dictation' }))
  close()
  type('a new search')
  running.finish('reliable releases')
  await settle()
  expect(query()).toBe('a new search')
  expect(submitted).toEqual([])
})
