import { isActionDisabled } from '../test/actionState'
import { afterEach, expect, mock, spyOn, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor, within } from '../test/render'
import { createSignal, flush } from 'solid-js'
import { MemoryReview, type MemoryReviewClient } from './MemoryReview'
import { SettingsConfirmProvider } from './settings/SettingsConfirm'
afterEach(cleanup)
const candidate = {
  id: 'candidate-1',
  observation_kind: 'evidence-backed',
  content_type: 'semantic',
  retention_tier: 'durable',
  scope: 'workspace',
  project: 'work',
  title: 'Release preference',
  content: 'Prefer concise release notes.',
  source: 'agent',
  source_id: 'run-1',
  confidence: 0.91,
  importance: 0.8,
  sensitivity: 'normal',
  status: 'pending',
  acl: ['work'],
  provenance: {
    evidence_ids: ['document-1'],
  },
  expires_at: '2099-01-01T00:00:00Z',
  rejection_reason: null,
  created_at: '2026-08-25T00:00:00Z',
  updated_at: '2026-08-25T00:00:00Z',
  consolidation: {
    status: 'paused',
    decision: 'review',
    classification: 'new',
    policy_version: 'cortana.memory.consolidation.v1:abcd',
    attempts: 0,
    memory_id: null,
    last_error: null,
    updated_at: '2026-08-25T00:00:00Z',
    reason_code: 'review-required',
    explanation: 'Candidate requires review.',
    supporting_memory_ids: ['memory-1'],
  },
}
function client(): MemoryReviewClient & {
  actions: string[]
} {
  const actions: string[] = []
  return {
    actions,
    listCandidates: (_project, query, status) =>
      Promise.resolve(
        (!query ||
          `${candidate.title} ${candidate.content}`.toLowerCase().includes(query.toLowerCase())) &&
          (!status || status === 'pending')
          ? [candidate]
          : []
      ),
    classifyCandidate: () =>
      Promise.resolve({
        candidate_id: candidate.id,
        classification: 'new',
        confidence: 0.92,
        supporting_memory_ids: ['memory-1'],
        explanation: 'A new scoped preference.',
      }),
    listDerived: () =>
      Promise.resolve({
        contract_version: 'cortana.memory-derived.v1',
        derivation_version: 'native-derived-v1',
        memory_revision: 4,
        canonical_memory_mutated: false,
        recomputed: true,
        inputs_considered: 2,
        representations: [
          {
            id: 'derived-1',
            kind: 'mental-model',
            statement: 'Concise notes are preferred',
            confidence: 0.8,
            supporting_memory_ids: ['memory-1'],
            contradicting_memory_ids: ['memory-2'],
            citation_authority: false,
          },
        ],
        relations: [],
      }),
    listCanonical: () =>
      Promise.resolve({
        memories: [
          {
            id: 'memory-1',
            kind: 'preference',
            project: 'work',
            title: 'Release preference',
            content: 'Prefer concise release notes.',
            confidence: 0.9,
            importance: 0.8,
            updated_at: '2026-08-25T00:00:00Z',
          },
        ],
        truncated: false,
      }),
    act: (_id, action) => {
      actions.push(action)
      return Promise.resolve({
        status: 'complete',
        memory_id: 'memory-1',
      })
    },
    setConsolidationPaused: (paused) => {
      actions.push(paused ? 'pause' : 'resume')
      return Promise.resolve()
    },
    getConsolidationState: () =>
      Promise.resolve({
        paused: false,
        canControl: true,
      }),
  }
}
// This render keeps the production refresh debounce; the rest pass
// refreshDelayMs={0} so each test does not wait out 200 ms per load.
test('shadcn renderer composes memory review controls from shared primitives', async () => {
  render(() => <MemoryReview client={client()} />)
  expect(document.querySelector('[data-m7-memory-review]')).toBeTruthy()
  expect(document.querySelector('[data-slot="input"]')).toBeTruthy()
  expect(document.querySelectorAll('button').length).toBeGreaterThan(0)
  // The shared Toggle carries no data-slot; its pressed state is the hook.
  expect(document.querySelector('[data-pressed]')).toBeTruthy()
  expect(
    (
      await screen.findByRole('checkbox', {
        name: /Select Release preference/,
      })
    )
      // The form-associated checkbox: the role is implicit on the input.
      .getAttribute('type')
  ).toBe('checkbox')
})
test('virtualizes the memory queue using measured row and viewport sizes', async () => {
  const originalBounds = HTMLElement.prototype.getBoundingClientRect
  const originalResizeObserver = globalThis.ResizeObserver
  let rowHeight = 90
  const observers: ControlledObserver[] = []
  class ControlledObserver {
    targets = new Set<Element>()
    constructor(private callback: ResizeObserverCallback) {
      observers.push(this)
    }
    observe(target: Element) {
      this.targets.add(target)
    }
    unobserve(target: Element) {
      this.targets.delete(target)
    }
    disconnect() {
      this.targets.clear()
    }
    notify(height: number) {
      this.callback(
        [
          {
            target: this.targets.values().next().value!,
            contentRect: new DOMRect(0, 0, 200, height),
          } as ResizeObserverEntry,
        ],
        this as unknown as ResizeObserver
      )
    }
  }
  globalThis.ResizeObserver = ControlledObserver as unknown as typeof ResizeObserver
  HTMLElement.prototype.getBoundingClientRect = function () {
    return this.getAttribute('role') === 'listitem'
      ? new DOMRect(0, 0, 200, rowHeight)
      : originalBounds.call(this)
  }
  try {
    const api = client()
    const candidates = Array.from({ length: 100 }, (_, index) => ({
      ...candidate,
      id: `candidate-${index}`,
      title: `Candidate ${index}`,
    }))
    api.listCandidates = (_project, query) =>
      Promise.resolve(query ? candidates.slice(0, 4) : candidates)
    render(() => <MemoryReview refreshDelayMs={0} client={api} />)
    const list = await screen.findByRole('list', { name: 'Memory candidate queue' })
    await waitFor(() =>
      expect(
        list.querySelector<HTMLElement>('[data-slot="virtual-window-space"]')?.style.height
      ).toBe('9000px')
    )
    observers.find((observer) => observer.targets.has(list))!.notify(450)
    flush()
    expect(list.querySelectorAll('[role="listitem"]')).toHaveLength(9)
    rowHeight = 108
    observers
      .find((observer) =>
        [...observer.targets].some((target) => target.getAttribute('role') === 'listitem')
      )!
      .notify(108)
    observers.find((observer) => observer.targets.has(list))!.notify(540)
    await waitFor(() =>
      expect(
        list.querySelector<HTMLElement>('[data-slot="virtual-window-space"]')?.style.height
      ).toBe('10800px')
    )
    list.scrollTop = 5_400
    fireEvent.scroll(list)
    expect(list.textContent).toContain('Candidate 50')
    const rowObserver = observers.find((observer) =>
      [...observer.targets].some((target) => target.getAttribute('role') === 'listitem')
    )!
    fireEvent.input(screen.getByRole('searchbox', { name: 'Search memory candidates' }), {
      target: { value: 'few' },
    })
    await waitFor(() =>
      expect(
        list.querySelector<HTMLElement>('[data-slot="virtual-window-space"]')?.style.height
      ).toBe('432px')
    )
    // The new view starts at the top once its results replace the queue.
    expect(list.scrollTop).toBe(0)
    expect(rowObserver.targets.size).toBe(4)
    expect([...rowObserver.targets].every((target) => target.isConnected)).toBe(true)
    rowHeight = 120
    rowObserver.notify(120)
    flush()
    expect(
      list.querySelector<HTMLElement>('[data-slot="virtual-window-space"]')?.style.height
    ).toBe('480px')
    cleanup()
    expect(rowObserver.targets.size).toBe(0)
  } finally {
    cleanup()
    globalThis.ResizeObserver = originalResizeObserver
    HTMLElement.prototype.getBoundingClientRect = originalBounds
  }
})
test('renders a bounded searchable queue with inspectable policy and provenance', async () => {
  const api = client()
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  expect(
    await screen.findByRole('list', {
      name: 'Memory candidate queue',
    })
  ).toBeTruthy()
  fireEvent.click(
    await screen.findByRole('button', {
      name: /Release preference/,
    })
  )
  expect(await screen.findByText('A new scoped preference.')).toBeTruthy()
  expect(screen.getByText('cortana.memory.consolidation.v1:abcd')).toBeTruthy()
  fireEvent.click(screen.getByText('Provenance and support'))
  expect(screen.getByText(/document-1/)).toBeTruthy()
  expect(
    screen.getByRole('heading', {
      name: 'Canonical memory',
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('heading', {
      name: 'Derived · not canonical',
    })
  ).toBeTruthy()
  fireEvent.input(
    screen.getByRole('searchbox', {
      name: 'Search memory candidates',
    }),
    {
      target: {
        value: 'missing',
      },
    }
  )
  // FeedbackState splits the message across title and description elements.
  expect(await screen.findByText('No candidates match this view')).toBeTruthy()
})
test('a filter change keeps the queue inert until its results replace it', async () => {
  const api = client()
  const pending: ((value: (typeof candidate)[]) => void)[] = []
  let calls = 0
  api.listCandidates = () => {
    calls++
    if (calls === 1) return Promise.resolve([candidate])
    return new Promise((resolve) => pending.push(resolve))
  }
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  expect(await screen.findByRole('button', { name: 'Reject' })).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
  await waitFor(() => expect(pending).toHaveLength(1))
  expect(isActionDisabled(screen.getByRole('button', { name: 'Reject' }))).toBe(true)
  fireEvent.click(screen.getByRole('button', { name: 'Rejected' }))
  // The previous queue stays on screen, but nothing in it can be acted on.
  expect(isActionDisabled(screen.getByRole('button', { name: 'Reject' }))).toBe(true)
  // The older in-flight refresh cannot land over the newer view.
  pending[0]!([candidate])
  await Promise.resolve()
  await Promise.resolve()
  expect(isActionDisabled(screen.getByRole('button', { name: 'Reject' }))).toBe(true)
  await waitFor(() => expect(pending).toHaveLength(2))
  pending[1]!([])
  expect(await screen.findByText('No candidates match this view')).toBeTruthy()
  expect(screen.queryByRole('button', { name: 'Reject' })).toBeNull()
})
test('typing a search keeps the queue on screen until the results arrive', async () => {
  const api = client()
  let resolveSearch!: (value: (typeof candidate)[]) => void
  api.listCandidates = (_project, query) =>
    query ? new Promise((resolve) => (resolveSearch = resolve)) : Promise.resolve([candidate])
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  const row = await screen.findByRole('checkbox', { name: /Select Release preference/ })
  fireEvent.input(screen.getByRole('searchbox', { name: /Search/ }), {
    target: { value: 'release' },
  })
  // Before the debounce and while the request is in flight, the same row stays.
  expect(screen.getByRole('checkbox', { name: /Select Release preference/ })).toBe(row)
  await waitFor(() => expect(resolveSearch).toBeDefined())
  expect(screen.getByRole('checkbox', { name: /Select Release preference/ })).toBe(row)
  resolveSearch([])
  expect(await screen.findByText('No candidates match this view')).toBeTruthy()
})
test('a refresh of the selected candidate does not classify it again', async () => {
  const api = client()
  let classifications = 0
  const classify = api.classifyCandidate
  api.classifyCandidate = (id) => {
    classifications += 1
    return classify(id)
  }
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(await screen.findByRole('button', { name: /Release preference/ }))
  await waitFor(() => expect(classifications).toBe(1))
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
  await waitFor(() =>
    expect(isActionDisabled(screen.getByRole('button', { name: 'Refresh' }))).toBe(false)
  )
  await new Promise((resolve) => setTimeout(resolve, 20))
  expect(classifications).toBe(1)
})
test('reject and redact ask before acting, one candidate or in bulk', async () => {
  const api = client()
  const originalConfirm = window.confirm
  const questions: string[] = []
  let answer = false
  window.confirm = mock((question?: string) => {
    questions.push(question ?? '')
    return answer
  })
  try {
    render(() => <MemoryReview refreshDelayMs={0} client={api} />)
    fireEvent.click(await screen.findByRole('button', { name: 'Reject' }))
    await waitFor(() => expect(questions).toHaveLength(1))
    expect(questions[0]).toContain('reject for 1 candidate')
    expect(api.actions).toEqual([])
    fireEvent.click(screen.getByRole('checkbox', { name: /Select Release preference/ }))
    const bar = await screen.findByRole('group', { name: 'Bulk-safe candidate actions' })
    fireEvent.click(within(bar).getByRole('button', { name: /Redact/ }))
    await waitFor(() => expect(questions).toHaveLength(2))
    expect(questions[1]).toContain('redact for 1 candidate')
    expect(api.actions).toEqual([])
    answer = true
    fireEvent.click(screen.getByRole('button', { name: 'Reject' }))
    await waitFor(() => expect(api.actions).toEqual(['reject']))
  } finally {
    window.confirm = originalConfirm
  }
})
test('approving while consolidation is paused says so and changes nothing', async () => {
  const api = client()
  render(() => (
    <SettingsConfirmProvider>
      <MemoryReview refreshDelayMs={0} client={api} />
    </SettingsConfirmProvider>
  ))
  const pause = await screen.findByRole('button', { name: 'Pause consolidation' })
  await waitFor(() => expect(isActionDisabled(pause)).toBe(false))
  fireEvent.click(pause)
  await screen.findByText('Consolidation paused.')
  fireEvent.click(await screen.findByRole('button', { name: 'Keep working' }))
  expect(
    await screen.findByText(
      'Consolidation is paused, so nothing was changed. Resume it and try again.'
    )
  ).toBeTruthy()
  expect(api.actions).toEqual(['pause'])
})

test('pausing consolidation reports that it paused, and resuming that it resumed', async () => {
  const api = client()
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  const pause = screen.getByRole('button', { name: 'Pause consolidation' })
  await waitFor(() => expect(isActionDisabled(pause)).toBe(false))
  fireEvent.click(pause)
  expect(await screen.findByText('Consolidation paused.')).toBeTruthy()
  fireEvent.click(await screen.findByRole('button', { name: 'Resume consolidation' }))
  expect(await screen.findByText('Consolidation resumed.')).toBeTruthy()
  expect(api.actions).toEqual(['pause', 'resume'])
})
test('changing project immediately clears the previous memory layers', async () => {
  const api = client()
  let resolveNext!: (value: (typeof candidate)[]) => void
  api.listCandidates = (project) =>
    project === 'next'
      ? new Promise((resolve) => (resolveNext = resolve))
      : Promise.resolve([candidate])
  const [project, setProject] = createSignal('work')
  render(() => <MemoryReview refreshDelayMs={0} client={api} project={project()} />)
  expect(await screen.findByText(/Concise notes are preferred/)).toBeTruthy()
  expect(screen.getByRole('button', { name: 'Reject' })).toBeTruthy()
  setProject('next')
  flush()
  expect(screen.queryByText(/Concise notes are preferred/)).toBeNull()
  expect(screen.queryByRole('button', { name: 'Reject' })).toBeNull()
  await waitFor(() => expect(resolveNext).toBeDefined())
  resolveNext([])
  expect(await screen.findByText('No candidates match this view')).toBeTruthy()
})
test('a confirmation cannot act on a candidate after its project changes', async () => {
  const api = client()
  const [project, setProject] = createSignal('work')
  render(() => (
    <SettingsConfirmProvider>
      <MemoryReview refreshDelayMs={0} client={api} project={project()} />
    </SettingsConfirmProvider>
  ))
  fireEvent.click(await screen.findByRole('button', { name: 'Approve canonical memory' }))
  const confirm = await screen.findByRole('button', { name: 'Continue' })
  setProject('next')
  flush()
  fireEvent.click(confirm)
  await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
  expect(api.actions).toEqual([])
})
test('an action completing after unmount does not refresh memory', async () => {
  const api = client()
  const list = spyOn(api, 'listCandidates')
  let finish!: (value: { status: 'complete'; memory_id: string }) => void
  api.act = () => new Promise((resolve) => (finish = resolve))
  const originalConfirm = window.confirm
  window.confirm = mock(() => true)
  const app = render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(await screen.findByRole('button', { name: 'Reject' }))
  await waitFor(() => expect(finish).toBeDefined())
  window.confirm = originalConfirm
  expect(isActionDisabled(screen.getByRole('button', { name: 'Refresh' }))).toBe(true)
  const calls = list.mock.calls.length
  app.unmount()
  finish({ status: 'complete', memory_id: 'memory-1' })
  await Promise.resolve()
  await Promise.resolve()
  expect(list.mock.calls).toHaveLength(calls)
})
test('requires confirmation for canonical approval and keeps queue controls explicit', async () => {
  const api = client()
  const originalConfirm = window.confirm
  window.confirm = mock(() => true)
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(
    await screen.findByRole('button', {
      name: /Release preference/,
    })
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Approve canonical memory',
    })
  )
  await waitFor(() => expect(api.actions).toContain('approve'))
  const pause = screen.getByRole('button', {
    name: 'Pause consolidation',
  })
  // Consolidation control stays disabled until the first refresh resolves.
  await waitFor(() => expect(isActionDisabled(pause)).toBe(false))
  fireEvent.click(pause)
  await waitFor(() => expect(api.actions).toContain('pause'))
  window.confirm = originalConfirm
})
test('keeps the review queue available while disabling owner-only consolidation controls', async () => {
  const api = client()
  api.getConsolidationState = () =>
    Promise.resolve({
      paused: false,
      canControl: false,
    })
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  expect(
    await screen.findByRole('list', {
      name: 'Memory candidate queue',
    })
  ).toBeTruthy()
  const pause = screen.getByRole('button', {
    name: 'Pause consolidation',
  })
  expect(isActionDisabled(pause)).toBe(true)
  // Tooltips open on keyboard focus that follows a Tab press, never on a
  // bare programmatic focus (@adea-ai/ui 0.116 tooltip focus gate).
  fireEvent.keyDown(document, { key: 'Tab' })
  pause.focus()
  flush()
  expect((await screen.findByRole('tooltip')).textContent).toMatch(/owner/i)
})
test('surfaces bounded-response truncation instead of presenting a partial queue as complete', async () => {
  const api = client()
  api.listCandidates = () =>
    Promise.reject(new Error('List truncated. Narrow the search or filter.'))
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  expect((await screen.findByText(/truncated.*narrow/i)).closest('[role="status"]')).toBeTruthy()
  // The failed queue is not an empty queue: the Empty state stays hidden.
  expect(screen.queryByText('No candidates match this view')).toBeNull()
})
test('says when the canonical memory export was cut short by its size limit', async () => {
  const api = client()
  const complete = await api.listCanonical()
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  await screen.findByRole('list', { name: 'Canonical memory records' })
  expect(screen.queryByText(/Partial list/)).toBeNull()
  cleanup()
  api.listCanonical = () => Promise.resolve({ ...complete, truncated: true })
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  expect((await screen.findByText(/Partial list/)).textContent).toMatch(/choose a project/i)
})
test('shows the empty queue state once a successful load finds no candidates', async () => {
  const api = client()
  api.listCandidates = () => Promise.resolve([])
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  expect(await screen.findByText('No candidates match this view')).toBeTruthy()
  expect(screen.queryByRole('alert')).toBeNull()
})
test('shows the refresh spinner at button size without a spoken label', async () => {
  render(() => <MemoryReview refreshDelayMs={0} client={client()} />)
  const refresh = screen.getByRole('button', { name: 'Refresh' })
  const spinner = refresh.querySelector('[data-slot="spinner"]')!
  // The inline spinner supplies its fallback size; the small button sizes both SVGs to 14px.
  expect(spinner.classList.contains('size-4')).toBe(true)
  expect(refresh.classList.contains('[&_svg]:size-3.5')).toBe(true)
  expect(spinner.getAttribute('aria-hidden')).toBe('true')
  expect(spinner.getAttribute('aria-label')).toBeNull()
  expect(refresh.textContent).not.toContain('Loading')
  expect(isActionDisabled(refresh)).toBe(true)

  await screen.findByRole('checkbox', { name: /Select Release preference/ })
  expect(isActionDisabled(refresh)).toBe(false)
  expect(refresh.querySelector('[data-slot="spinner"]')).toBeNull()
  expect(refresh.querySelector('svg.lucide-refresh-cw')).toBeTruthy()
})
test('groups the bulk actions bar for assistive technology', async () => {
  render(() => <MemoryReview refreshDelayMs={0} client={client()} />)
  expect(screen.queryByRole('group', { name: 'Bulk-safe candidate actions' })).toBeNull()
  fireEvent.click(await screen.findByRole('checkbox', { name: /Select Release preference/ }))
  const bar = await screen.findByRole('group', { name: 'Bulk-safe candidate actions' })
  expect(bar.textContent).toContain('1/25 selected')
})
test('formats the expiry and evaluation timestamps like other app dates', async () => {
  render(() => <MemoryReview refreshDelayMs={0} client={client()} />)
  fireEvent.click(await screen.findByRole('button', { name: /Release preference/ }))
  expect(await screen.findByText(new Date(candidate.expires_at).toLocaleDateString())).toBeTruthy()
  expect(
    screen.getByText(new Date(candidate.consolidation.updated_at).toLocaleString())
  ).toBeTruthy()
  expect(screen.queryByText(candidate.expires_at)).toBeNull()
  expect(screen.queryByText(candidate.consolidation.updated_at)).toBeNull()
})
// bun:test cannot change the runtime's default locale, so run the page under a
// chosen one by supplying it wherever the code leaves the locale to the runtime.
// An explicit locale in the code still wins, and the expected text is produced
// from the real ICU data for that locale.
function useDefaultLocale(locale: string) {
  const toDate = Date.prototype.toLocaleDateString
  const toDateTime = Date.prototype.toLocaleString
  const spies = [
    spyOn(Date.prototype, 'toLocaleDateString').mockImplementation(function (
      this: Date,
      locales?: Intl.LocalesArgument,
      options?: Intl.DateTimeFormatOptions
    ) {
      return toDate.call(this, locales ?? locale, options)
    }),
    spyOn(Date.prototype, 'toLocaleString').mockImplementation(function (
      this: Date,
      locales?: Intl.LocalesArgument,
      options?: Intl.DateTimeFormatOptions
    ) {
      return toDateTime.call(this, locales ?? locale, options)
    }),
  ]
  return () => spies.forEach((spy) => spy.mockRestore())
}
for (const locale of ['de-DE', 'ja-JP']) {
  test(`shows the expiry and evaluation timestamps in the ${locale} locale`, async () => {
    const expected = {
      expires: new Date(candidate.expires_at).toLocaleDateString(locale),
      evaluated: new Date(candidate.consolidation.updated_at).toLocaleString(locale),
    }
    // The locales must really differ, or the assertions below prove nothing.
    expect(expected.expires).not.toBe(new Date(candidate.expires_at).toLocaleDateString('en-US'))
    expect(expected.evaluated).not.toBe(
      new Date(candidate.consolidation.updated_at).toLocaleString('en-US')
    )
    const restore = useDefaultLocale(locale)
    try {
      render(() => <MemoryReview refreshDelayMs={0} client={client()} />)
      fireEvent.click(await screen.findByRole('button', { name: /Release preference/ }))
      expect(await screen.findByText(expected.expires)).toBeTruthy()
      expect(screen.getByText(expected.evaluated)).toBeTruthy()
      expect(screen.queryByText(candidate.expires_at)).toBeNull()
      expect(screen.queryByText(candidate.consolidation.updated_at)).toBeNull()
    } finally {
      restore()
    }
  })
}
test('keeps an unparseable evaluation timestamp as written under a non-English locale', async () => {
  const api = client()
  api.listCandidates = () =>
    Promise.resolve([
      {
        ...candidate,
        expires_at: 'never',
        consolidation: { ...candidate.consolidation, updated_at: 'not-a-date' },
      },
    ])
  const restore = useDefaultLocale('de-DE')
  try {
    render(() => <MemoryReview refreshDelayMs={0} client={api} />)
    fireEvent.click(await screen.findByRole('button', { name: /Release preference/ }))
    expect(await screen.findByText('never')).toBeTruthy()
    expect(screen.getByText('not-a-date')).toBeTruthy()
  } finally {
    restore()
  }
})
test('keeps an unparseable stored timestamp as written', async () => {
  const api = client()
  api.listCandidates = () => Promise.resolve([{ ...candidate, expires_at: 'never' }])
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(await screen.findByRole('button', { name: /Release preference/ }))
  expect(await screen.findByText('never')).toBeTruthy()
})
test('reports review-only supersession without claiming a canonical write', async () => {
  const api = client()
  api.act = (_id, action) => {
    api.actions.push(action)
    return Promise.resolve({
      status: 'review',
      memory_id: null,
      decision: {
        decision: 'review',
        classification: 'contradiction',
        reason_code: 'conflict',
        explanation: 'Supersession requires review.',
      },
    })
  }
  const originalConfirm = window.confirm
  window.confirm = mock(() => true)
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(
    await screen.findByRole('button', {
      name: /Release preference/,
    })
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Review and supersede',
    })
  )
  const notice = await screen.findByText(/remain in review; no canonical memory changed/)
  // Review-only outcomes are announced without suggesting a successful canonical write.
  expect(notice.getAttribute('role')).toBe('status')
  expect(notice.className).not.toContain('success')
  window.confirm = originalConfirm
})
test('terminal candidates show stored outcome without reclassification or actions', async () => {
  const api = client()
  const terminal = {
    ...candidate,
    status: 'accepted',
    consolidation: {
      ...candidate.consolidation,
      status: 'complete',
      decision: 'approve',
      memory_id: 'memory-terminal',
      attempts: 2,
    },
  }
  api.listCandidates = () => Promise.resolve([terminal])
  let classifications = 0
  api.classifyCandidate = () => {
    classifications += 1
    return Promise.reject(new Error('must not classify terminal candidates'))
  }
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(
    await screen.findByRole('button', {
      name: /Release preference/,
    })
  )
  expect(await screen.findByText('memory-terminal')).toBeTruthy()
  expect(screen.getByText(/stored outcome is shown above/)).toBeTruthy()
  expect(
    screen.queryByRole('button', {
      name: 'Approve canonical memory',
    })
  ).toBeNull()
  expect(classifications).toBe(0)
})

const pendingCandidate = (id: string, title = id) => ({ ...candidate, id, title })

function renderConfirmed(ui: () => ReturnType<typeof MemoryReview>) {
  return render(() => <SettingsConfirmProvider>{ui()}</SettingsConfirmProvider>)
}

test('an approval the runtime could not store is not reported as recorded', async () => {
  for (const status of ['dead-letter', 'retry', 'rejected']) {
    const api = client()
    api.act = () =>
      Promise.resolve({
        status,
        memory_id: null,
        decision: {
          decision: 'auto-retain',
          classification: 'new',
          reason_code: 'low-risk',
          explanation: '',
        },
      })
    renderConfirmed(() => <MemoryReview refreshDelayMs={0} client={api} />)
    fireEvent.click(await screen.findByRole('button', { name: 'Approve canonical memory' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Continue' }))
    expect(
      await screen.findByText(
        '1 of 1 candidate(s) not stored; canonical memory did not change for those records.'
      )
    ).toBeTruthy()
    expect(screen.queryByText(/approve recorded/)).toBeNull()
    cleanup()
  }
})

test('a bulk action finishes and refreshes the queue when the search changes meanwhile', async () => {
  const api = client()
  const done = new Set<string>()
  const all = ['one', 'two', 'three'].map((id) => pendingCandidate(id))
  const rejected = new Map(all.map(({ id }) => [id, pendingCandidate(id)]))
  for (const item of rejected.values()) item.status = 'cancelled'
  api.listCandidates = () =>
    Promise.resolve(all.map((item) => (done.has(item.id) ? rejected.get(item.id)! : item)))
  const release: Array<() => void> = []
  api.act = (id) =>
    new Promise((resolve) =>
      release.push(() => {
        done.add(id)
        resolve({ status: 'cancelled', updated: true })
      })
    )
  renderConfirmed(() => <MemoryReview refreshDelayMs={0} client={api} />)
  for (const { title } of all)
    fireEvent.click(await screen.findByRole('checkbox', { name: `Select ${title}` }))
  fireEvent.click(screen.getByRole('button', { name: 'Reject selected' }))
  fireEvent.click(await screen.findByRole('button', { name: 'Continue' }))
  await waitFor(() => expect(release).toHaveLength(1))
  fireEvent.input(screen.getByRole('searchbox', { name: 'Search memory candidates' }), {
    target: { value: 'o' },
  })
  await waitFor(() =>
    expect(isActionDisabled(screen.getByRole('button', { name: 'Refresh' }))).toBe(true)
  )
  release[0]!()
  await waitFor(() => expect(release).toHaveLength(2))
  release[1]!()
  await waitFor(() => expect(release).toHaveLength(3))
  release[2]!()
  expect(await screen.findByText('reject recorded for 3 candidate(s).')).toBeTruthy()
  await waitFor(() =>
    expect(screen.getAllByRole('button', { name: /, rejected$/ })).toHaveLength(3)
  )
})

test('a search typed right after an approval still brings in the new canonical memory', async () => {
  const api = client()
  api.forget = () => Promise.resolve()
  let approved = false
  let finishExport!: () => void
  const { listCanonical } = api
  api.act = () => {
    approved = true
    return Promise.resolve({ status: 'accepted', memory_id: 'memory-2' })
  }
  let exportsHeld = 0
  api.listCanonical = async (project) => {
    const page = await listCanonical(project)
    if (!approved) return page
    if (exportsHeld++ === 0) await new Promise<void>((resolve) => (finishExport = resolve))
    return {
      ...page,
      memories: [...page.memories, { ...page.memories[0]!, id: 'memory-2', title: 'Newly stored' }],
    }
  }
  renderConfirmed(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(await screen.findByRole('button', { name: 'Approve canonical memory' }))
  fireEvent.click(await screen.findByRole('button', { name: 'Continue' }))
  await waitFor(() => expect(finishExport).toBeDefined())
  fireEvent.input(screen.getByRole('searchbox', { name: 'Search memory candidates' }), {
    target: { value: 'release' },
  })
  finishExport()
  expect(await screen.findByRole('checkbox', { name: 'Select memory Newly stored' })).toBeTruthy()
})

test('a refresh drops selections whose rows are gone', async () => {
  const api = client()
  let queue = [pendingCandidate('one'), pendingCandidate('two')]
  api.listCandidates = () => Promise.resolve(queue)
  let memories = await api.listCanonical().then((page) => page.memories)
  memories = [...memories, { ...memories[0]!, id: 'memory-2', title: 'Second memory' }]
  api.listCanonical = () => Promise.resolve({ memories, truncated: false })
  api.forget = () => Promise.resolve()
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(await screen.findByRole('checkbox', { name: 'Select one' }))
  fireEvent.click(screen.getByRole('checkbox', { name: 'Select two' }))
  fireEvent.click(screen.getByRole('checkbox', { name: 'Select memory Release preference' }))
  fireEvent.click(screen.getByRole('checkbox', { name: 'Select memory Second memory' }))
  expect(screen.getByText('2/25 selected')).toBeTruthy()
  expect(screen.getByRole('button', { name: 'Forget selected (2)' })).toBeTruthy()
  queue = [queue[1]!]
  memories = [memories[1]!]
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
  expect(await screen.findByText('1/25 selected')).toBeTruthy()
  expect(screen.getByRole('button', { name: 'Forget selected (1)' })).toBeTruthy()
})

test('choosing another candidate leaves the edit form of the previous one', async () => {
  const api = client()
  api.listCandidates = () =>
    Promise.resolve([pendingCandidate('one'), { ...pendingCandidate('two'), status: 'accepted' }])
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(await screen.findByRole('button', { name: 'Edit and approve' }))
  expect(screen.getByRole('textbox', { name: 'Proposed title' })).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: /^two, / }))
  await waitFor(() => expect(screen.getByRole('heading', { name: 'two' })).toBeTruthy())
  expect(screen.queryByRole('textbox', { name: 'Proposed title' })).toBeNull()
})

test('a refresh that started before a pause does not undo it', async () => {
  const api = client()
  render(() => <MemoryReview refreshDelayMs={0} client={api} />)
  await waitFor(() =>
    expect(isActionDisabled(screen.getByRole('button', { name: 'Pause consolidation' }))).toBe(
      false
    )
  )
  let finish!: (state: { paused: boolean; canControl: boolean }) => void
  api.getConsolidationState = () => new Promise((resolve) => (finish = resolve))
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
  await waitFor(() => expect(finish).toBeDefined())
  fireEvent.click(screen.getByRole('button', { name: 'Pause consolidation' }))
  await screen.findByRole('button', { name: 'Resume consolidation' })
  finish({ paused: false, canControl: true })
  await waitFor(() =>
    expect(isActionDisabled(screen.getByRole('button', { name: 'Refresh' }))).toBe(false)
  )
  expect(screen.getByRole('button', { name: 'Resume consolidation' })).toBeTruthy()
})

test('a bulk forget finishes when the search changes meanwhile', async () => {
  const api = client()
  const [base] = (await api.listCanonical()).memories
  let memories = [
    { ...base!, id: 'one', title: 'one' },
    { ...base!, id: 'two', title: 'two' },
  ]
  api.listCanonical = () => Promise.resolve({ memories, truncated: false })
  const release: Array<() => void> = []
  api.forget = (id) =>
    new Promise((resolve) =>
      release.push(() => {
        memories = memories.filter((memory) => memory.id !== id)
        resolve()
      })
    )
  renderConfirmed(() => <MemoryReview refreshDelayMs={0} client={api} />)
  fireEvent.click(await screen.findByRole('checkbox', { name: 'Select memory one' }))
  fireEvent.click(screen.getByRole('checkbox', { name: 'Select memory two' }))
  fireEvent.click(screen.getByRole('button', { name: 'Forget selected (2)' }))
  fireEvent.click(await screen.findByRole('button', { name: 'Continue' }))
  await waitFor(() => expect(release).toHaveLength(1))
  fireEvent.input(screen.getByRole('searchbox', { name: 'Search memory candidates' }), {
    target: { value: 'release' },
  })
  release[0]!()
  await waitFor(() => expect(release).toHaveLength(2))
  release[1]!()
  expect(await screen.findByText('2 of 2 memories forgotten.')).toBeTruthy()
  expect(screen.queryByRole('checkbox', { name: 'Select memory one' })).toBeNull()
})
