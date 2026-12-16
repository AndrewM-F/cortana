import { act } from '../test/act'
import { afterEach, expect, test } from 'bun:test'
import { createSignal, flush, type ComponentProps } from 'solid-js'
import { Toaster } from '@adea-ai/ui/components/ui/toast'
import { cleanup, fireEvent, render, screen, waitFor } from '../test/render'
import type { AnswerResponse, ContextBundle, Evidence } from '../types'
import { ContextPanel } from './ContextPanel'
function ContextPanelWithFeedback(props: ComponentProps<typeof ContextPanel>) {
  return (
    <>
      <ContextPanel {...props} />
      <Toaster />
    </>
  )
}
afterEach(() => {
  cleanup()
  window.innerWidth = 1024
})
const baseEvidence: Evidence[] = [
  {
    chunk_id: 'chunk-1',
    source: 'work-code',
    source_id: 'code-1',
    title: 'Deployment playbook',
    uri: null,
    content: 'A sample result.',
    score: 0.74,
    semantic_rank: 0,
    lexical_rank: 0,
    updated_at: '2026-01-01T00:00:00Z',
  },
]
const baseAnswer: AnswerResponse = {
  query: 'How do releases work?',
  answer: 'Context copy scenario.',
  evidence: baseEvidence,
  mode: 'synthesized',
  cached: false,
  latency_ms: 120,
  warnings: [],
  plan: {
    queries: ['How do releases work?'],
    model_generated: false,
  },
}
function renderPanel(overrides: Partial<ContextBundle | null> = {}) {
  const contextBundle: ContextBundle | null =
    overrides === null
      ? null
      : {
          query: 'How do releases work?',
          context: 'server-context',
          evidence: baseEvidence,
          metrics: {
            retrieved: 4,
            included: 4,
            omitted: 0,
            estimated_tokens: 512,
            max_tokens: 8000,
          },
          ...overrides,
        }
  return render(() => (
    <ContextPanelWithFeedback
      query="How do releases work?"
      evidence={baseEvidence}
      answer={baseAnswer}
      selected={0}
      status={null}
      context="preview context"
      contextTokens={128}
      serverContext={contextBundle}
      contextLoading={false}
      contextError=""
      onRetrieveContext={() => {}}
      onSelect={() => {}}
      onClose={() => {}}
    />
  ))
}
test('shadcn renderer composes the context inspector from shared primitives', async () => {
  await act(async () => {
    renderPanel()
  })
  expect(document.querySelector('[data-m7-context-panel]')).toBeTruthy()
  expect(document.querySelector('[data-slot="panel-body"]')).toBeTruthy()
  expect(document.querySelector('[data-slot="card"]')).toBeTruthy()
  expect(screen.getByText('Retrieved evidence')).toBeTruthy()
  expect(document.querySelectorAll('button').length).toBeGreaterThan(0)
})
test('Context panel copy action surfaces failures instead of failing silently', async () => {
  const originalClipboard = navigator.clipboard
  Object.defineProperty(navigator, 'clipboard', {
    value: {
      writeText: () => Promise.reject(new Error('clipboard blocked')),
    },
    configurable: true,
  })
  renderPanel({
    context: 'server context',
  })
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Copy agent context',
    })
  )
  await waitFor(() => expect(screen.getByText('clipboard blocked')).toBeTruthy())
  expect(document.querySelector('[data-slot="toast"]')?.textContent).toContain('clipboard blocked')
  await waitFor(() =>
    expect(document.querySelector('[aria-live="assertive"]')?.textContent).toContain(
      'clipboard blocked'
    )
  )
  Object.defineProperty(navigator, 'clipboard', {
    value: originalClipboard,
    configurable: true,
  })
})
test('Context panel copy action confirms successful copy', async () => {
  let copiedText = ''
  const originalClipboard = navigator.clipboard
  Object.defineProperty(navigator, 'clipboard', {
    value: {
      writeText: (value: string) => {
        copiedText = value
        return Promise.resolve()
      },
    },
    configurable: true,
  })
  renderPanel()
  const button = screen.getByRole('button', {
    name: 'Copy agent context',
  })
  expect(button.getAttribute('title')).toBeNull()
  expect(button.getAttribute('aria-label')).toBeTruthy()
  fireEvent.click(button)
  await waitFor(() => expect(screen.getByText('Context copied')).toBeTruthy())
  expect(copiedText).toBe('server-context')
  Object.defineProperty(navigator, 'clipboard', {
    value: originalClipboard,
    configurable: true,
  })
})
test('Context panel displays the outcome of the latest copy attempt', async () => {
  const originalClipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
  const requests: { resolve(): void; reject(error: Error): void }[] = []
  Object.defineProperty(navigator, 'clipboard', {
    value: {
      writeText: () => new Promise<void>((resolve, reject) => requests.push({ resolve, reject })),
    },
    configurable: true,
  })
  try {
    renderPanel()
    const button = screen.getByRole('button', { name: 'Copy agent context' })
    fireEvent.click(button)
    fireEvent.click(button)
    await act(() => requests[1]!.resolve())
    await waitFor(() => expect(screen.getByText('Context copied')).toBeTruthy())
    await act(() => requests[0]!.reject(new Error('old copy failed')))
    expect(screen.queryByText('old copy failed')).toBeNull()
    expect(screen.getByText('Context copied')).toBeTruthy()

    fireEvent.click(button)
    fireEvent.click(button)
    await act(() => requests[3]!.reject(new Error('latest copy failed')))
    await waitFor(() => expect(screen.getByText('latest copy failed')).toBeTruthy())
    await act(() => requests[2]!.resolve())
    expect(screen.getByText('latest copy failed')).toBeTruthy()
    expect(screen.queryByText('Context copied')).toBeNull()
  } finally {
    if (originalClipboard) Object.defineProperty(navigator, 'clipboard', originalClipboard)
    else Reflect.deleteProperty(navigator, 'clipboard')
  }
})
test('Context copy feedback is cleared when the context changes', async () => {
  const original = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
  const requests: { resolve(): void; reject(error: Error): void }[] = []
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: {
      writeText: () => new Promise<void>((resolve, reject) => requests.push({ resolve, reject })),
    },
  })
  try {
    const [context, setContext] = createSignal('first context')
    render(() => (
      <ContextPanelWithFeedback
        query="query"
        evidence={baseEvidence}
        answer={baseAnswer}
        selected={0}
        status={null}
        context={context()}
        contextTokens={1}
        serverContext={null}
        contextLoading={false}
        contextError=""
        onRetrieveContext={() => {}}
        onSelect={() => {}}
        onClose={() => {}}
      />
    ))
    const button = screen.getByRole('button', { name: 'Copy agent context' })
    fireEvent.click(button)
    setContext('second context')
    flush()
    await act(() => requests[0]!.resolve())
    await act(() => new Promise((resolve) => setTimeout(resolve, 0)))
    expect(screen.queryByText('Context copied')).toBeNull()
    fireEvent.click(button)
    await act(() => requests[1]!.resolve())
    await waitFor(() => expect(screen.getByText('Context copied')).toBeTruthy())
    setContext('third context')
    flush()
    expect(screen.queryByText('Context copied')).toBeNull()
  } finally {
    if (original) Object.defineProperty(navigator, 'clipboard', original)
    else Reflect.deleteProperty(navigator, 'clipboard')
  }
})
test('Context panel copy falls back when the async clipboard API is unavailable', async () => {
  const originalClipboard = navigator.clipboard
  const originalExecCommand = document.execCommand
  let copiedCommand = ''
  Object.defineProperty(navigator, 'clipboard', {
    value: undefined,
    configurable: true,
  })
  Object.defineProperty(document, 'execCommand', {
    value: (command: string) => {
      copiedCommand = command
      return true
    },
    configurable: true,
  })
  try {
    renderPanel()
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Copy agent context',
      })
    )
    await waitFor(() => expect(screen.getByText('Context copied')).toBeTruthy())
    expect(copiedCommand).toBe('copy')
  } finally {
    Object.defineProperty(navigator, 'clipboard', {
      value: originalClipboard,
      configurable: true,
    })
    Object.defineProperty(document, 'execCommand', {
      value: originalExecCommand,
      configurable: true,
    })
  }
})
test('desktop context panel uses shared actions without an ineffective overlay close control', async () => {
  window.innerWidth = 1440
  await act(async () => {
    renderPanel({ context: 'server context' })
  })
  expect(screen.queryByRole('button', { name: 'Close agent context' })).toBeNull()
  // The panel is card-coloured, where a secondary fill disappears; the
  // context actions span the panel width.
  const refresh = screen.getByRole('button', {
    name: 'Refresh MCP-equivalent context',
  })
  expect(refresh.className).toContain('border-border')
  expect(refresh.className).toContain('w-full')
  const copy = screen.getByRole('button', {
    name: 'Copy agent context',
  })
  expect(copy.className).toContain('bg-primary')
  expect(copy.className).toContain('w-full')
})
