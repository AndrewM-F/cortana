import { isActionDisabled } from './test/actionState'
import { act } from './test/act'
import { searchField, submitSearch } from './test/searchMenu'
import { afterEach, expect, mock, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor, within } from './test/render'
import { demoEvidence, demoStatus } from './demo/demo'
import {
  answerResponse,
  canonicalDocument,
  firstDocumentsPage,
  secondDocumentsPage,
} from './test/fixtures'
import type {
  AnswerResponse,
  BrainDocument,
  BrainDocumentPage,
  BrainStatus,
  ContextBundle,
  ReflectResponse,
} from './types'

// Capture the real api module, then register a mock that delegates every export
// to a mutable state object so each test controls the network boundary.
const realApi = await import('./api/api')
type DocumentsCall = {
  project: string | undefined
  source: string | undefined
  query: string | undefined
  cursor: string | undefined
}
type Deferred<T> = {
  promise: Promise<T>
  resolve: (value: T) => void
  reject: (reason?: unknown) => void
}
function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((next, fail) => {
    resolve = next
    reject = fail
  })
  return {
    promise,
    resolve,
    reject,
  }
}
const state = {
  status: demoStatus as BrainStatus,
  statusRequest: null as (() => Promise<BrainStatus>) | null,
  documents: ((_project, _source, _query, cursor) =>
    Promise.resolve(cursor ? secondDocumentsPage : firstDocumentsPage)) as (
    project?: string,
    source?: string,
    query?: string,
    cursor?: string
  ) => Promise<BrainDocumentPage>,
  documentsCalls: [] as DocumentsCall[],
  answer: null as
    | ((
        query?: string,
        project?: string,
        source?: string,
        signal?: AbortSignal
      ) => Promise<AnswerResponse>)
    | null,
  getContext: null as
    | ((
        query: string,
        project?: string,
        source?: string,
        signal?: AbortSignal
      ) => Promise<ContextBundle>)
    | null,
  reflection: null as
    | ((objective: string, project?: string, source?: string) => Promise<ReflectResponse>)
    | null,
  reflectionCalls: [] as Array<{
    objective: string
    project?: string
    source?: string
  }>,
  getDocument: null as ((id: string, signal?: AbortSignal) => Promise<BrainDocument>) | null,
  document: canonicalDocument,
}
mock.module('./api/api', () => ({
  ...realApi,
  isDesktopApp: false,
  isDemoMode: false,
  getStatus: () => (state.statusRequest ? state.statusRequest() : Promise.resolve(state.status)),
  getDocuments: (project?: string, source?: string, query?: string, cursor?: string) => {
    state.documentsCalls.push({
      project,
      source,
      query,
      cursor,
    })
    return state.documents(project, source, query, cursor)
  },
  getAnswer: (query?: string, project?: string, source?: string, signal?: AbortSignal) =>
    state.answer
      ? state.answer(query, project, source, signal)
      : Promise.reject(new Error('Answer request failed (503)')),
  getDocument: (id: string, signal?: AbortSignal) =>
    state.getDocument
      ? state.getDocument(id, signal)
      : Promise.resolve({
          ...state.document,
          id,
        }),
  getContext: (query: string, project?: string, source?: string, signal?: AbortSignal) =>
    state.getContext
      ? state.getContext(query, project, source, signal)
      : Promise.reject(new Error('Context retrieval failed (503)')),
  getReflection: (objective: string, project?: string, source?: string) => {
    state.reflectionCalls.push({
      objective,
      project,
      source,
    })
    return state.reflection
      ? state.reflection(objective, project, source)
      : Promise.reject(new Error('Reflection failed (503)'))
  },
  getDesktopSettings: () => Promise.reject(new Error('Settings are available in Cortana Desktop')),
  getDesktopInfo: () =>
    Promise.reject(new Error('Desktop information is available in Cortana Desktop')),
}))
const { App } = await import('./App')
afterEach(async () => {
  await act(async () => {
    // Unmount before draining pending shell work so a late promise cannot
    // update the renderer after this test has finished.
    cleanup()
    await new Promise((resolve) => setTimeout(resolve, 0))
    await Promise.resolve()
    await Promise.resolve()
    await Promise.resolve()
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
  // Tests deliberately replace the API delegates with deferred or failing
  // handlers. Restore every mutable boundary after unmounting so this file's
  // evidence is order-independent when Bun runs the complete suite.
  state.statusRequest = null
  state.documents = (_project, _source, _query, cursor) =>
    Promise.resolve(cursor ? secondDocumentsPage : firstDocumentsPage)
  state.documentsCalls = []
  state.answer = null
  state.getContext = null
  state.reflection = null
  state.reflectionCalls = []
  state.getDocument = null
  window.innerWidth = 1024
})
async function flushAppBootstrap() {
  await act(async () => {
    await Promise.resolve()
    await Promise.resolve()
  })
}
async function chooseWorkspace(id: string) {
  // Menu triggers open on pointerdown.
  fireEvent.pointerDown(
    screen.getByRole('button', {
      name: /^Switch workspace/,
    })
  )
  const name = id[0].toUpperCase() + id.slice(1)
  const option = await screen.findByRole('menuitemradio', {
    // nosemgrep: javascript.lang.security.audit.detect-non-literal-regexp.detect-non-literal-regexp -- pattern built from a repo constant or escaped value, anchored; not attacker input
    name: new RegExp(name),
  })
  fireEvent.click(option)
}
// The mobile rail is a modal sheet; tests that drive it must wait for the sheet
// node rather than for a duration.
async function openMobileRail() {
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Toggle navigation',
    })
  )
  return (await waitFor(() => {
    const node = document.querySelector('[data-mobile="true"]')
    expect(node).not.toBeNull()
    return node as HTMLElement
  })) as HTMLElement
}

// The rail footer keeps one utilities trigger, so its destinations are reached
// through the menu: the trigger opens on pointerdown and an item selects on
// click.
async function openSidebarDestination(label: string) {
  fireEvent.pointerDown(
    screen.getByRole('button', {
      name: 'User settings',
    })
  )
  const item = await screen.findByRole('menuitem', {
    name: label === 'Settings' ? /^Settings\b/ : label,
  })
  fireEvent.click(item)
}
test('the shadcn renderer composes the real application shell and state', async () => {
  render(() => <App />)
  await flushAppBootstrap()
  const shell = document.querySelector('[data-m7-production-shell-ready]')
  expect(shell).not.toBeNull()
  expect(
    screen.getByRole('navigation', {
      name: 'Cortana navigation',
    })
  ).not.toBeNull()
  expect(
    screen
      .getByRole('button', {
        name: 'Knowledge',
      })
      .getAttribute('aria-current')
  ).toBe('page')
  expect(screen.getByRole('button', { name: 'Search and reflect' })).not.toBeNull()
  expect(
    screen.getByRole('contentinfo', {
      name: 'Application status',
    }).textContent
  ).toContain('9,834')
  fireEvent.pointerDown(
    screen.getByRole('button', {
      name: 'Actions',
    })
  )
  expect(
    await screen.findByRole('menuitem', {
      name: 'Open sources',
    })
  ).not.toBeNull()
  fireEvent.keyDown(document.activeElement ?? document.body, {
    key: 'Escape',
  })
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Inbox',
    })
  )
  // The loading surface must preserve the main landmark too.
  expect(screen.getByRole('main').id).toBe('app-main')
  // The activity inbox renders through async effects; a single macrotask
  // flush races it under parallel CI load, so wait for the heading.
  await waitFor(
    () =>
      expect(
        screen.getByRole('heading', {
          name: 'Inbox',
        })
      ).not.toBeNull(),
    { timeout: 10_000 }
  )
  expect(document.querySelector('[data-m7-activity-inbox]')).not.toBeNull()
  expect(document.querySelector('[data-slot="card"], [data-slot="empty"]')).not.toBeNull()
  expect(
    screen
      .getByRole('button', {
        name: 'Inbox',
      })
      .getAttribute('aria-current')
  ).toBe('page')
})
test('knowledge splitters keep their keyboard sizing and persist panel widths', async () => {
  const storedWidths = window.localStorage.getItem('cortana.pane-widths')
  window.localStorage.setItem('cortana.pane-widths', JSON.stringify({ source: 270, context: 350 }))
  window.innerWidth = 1280
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    const sourceSplitter = screen.getByRole('separator', { name: 'Resize sources panel' })
    expect(screen.queryByRole('separator', { name: 'Resize context panel' })).toBeNull()
    expect(sourceSplitter.getAttribute('aria-orientation')).toBe('vertical')
    const before = Number(sourceSplitter.getAttribute('aria-valuenow'))
    sourceSplitter.focus()
    fireEvent.keyDown(sourceSplitter, { key: 'ArrowRight' })
    fireEvent.keyDown(sourceSplitter, { key: 'ArrowRight' })
    await waitFor(() =>
      expect(Number(sourceSplitter.getAttribute('aria-valuenow'))).toBeGreaterThan(before)
    )
    // Each step resizes the pane; the widths are saved once the gesture ends.
    expect(JSON.parse(window.localStorage.getItem('cortana.pane-widths') ?? '{}')).toEqual({
      source: 270,
      context: 350,
    })
    fireEvent.keyUp(sourceSplitter, { key: 'ArrowRight' })
    const widths = JSON.parse(window.localStorage.getItem('cortana.pane-widths') ?? '{}') as {
      source: number
      context: number
    }
    expect(widths.source).toBeGreaterThan(270)
    expect(widths.context).toBe(350)
  } finally {
    if (storedWidths === null) window.localStorage.removeItem('cortana.pane-widths')
    else window.localStorage.setItem('cortana.pane-widths', storedWidths)
  }
})
test('wide knowledge layout exposes an accessible context splitter', async () => {
  const storedWidths = window.localStorage.getItem('cortana.pane-widths')
  window.localStorage.setItem('cortana.pane-widths', JSON.stringify({ source: 270, context: 350 }))
  window.innerWidth = 1440
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    const contextSplitter = screen.getByRole('separator', { name: 'Resize context panel' })
    const before = Number(contextSplitter.getAttribute('aria-valuenow'))
    // aria-valuenow is the pane's width, and the handle sits on its left edge:
    // moving the handle left widens the pane.
    contextSplitter.focus()
    fireEvent.keyDown(contextSplitter, { key: 'ArrowLeft' })
    await waitFor(() =>
      expect(Number(contextSplitter.getAttribute('aria-valuenow'))).toBeGreaterThan(before)
    )
    fireEvent.keyUp(contextSplitter, { key: 'ArrowLeft' })
    const widths = JSON.parse(window.localStorage.getItem('cortana.pane-widths') ?? '{}') as {
      context: number
    }
    expect(widths.context).toBeGreaterThan(350)
  } finally {
    if (storedWidths === null) window.localStorage.removeItem('cortana.pane-widths')
    else window.localStorage.setItem('cortana.pane-widths', storedWidths)
  }
})
test('mobile knowledge panels stay in Sheet boundaries without desktop splitters', async () => {
  window.innerWidth = 320
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  expect(screen.queryByRole('separator', { name: 'Resize sources panel' })).toBeNull()
  expect(screen.queryByRole('separator', { name: 'Resize context panel' })).toBeNull()
  expect(document.querySelector('[data-slot="app-shell-content"]')).not.toBeNull()
})
const searchInput = () => searchField()
const searchHint = () => searchInput().closest('form')?.querySelector('kbd') ?? null
test('the search shortcut hint is hidden on a mobile window and shown on a wide one', async () => {
  window.innerWidth = 1440
  const wide = render(() => <App />)
  await waitFor(() => expect(searchInput()).toBeTruthy())
  await waitFor(() => expect(searchHint()).not.toBeNull())
  wide.unmount()
  window.innerWidth = 320
  render(() => <App />)
  await waitFor(() => expect(searchInput()).toBeTruthy())
  await flushAppBootstrap()
  await waitFor(() => expect(screen.queryByText('Searching')).toBeNull())
  expect(searchHint()).toBeNull()
})
test('source settings focus handoff completes after the mobile sources sheet closes', async () => {
  window.innerWidth = 320
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )

  fireEvent.pointerDown(screen.getByRole('button', { name: 'Actions' }))
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Open sources' }))
  await screen.findByRole('dialog', { name: 'Sources and documents' })
  fireEvent.click(await screen.findByRole('button', { name: 'Source settings' }))
  await waitFor(() =>
    expect(screen.queryByRole('dialog', { name: 'Sources and documents' })).toBeNull()
  )
  await waitFor(() => {
    const settings = document.querySelector('.settings-view:not([aria-busy])')
    // Check identity without serializing the entire DOM on a retry.
    expect(settings !== null && document.activeElement === settings).toBe(true)
  })
})
test('a pending settings focus retry yields to newer keyboard input', async () => {
  window.innerWidth = 1440
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )

  fireEvent.pointerDown(screen.getByRole('button', { name: 'Actions' }))
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Open sources' }))
  fireEvent.click(await screen.findByRole('button', { name: 'Source settings' }))

  const settings = document.querySelector('.settings-view')
  expect(settings).not.toBeNull()
  // Model the transient aria-busy placeholder while the lazy settings view mounts.
  settings!.setAttribute('aria-busy', 'true')
  await act(async () => new Promise((resolve) => setTimeout(resolve, 20)))
  expect(document.activeElement).not.toBe(settings)

  fireEvent.keyDown(document, { key: 'Tab' })
  settings!.removeAttribute('aria-busy')
  await act(async () => new Promise((resolve) => setTimeout(resolve, 30)))

  expect(document.activeElement === settings).toBe(false)
})
test('mobile navigation dismisses after selecting the current destination', async () => {
  window.innerWidth = 320
  render(() => <App />)
  await flushAppBootstrap()
  await act(async () => new Promise((resolve) => setTimeout(resolve, 20)))
  expect(window.innerWidth).toBe(320)
  expect(
    screen.queryByRole('navigation', {
      name: 'Cortana navigation',
    })
  ).toBeNull()
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Toggle navigation',
    })
  )
  // The sheet mounts through async effects; a fixed flush races it under
  // parallel CI load.
  await waitFor(() => expect(document.querySelector('[data-mobile="true"]')).not.toBeNull())
  await waitFor(() =>
    expect(
      screen.getByRole('navigation', {
        name: 'Cortana navigation',
      })
    ).not.toBeNull()
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Inbox',
    })
  )
  // The sheet restores aria-hidden after it
  // closes, so the destination can briefly be unreachable by role.
  await waitFor(() => expect(document.querySelector('[data-mobile="true"]')).toBeNull())
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Inbox',
      })
    ).not.toBeNull()
  )
})
test('mobile navigation lists workspaces as rows rather than a hidden menu', async () => {
  window.innerWidth = 320
  render(() => <App />)
  await flushAppBootstrap()
  const sheet = await openMobileRail()
  // A dropdown opened inside the modal sheet lands outside its aria-hidden
  // subtree, so the sheet lists the workspaces as rows instead of a trigger.
  // The workspace picker itself moved into the title bar, which is why the
  // assertion is scoped to the sheet rather than the screen.
  expect(
    within(sheet).queryByRole('button', {
      name: /^Switch workspace/,
    })
  ).toBeNull()
  fireEvent.click(
    within(sheet).getByRole('button', {
      name: 'Personal',
    })
  )
  // Selecting a workspace closes the rail; reopening marks it current, which is
  // only observable to assistive tech if the rows stayed inside the sheet.
  await waitFor(() => expect(document.querySelector('[data-mobile="true"]')).toBeNull())
  const reopened = await openMobileRail()
  expect(
    within(reopened)
      .getByRole('button', {
        name: 'Personal',
      })
      .getAttribute('aria-current')
  ).toBe('page')
})
test('Reflect presents grounded reflection separately from ordinary search', async () => {
  window.localStorage.setItem('cortana.workspace-selection.v1', 'work')
  state.reflection = (objective, project) =>
    Promise.resolve({
      contract_version: 'memory-reflection.v1',
      request_digest: 'request-digest',
      status: 'completed',
      objective,
      project,
      memory_revision: 9,
      privacy_scope_digest: 'scope-digest',
      provider: {
        policy: 'deterministic-only',
        selected: 'deterministic',
        status: 'succeeded',
      },
      claims: [
        {
          text: 'The launch checklist requires a rollback owner.',
          supporting_memory_ids: ['memory-1'],
          supporting_evidence_ids: [],
        },
      ],
      patterns: [],
      tensions: [],
      recommendations: [
        {
          statement: 'Assign the rollback owner before launch.',
          supporting_memory_ids: ['memory-1'],
        },
      ],
      chronology: [],
      proposed_candidates: [],
      derived_representations: [],
      memory_relations: [],
      evidence_ids: [],
      metrics: {
        memories_considered: 1,
        memories_included: 1,
        evidence_considered: 0,
        evidence_included: 0,
        estimated_tokens: 24,
        canonical_memory_mutated: false,
      },
    })
  render(() => <App />)
  await waitFor(() => expect(screen.getByText('Choose a document')).toBeTruthy())
  await waitFor(() => expect(state.documentsCalls.at(-1)?.project).toBeTruthy())
  await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())
  const input = searchField()
  fireEvent.input(input, {
    target: {
      value: 'Review launch risk',
    },
  })
  expect((input as HTMLInputElement).value).toBe('Review launch risk')
  const reflectButton = screen.getByRole('button', {
    name: 'Reflect on this objective',
  })
  await waitFor(() => expect(isActionDisabled(reflectButton)).toBe(false))
  fireEvent.click(reflectButton)
  await waitFor(() => expect(state.reflectionCalls).toHaveLength(1))
  expect(state.reflectionCalls[0]?.objective).toBe('Review launch risk')
  await waitFor(() =>
    expect(screen.getByText('The launch checklist requires a rollback owner.')).toBeTruthy()
  )
  expect(screen.getAllByText(/Supporting memory: memory-1/).length).toBeGreaterThan(0)
  expect(state.answer).toBeNull()
})
test('provides a keyboard skip link to the active main surface', async () => {
  render(() => <App />)
  await flushAppBootstrap()
  const skipLink = screen.getByRole('link', {
    name: 'Skip to content',
  })
  expect(skipLink.getAttribute('href')).toBe('#app-main')
  expect(document.getElementById('app-main')).toBeTruthy()
})
test('workspace and source selection scopes the source tree and document requests', async () => {
  state.documentsCalls = []
  window.localStorage.setItem('cortana.workspace-selection.v1', 'personal')
  window.localStorage.removeItem('cortana.source-selection.v1')
  render(() => <App />)
  await flushAppBootstrap()

  // Sources are scoped to the primary workspace by default.
  const primaryWorkspace =
    window.localStorage.getItem('cortana.workspace-selection.v1') === 'work' ? 'work' : 'personal'
  expect(primaryWorkspace).toBeTruthy()

  // Primary workspace sources render, while other workspace sources are hidden.
  if (primaryWorkspace === 'work') {
    await waitFor(() =>
      expect(
        screen.getByRole('treeitem', {
          name: /^work-code/,
        })
      ).toBeTruthy()
    )
    expect(
      screen.queryByRole('treeitem', {
        name: /^personal-notes/,
      })
    ).toBeNull()
  } else {
    await waitFor(() =>
      expect(
        screen.getByRole('treeitem', {
          name: /^personal-notes/,
        })
      ).toBeTruthy()
    )
    expect(
      screen.queryByRole('treeitem', {
        name: /^work-code/,
      })
    ).toBeNull()
  }
  const targetWorkspace = primaryWorkspace === 'personal' ? 'work' : 'personal'
  const targetWorkspaceSource = new RegExp(
    `^${targetWorkspace === 'work' ? 'work-code' : 'personal-notes'}`
  )

  // Selecting a workspace filters the source tree to that project.
  await chooseWorkspace(targetWorkspace)
  await waitFor(() => expect(screen.queryByRole('menuitemradio')).toBeNull())
  const primaryHiddenSource = new RegExp(
    `^${primaryWorkspace === 'work' ? 'work-code' : 'personal-notes'}`
  )
  expect(
    screen.queryByRole('treeitem', {
      name: primaryHiddenSource,
    })
  ).toBeNull()
  await waitFor(() =>
    expect(
      screen.getByRole('treeitem', {
        name: targetWorkspaceSource,
      })
    ).toBeTruthy()
  )
  expect(state.documentsCalls.at(-1)).toEqual({
    project: targetWorkspace,
    source: undefined,
    query: undefined,
    cursor: undefined,
  })

  // Selecting a source inside the workspace presses it and rescopes documents.
  const firstSource = screen.getByRole('treeitem', {
    name: targetWorkspaceSource,
  })
  fireEvent.click(firstSource)
  await waitFor(() =>
    expect(
      screen
        .getByRole('treeitem', {
          name: targetWorkspaceSource,
        })
        .getAttribute('aria-selected')
    ).toBe('true')
  )
  expect(state.documentsCalls.at(-1)).toEqual({
    project: targetWorkspace,
    source: targetWorkspace === 'work' ? 'work-code' : 'personal-notes',
    query: undefined,
    cursor: undefined,
  })

  // Clicking the same source again toggles the selection off.
  fireEvent.click(
    screen.getByRole('treeitem', {
      name: targetWorkspaceSource,
    })
  )
  await waitFor(() =>
    expect(
      screen
        .getByRole('treeitem', {
          name: targetWorkspaceSource,
        })
        .getAttribute('aria-selected')
    ).toBe('false')
  )
  expect(state.documentsCalls.at(-1)?.source).toBeUndefined()
}, 10_000)
test('document filter bounds requests to the native query byte budget', async () => {
  const longUnicodeQuery = 'é'.repeat(200)
  const expectedQuery = (() => {
    const parts: string[] = []
    let bytes = 0
    for (const token of longUnicodeQuery) {
      const tokenBytes = new TextEncoder().encode(token).length
      if (bytes + tokenBytes > 256) break
      bytes += tokenBytes
      parts.push(token)
    }
    return parts.join('')
  })()
  state.documentsCalls = []
  render(() => <App />)
  const filter = await screen.findByRole('textbox', {
    name: 'Filter documents',
  })
  fireEvent.input(filter, {
    target: {
      value: longUnicodeQuery,
    },
  })
  await waitFor(() => expect(state.documentsCalls.at(-1)?.query).toBe(expectedQuery))
  const lastQuery = state.documentsCalls.at(-1)?.query ?? ''
  expect(new TextEncoder().encode(lastQuery).length).toBeLessThanOrEqual(256)
  expect(new TextEncoder().encode(longUnicodeQuery).length).toBeGreaterThan(256)
  expect(lastQuery).toBe(expectedQuery)
  expect(new TextEncoder().encode(lastQuery).length).toBeLessThan(
    new TextEncoder().encode(longUnicodeQuery).length
  )

  // Unicode characters should be counted as UTF-8 bytes, not code points.
  expect(lastQuery.length).toBeLessThan(longUnicodeQuery.length)
})
test('changing workspace clears evidence from the previous security scope', async () => {
  state.answer = () =>
    Promise.resolve({
      ...answerResponse,
      query: 'private release query',
    })
  try {
    render(() => <App />)
    const input = searchField()
    fireEvent.input(input, {
      target: {
        value: 'private release query',
      },
    })
    fireEvent.submit(input.closest('form')!)
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          level: 1,
          name: 'private release query',
        })
      ).toBeTruthy()
    )
    await chooseWorkspace('work')
    await waitFor(() =>
      expect(
        screen.queryByRole('heading', {
          level: 1,
          name: 'private release query',
        })
      ).toBeNull()
    )
    expect(screen.getByText('Choose a document')).toBeTruthy()
  } finally {
    state.answer = null
  }
})
test('keyset pagination appends the next page and document selection opens the canonical view', async () => {
  state.documentsCalls = []
  render(() => <App />)

  // First keyset page renders; the explicit load-more action is available.
  await waitFor(() =>
    expect(
      screen.getByRole('option', {
        name: /How do releases work/,
      })
    ).toBeTruthy()
  )
  // The first status snapshot can replace the initial empty workspace scope
  // with the primary workspace. Wait for that scoped request to settle before
  // exercising pagination; otherwise a click can race the scope refresh and
  // its response is correctly discarded as stale.
  await waitFor(() => expect(state.documentsCalls.at(-1)?.cursor).toBeUndefined())
  await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())
  expect(
    screen.getByRole('option', {
      name: /Deployment playbook/,
    })
  ).toBeTruthy()
  // The scoped request's response is committed on the next flush, after
  // the loading text is gone, so the action may arrive a beat later.
  expect(
    await screen.findByRole('button', {
      name: 'Load next page',
    })
  ).toBeTruthy()
  expect(screen.getByText('2 loaded')).toBeTruthy()

  // Loading the next keyset page appends the new document and consumes the cursor.
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Load next page',
    })
  )
  await waitFor(() => expect(screen.getByText('3 loaded')).toBeTruthy())
  expect(state.documentsCalls.at(-1)?.cursor).toBe('cursor-2')
  expect(
    screen.getByRole('option', {
      name: /Slack: #releases/,
    })
  ).toBeTruthy()
  // The cursor is consumed, so the load-more action disappears.
  await waitFor(() =>
    expect(
      screen.queryByRole('button', {
        name: 'Load next page',
      })
    ).toBeNull()
  )
  await waitFor(() => expect(screen.queryByText('Loading more…')).toBeNull())

  // Selecting a document fetches the canonical record and renders it.
  fireEvent.click(
    screen.getByRole('option', {
      name: /Deployment playbook/,
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Deployment playbook',
      })
    ).toBeTruthy()
  )
  expect(
    screen
      .getByRole('option', {
        name: /Deployment playbook/,
      })
      .getAttribute('aria-selected')
  ).toBe('true')
  expect(screen.getByText(/^work · work-code · /)).toBeTruthy()
  expect(screen.getByText(/Merge into main only after unit, integration/)).toBeTruthy()
  expect(screen.getByText(/Observe the release before closing it/)).toBeTruthy()
  expect(screen.getByText('Backlinks')).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: /Deployment rollback checklist/,
    })
  ).toBeTruthy()
  expect(screen.getByText('Surrounding documents')).toBeTruthy()
  expect(screen.getByText(/Canonical content protected by workspace ACLs/)).toBeTruthy()
  // Document tabs switch to the canonical document view.
  expect(
    screen.getByRole('tab', {
      name: /Document/,
    })
  ).toBeTruthy()

  // The document action is local and explicit rather than a dead decorative button.
  const favorite = screen.getByRole('button', {
    name: 'Add favorite',
  })
  expect(favorite.getAttribute('aria-pressed')).toBe('false')
  fireEvent.click(favorite)
  expect(
    screen
      .getByRole('button', {
        name: 'Remove favorite',
      })
      .getAttribute('aria-pressed')
  ).toBe('true')
  fireEvent.click(
    screen.getByRole('button', {
      name: /Deployment rollback checklist/,
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('button', {
        name: 'Add favorite',
      })
    ).toBeTruthy()
  )
})
test('settings navigation explains the desktop-only view in web mode', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(
      screen.getByRole('button', {
        name: 'User settings',
      })
    ).toBeTruthy()
  )
  await openSidebarDestination('Settings')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Desktop settings',
      })
    ).toBeTruthy()
  )
  expect(screen.getByText(/Install Cortana Desktop to manage settings/)).toBeTruthy()
  // The desktop-only updates shortcut must not appear in the web footer.
  expect(
    screen.queryByRole('button', {
      name: /Updates/,
    })
  ).toBeNull()

  // Navigating back returns to the knowledge workspace.
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Knowledge',
    })
  )
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
})
test('a failed search surfaces the error state and Try again recovers', async () => {
  state.answer = () => Promise.reject(new Error('Answer request failed (503)'))
  render(() => <App />)
  await waitFor(() => expect(screen.getByText('Choose a document')).toBeTruthy())
  const input = searchField()
  fireEvent.input(input, {
    target: {
      value: 'release cadence',
    },
  })
  fireEvent.submit(input.closest('form')!)
  await waitFor(() => expect(screen.getByText('Cortana could not reach the brain')).toBeTruthy())
  expect(screen.getByText(/Answer request failed \(503\)/)).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: 'Try again',
    })
  ).toBeTruthy()

  // The same query succeeds on retry and the synthesized answer renders.
  state.answer = () => Promise.resolve(answerResponse)
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Try again',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'release cadence',
      })
    ).toBeTruthy()
  )
  expect(screen.getByText(/Merge short-lived changes into main/)).toBeTruthy()
  expect(screen.getByText('Read-only preview')).toBeTruthy()
  expect(screen.getByText('4 cited passages')).toBeTruthy()
})
test('stale search responses do not overwrite the latest query', async () => {
  const oldSearch = deferred<AnswerResponse>()
  const freshSearch = deferred<AnswerResponse>()
  state.answer = (query?: string) => {
    if (query === 'first query') return oldSearch.promise
    if (query === 'latest query') return freshSearch.promise
    return Promise.resolve(answerResponse)
  }
  render(() => <App />)
  submitSearch('first query')
  submitSearch('latest query')
  freshSearch.resolve({
    ...answerResponse,
    query: 'latest query',
    answer: 'Fresh answer content',
    evidence: demoEvidence,
  })
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'latest query',
      })
    ).toBeTruthy()
  )
  oldSearch.resolve({
    ...answerResponse,
    query: 'first query',
    answer: 'Stale answer content',
    evidence: demoEvidence,
  })
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'latest query',
      })
    ).toBeTruthy()
  )
  expect(screen.getByText('Fresh answer content')).toBeTruthy()
  expect(screen.queryByText('Stale answer content')).toBeNull()
})
test('initial status completion does not hide a search that started first', async () => {
  const status = deferred<BrainStatus>()
  const answer = deferred<AnswerResponse>()
  state.statusRequest = () => status.promise
  state.answer = () => answer.promise
  try {
    render(() => <App />)
    const input = searchField()
    fireEvent.input(input, {
      target: {
        value: 'status race query',
      },
    })
    fireEvent.submit(input.closest('form')!)

    // Health can arrive after the query has started, but the query remains
    // visibly in flight until its own response settles.
    status.resolve(demoStatus)
    await waitFor(() => expect(screen.getByText('Searching your brain')).toBeTruthy())
    answer.resolve({
      ...answerResponse,
      query: 'status race query',
    })
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'status race query',
        })
      ).toBeTruthy()
    )
  } finally {
    state.statusRequest = null
    state.answer = null
  }
})
for (const outcome of ['success', 'failure']) {
  test(`filtering out a pending document discards its late ${outcome}`, async () => {
    const pending = deferred<BrainDocument>()
    state.getDocument = () => pending.promise
    state.documents = (_project, _source, query) =>
      Promise.resolve(
        query
          ? { documents: firstDocumentsPage.documents.slice(0, 1), next_cursor: null }
          : firstDocumentsPage
      )
    render(() => <App />)
    fireEvent.click(await screen.findByRole('option', { name: /Deployment playbook/ }))
    await screen.findByText('Opening document')
    fireEvent.input(screen.getByRole('textbox', { name: 'Filter documents' }), {
      target: { value: 'releases' },
    })
    await screen.findByText('1 loaded')
    expect(screen.queryByRole('option', { name: /Deployment playbook/ })).toBeNull()
    expect(screen.queryByText('Opening document')).toBeNull()

    await act(async () => {
      if (outcome === 'success') pending.resolve(canonicalDocument)
      else pending.reject(new Error('Document read failed (502)'))
      await pending.promise.catch(() => {})
    })
    expect(screen.getByText('Choose a document')).toBeTruthy()
    expect(screen.queryByText(/Document read failed/)).toBeNull()
    expect(screen.queryByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeNull()
  })
}

test('stale document responses do not overwrite the currently selected document', async () => {
  const staleDocument = deferred<BrainDocument>()
  const freshDocument = deferred<BrainDocument>()
  const first = firstDocumentsPage.documents[0]
  const second = firstDocumentsPage.documents[1]
  state.getDocument = (id: string) => {
    if (id === first.id) return staleDocument.promise
    if (id === second.id) return freshDocument.promise
    return Promise.resolve({
      ...canonicalDocument,
      id,
    })
  }
  render(() => <App />)
  await waitFor(() =>
    expect(
      screen.getByRole('option', {
        name: /How do releases work/,
      })
    ).toBeTruthy()
  )
  fireEvent.click(
    screen.getByRole('option', {
      name: /How do releases work/,
    })
  )
  fireEvent.click(
    screen.getByRole('option', {
      name: /Deployment playbook/,
    })
  )
  freshDocument.resolve({
    ...canonicalDocument,
    id: second.id,
    title: 'Freshly selected document',
    source: second.source,
    source_id: second.source_id,
    updated_at: second.updated_at,
    project: second.project,
  })
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Freshly selected document',
      })
    ).toBeTruthy()
  )
  staleDocument.resolve({
    ...canonicalDocument,
    id: first.id,
    title: 'Stale document result',
    source: first.source,
    source_id: first.source_id,
    updated_at: first.updated_at,
    project: first.project,
  })
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Freshly selected document',
      })
    ).toBeTruthy()
  )
  expect(screen.queryByText('Stale document result')).toBeNull()
})

// This deliberately holds two context requests open while the shell changes
// workspace scope. Under the full isolated suite, renderer scheduling can
// exceed Bun's 5-second default even though the race itself is bounded.
test('scope-changed context request does not overwrite newer state', async () => {
  const oldContext = deferred<ContextBundle>()
  const newContext = deferred<ContextBundle>()
  const oldBundle: ContextBundle = {
    query: 'first context query',
    context: 'Old context',
    evidence: [
      {
        ...demoEvidence[1],
        chunk_id: 'stale-context-chunk',
        title: 'Stale context evidence',
      },
    ],
    metrics: {
      retrieved: 1,
      included: 1,
      omitted: 0,
      estimated_tokens: 11,
      max_tokens: 8000,
    },
  }
  const newBundle: ContextBundle = {
    query: 'first context query',
    context: 'Fresh context',
    evidence: [
      {
        ...demoEvidence[0],
        chunk_id: 'fresh-context-chunk',
        title: 'Fresh context evidence',
      },
    ],
    metrics: {
      retrieved: 1,
      included: 1,
      omitted: 0,
      estimated_tokens: 19,
      max_tokens: 8000,
    },
  }
  state.answer = () => Promise.resolve(answerResponse)
  state.getContext = (_query, project?: string) => {
    if (project === 'work') return newContext.promise
    return oldContext.promise
  }
  render(() => <App />)
  const input = searchField()
  fireEvent.input(input, {
    target: {
      value: 'first context query',
    },
  })
  fireEvent.submit(input.closest('form')!)
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'first context query',
      })
    ).toBeTruthy()
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Agent tools',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Agent tools',
      })
    ).toBeTruthy()
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Retrieve context',
    })
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Knowledge',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'first context query',
      })
    ).toBeTruthy()
  )
  await chooseWorkspace('work')
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Agent tools',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Agent tools',
      })
    ).toBeTruthy()
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Retrieve context',
    })
  )
  newContext.resolve(newBundle)
  oldContext.resolve(oldBundle)
  await waitFor(() => expect(screen.getByText('Fresh context evidence')).toBeTruthy())
  expect(screen.queryByText('Stale context evidence')).toBeNull()
  await flushAppBootstrap()
}, 10_000)

test('document retry issues a fresh scoped request after a failure', async () => {
  let failing = true
  state.documents = () =>
    failing
      ? Promise.reject(new Error('Documents unavailable'))
      : Promise.resolve(firstDocumentsPage)
  render(() => <App />)
  await flushAppBootstrap()
  await waitFor(() => expect(screen.getByText(/Documents unavailable/)).toBeTruthy())
  const callsBefore = state.documentsCalls.length
  failing = false
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Retry documents',
    })
  )
  // The retry nonce must reach the fetch effect; before the merged effect the
  // click only cleared state and no new request was issued.
  await waitFor(() => expect(state.documentsCalls.length).toBeGreaterThan(callsBefore))
  await waitFor(() =>
    expect(
      screen.getByRole('option', {
        name: /How do releases work/,
      })
    ).toBeTruthy()
  )
})
test('switching between populated document filters starts each list at the top', async () => {
  state.documents = (_project, _source, query) =>
    Promise.resolve({
      documents: Array.from({ length: 100 }, (_, index) => ({
        ...firstDocumentsPage.documents[0],
        id: `${query || 'all'}-${index}`,
        title: `${query || 'all'} document ${index}`,
      })),
      next_cursor: null,
    })
  render(() => <App />)
  await screen.findByRole('option', { name: /all document 0/ })
  const list = screen.getByRole('listbox', { name: 'Documents' })
  const filter = screen.getByRole('textbox', { name: 'Filter documents' })
  for (const query of ['releases', '']) {
    list.scrollTop = 1_400
    fireEvent.scroll(list)
    await screen.findByRole('option', { name: /document 50/ })
    fireEvent.input(filter, { target: { value: query } })
    await screen.findAllByRole('option', { name: query ? /releases document/ : /all document/ })
    expect(list.scrollTop).toBe(0)
    expect(screen.getByRole('option', { name: /document 0/ })).toBeTruthy()
    expect(document.body.contains(list)).toBe(true)
  }
})

test('returning to a document scope restores the cached page while revalidating', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(
      screen.getByRole('option', {
        name: /How do releases work/,
      })
    ).toBeTruthy()
  )
  // Wait for the initial workspace-scope refresh to settle so the scope is
  // stable before exercising the round trip.
  await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())

  const filter = screen.getByRole('textbox', {
    name: 'Filter documents',
  })
  const emptyPage: BrainDocumentPage = {
    documents: [],
    next_cursor: null,
  }
  state.documents = (_project, _source, query) =>
    Promise.resolve(query ? emptyPage : firstDocumentsPage)
  fireEvent.input(filter, {
    target: {
      value: 'zzzz',
    },
  })
  await waitFor(() => expect(state.documentsCalls.at(-1)?.query).toBe('zzzz'))
  await waitFor(() =>
    expect(
      screen.queryByRole('option', {
        name: /How do releases work/,
      })
    ).toBeNull()
  )

  // Returning to the original scope paints the remembered page immediately
  // while the revalidation request is still in flight.
  const revalidation = deferred<BrainDocumentPage>()
  state.documents = (_project, _source, query) =>
    query ? Promise.resolve(emptyPage) : revalidation.promise
  fireEvent.input(filter, {
    target: {
      value: '',
    },
  })
  await waitFor(() => expect(state.documentsCalls.at(-1)?.query).toBeUndefined())
  await waitFor(() =>
    expect(
      screen.getByRole('option', {
        name: /How do releases work/,
      })
    ).toBeTruthy()
  )
  revalidation.resolve(firstDocumentsPage)
  await waitFor(() =>
    expect(
      screen.getByRole('option', {
        name: /How do releases work/,
      })
    ).toBeTruthy()
  )
})

test('switching to a remembered workspace keeps the document rows mounted', async () => {
  const personalPage: BrainDocumentPage = { ...firstDocumentsPage, next_cursor: null }
  state.documents = (project) =>
    Promise.resolve(project === 'work' ? secondDocumentsPage : personalPage)
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('option', { name: /How do releases work/ })).toBeTruthy()
  )
  await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())
  await chooseWorkspace('work')
  await waitFor(() => expect(screen.getByRole('option', { name: /Slack: #releases/ })).toBeTruthy())
  await chooseWorkspace('personal')
  await waitFor(() =>
    expect(screen.getByRole('option', { name: /How do releases work/ })).toBeTruthy()
  )
  await waitFor(() => expect(state.documentsCalls.at(-1)?.project).toBe('personal'))
  const row = screen.getByRole('option', { name: /How do releases work/ })

  // Both scopes are remembered now. The switch paints the remembered list
  // straight away, rebinding the mounted row instead of emptying the list and
  // rebuilding every row from the same snapshot.
  const revalidation = deferred<BrainDocumentPage>()
  state.documents = () => revalidation.promise
  await chooseWorkspace('work')
  const rebound = screen.getByRole('option', { name: /Slack: #releases/ })
  expect(rebound).toBe(row)
  expect(screen.queryByText('Loading documents…')).toBeNull()
  revalidation.resolve(secondDocumentsPage)
  await flushAppBootstrap()
  expect(screen.getByRole('option', { name: /Slack: #releases/ })).toBe(row)
})

test('loading the next page appends only documents that are not already listed', async () => {
  const [first, second] = firstDocumentsPage.documents
  state.documents = (_project, _source, _query, cursor) =>
    Promise.resolve(
      cursor
        ? { documents: [second, ...secondDocumentsPage.documents], next_cursor: null }
        : firstDocumentsPage
    )
  render(() => <App />)
  await waitFor(() => expect(screen.getByText('2 loaded')).toBeTruthy())
  await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())
  fireEvent.click(await screen.findByRole('button', { name: 'Load next page' }))
  await waitFor(() => expect(screen.getByText('3 loaded')).toBeTruthy())
  expect(
    screen.getAllByRole('option').map((option) => option.getAttribute('data-m7-document-row'))
  ).toEqual([first.id, second.id, secondDocumentsPage.documents[0].id])
})

test('revalidating a remembered scope keeps the pages loaded beyond the first', async () => {
  const emptyPage: BrainDocumentPage = { documents: [], next_cursor: null }
  state.documents = (_project, _source, query, cursor) =>
    Promise.resolve(query ? emptyPage : cursor ? secondDocumentsPage : firstDocumentsPage)
  render(() => <App />)
  await waitFor(() => expect(screen.getByText('2 loaded')).toBeTruthy())
  await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())
  fireEvent.click(await screen.findByRole('button', { name: 'Load next page' }))
  await waitFor(() => expect(screen.getByText('3 loaded')).toBeTruthy())

  const filter = screen.getByRole('textbox', { name: 'Filter documents' })
  fireEvent.input(filter, { target: { value: 'zzzz' } })
  await waitFor(() => expect(screen.getByText('0 loaded')).toBeTruthy())
  fireEvent.input(filter, { target: { value: '' } })
  await waitFor(() => expect(state.documentsCalls.at(-1)?.query).toBeUndefined())
  await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())
  await flushAppBootstrap()
  // The unchanged first page revalidates the remembered window in place.
  expect(screen.getByText('3 loaded')).toBeTruthy()
  expect(screen.getByRole('option', { name: /Slack: #releases/ })).toBeTruthy()
  expect(screen.queryByRole('button', { name: 'Load next page' })).toBeNull()
})

test('revalidating a remembered scope updates a changed summary on its mounted row', async () => {
  const emptyPage: BrainDocumentPage = { documents: [], next_cursor: null }
  // Copies: the list store merges revalidated summaries into the ones it holds.
  const [changed, unchanged] = firstDocumentsPage.documents.map((item) => ({ ...item }))
  const originalTitle = changed.title
  let revalidated = false
  state.documents = (_project, _source, query) =>
    Promise.resolve(
      query
        ? emptyPage
        : revalidated
          ? {
              ...firstDocumentsPage,
              documents: [{ ...changed, title: 'Renamed' }, { ...unchanged }],
            }
          : { ...firstDocumentsPage, documents: [changed, unchanged] }
    )
  render(() => <App />)
  const changedRow = await screen.findByRole('option', { name: /How do releases work/ })
  const unchangedRow = screen.getByRole('option', { name: new RegExp(unchanged.title) })
  await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())

  const filter = screen.getByRole('textbox', { name: 'Filter documents' })
  fireEvent.input(filter, { target: { value: 'zzzz' } })
  await waitFor(() => expect(screen.getByText('0 loaded')).toBeTruthy())
  revalidated = true
  fireEvent.input(filter, { target: { value: '' } })
  await waitFor(() => expect(screen.getByRole('option', { name: /Renamed/ })).toBeTruthy())
  // Same ids in the same order take the patch path; the changed title still lands.
  expect(screen.getByRole('option', { name: /Renamed/ }).id).toBe(changedRow.id)
  expect(screen.getByRole('option', { name: new RegExp(unchanged.title) }).id).toBe(unchangedRow.id)
  expect(document.getElementById(changedRow.id)?.textContent).not.toContain(originalTitle)
})

test('system actions live in the header while the status bar contains readouts', async () => {
  render(() => <App />)
  const trigger = await screen.findByRole('button', { name: 'System status' })
  const footer = screen.getByRole('contentinfo', { name: 'Application status' })
  expect(footer.querySelector('button')).toBeNull()
  expect(screen.queryByRole('button', { name: 'View index metrics' })).toBeNull()
  fireEvent.click(trigger)
  fireEvent.click(await screen.findByRole('button', { name: 'View index metrics' }))
  expect(await screen.findByRole('heading', { name: 'Index', level: 1 })).toBeTruthy()
  await waitFor(() => expect(trigger.getAttribute('aria-expanded')).toBe('false'))
})

test('keeps the chosen answer tab through document revalidation and reopens a cached document', async () => {
  const refresh = deferred<BrainDocument>()
  let reads = 0
  state.answer = () => Promise.resolve(answerResponse)
  state.getDocument = (id) => {
    reads += 1
    return reads === 1 ? Promise.resolve({ ...canonicalDocument, id }) : refresh.promise
  }
  render(() => <App />)
  const option = await screen.findByRole('option', { name: /Deployment playbook/ })
  fireEvent.click(option)
  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeTruthy()
  )
  fireEvent.click(option)
  await waitFor(() => expect(reads).toBe(2))
  submitSearch('release cadence')
  await waitFor(() =>
    expect(screen.getByRole('tab', { name: 'Answer' }).getAttribute('aria-selected')).toBe('true')
  )
  await act(async () => {
    refresh.resolve({ ...canonicalDocument, title: 'Refreshed playbook' })
    await refresh.promise
  })
  expect(screen.getByRole('tab', { name: 'Answer' }).getAttribute('aria-selected')).toBe('true')
  fireEvent.click(option)
  await waitFor(() =>
    expect(screen.getByRole('tab', { name: /^Document/ }).getAttribute('aria-selected')).toBe(
      'true'
    )
  )
})

test('returning to Knowledge from another view keeps the open document without a reload', async () => {
  let reads = 0
  state.getDocument = (id) => {
    reads += 1
    return Promise.resolve({ ...canonicalDocument, id })
  }
  render(() => <App />)
  fireEvent.click(await screen.findByRole('option', { name: /Deployment playbook/ }))
  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeTruthy()
  )
  const listReads = state.documentsCalls.length
  await openSidebarDestination('Index')
  await screen.findByRole('heading', { name: 'Index', level: 1 })
  expect(screen.queryByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeNull()
  fireEvent.click(
    within(screen.getByRole('navigation', { name: 'Cortana navigation' })).getByRole('button', {
      name: 'Knowledge',
    })
  )
  // The kept view shows the same document at once; only the list revalidates.
  expect(screen.getByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeTruthy()
  await waitFor(() => expect(state.documentsCalls.length).toBe(listReads + 1))
  expect(screen.getByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeTruthy()
  expect(reads).toBe(1)
})
test('keeps a newer tab choice when an uncached document finishes loading', async () => {
  const pending = deferred<BrainDocument>()
  state.answer = () => Promise.resolve(answerResponse)
  state.getDocument = () => pending.promise
  render(() => <App />)
  await screen.findByRole('option', { name: /Deployment playbook/ })
  submitSearch('release cadence')
  await waitFor(() =>
    expect(screen.getByRole('tab', { name: 'Answer' }).getAttribute('aria-selected')).toBe('true')
  )
  fireEvent.click(screen.getByRole('option', { name: /Deployment playbook/ }))
  expect(screen.getByRole('tab', { name: /^Document/ }).getAttribute('aria-selected')).toBe('true')
  const evidence = screen.getByRole('tab', { name: /^Evidence/ })
  fireEvent.click(evidence)
  await waitFor(() => expect(evidence.getAttribute('aria-selected')).toBe('true'))
  expect(screen.queryByText('Opening document')).toBeNull()
  await act(async () => {
    pending.resolve(canonicalDocument)
    await pending.promise
  })
  expect(screen.getByRole('tab', { name: /^Evidence/ }).getAttribute('aria-selected')).toBe('true')
  fireEvent.click(screen.getByRole('tab', { name: /^Document/ }))
  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeTruthy()
  )
})

test('keeps a newer document choice when an older search finishes', async () => {
  const answer = deferred<AnswerResponse>()
  const document = deferred<BrainDocument>()
  state.answer = () => answer.promise
  state.getDocument = () => document.promise
  render(() => <App />)
  await screen.findByRole('option', { name: /Deployment playbook/ })
  submitSearch('release cadence')
  fireEvent.click(screen.getByRole('option', { name: /Deployment playbook/ }))
  expect(screen.getByRole('tab', { name: /^Document/ }).getAttribute('aria-selected')).toBe('true')
  await act(async () => {
    answer.resolve(answerResponse)
    await answer.promise
  })
  expect(screen.getByRole('tab', { name: /^Document/ }).getAttribute('aria-selected')).toBe('true')
  await act(async () => {
    document.resolve(canonicalDocument)
    await document.promise
  })
  expect(screen.getByRole('tab', { name: /^Document/ }).getAttribute('aria-selected')).toBe('true')
  expect(await screen.findByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeTruthy()
})

test('shows a failed search without replacing the document the user chose', async () => {
  const pending = deferred<AnswerResponse>()
  state.answer = () => pending.promise
  render(() => <App />)
  const option = await screen.findByRole('option', { name: /Deployment playbook/ })
  fireEvent.click(option)
  await screen.findByRole('heading', { name: 'Deployment playbook', level: 1 })
  submitSearch('release cadence')
  fireEvent.click(option)
  await act(async () => {
    pending.reject(new Error('Search service unavailable'))
    await pending.promise.catch(() => {})
  })
  expect(screen.getByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeTruthy()
  expect(screen.getByText('Search service unavailable').getAttribute('role')).toBe('status')
  state.answer = () => Promise.resolve(answerResponse)
  fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'release cadence', level: 1 })).toBeTruthy()
  )
})

test('retry repeats a failed reflection rather than starting a search', async () => {
  state.reflection = () => Promise.reject(new Error('Reflection service unavailable'))
  let answerCalls = 0
  state.answer = () => {
    answerCalls += 1
    return Promise.resolve(answerResponse)
  }
  render(() => <App />)
  await screen.findByText('Choose a document')
  const input = searchField()
  fireEvent.input(input, { target: { value: 'Review launch risk' } })
  const reflectButton = screen.getByRole('button', { name: 'Reflect on this objective' })
  await waitFor(() => expect(isActionDisabled(reflectButton)).toBe(false))
  fireEvent.click(reflectButton)
  await screen.findByText(/Reflection service unavailable/)
  const edited = searchField()
  fireEvent.input(edited, { target: { value: 'Another objective' } })
  fireEvent.keyDown(edited, { key: 'Escape' })
  fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
  await waitFor(() => expect(state.reflectionCalls).toHaveLength(2))
  expect(state.reflectionCalls.map((call) => call.objective)).toEqual([
    'Review launch risk',
    'Review launch risk',
  ])
  expect(answerCalls).toBe(0)
})
test('returning to Knowledge keeps every loaded page and revalidates each one', async () => {
  render(() => <App />)
  await flushAppBootstrap()
  await waitFor(() => expect(screen.getByText('2 loaded')).toBeTruthy())
  fireEvent.click(await screen.findByRole('button', { name: 'Load next page' }))
  await waitFor(() => expect(screen.getByText('3 loaded')).toBeTruthy())
  state.documentsCalls = []
  fireEvent.click(screen.getByRole('button', { name: 'Conversations' }))
  fireEvent.click(screen.getByRole('button', { name: 'Knowledge' }))
  // The remembered pages paint at once, without a loading state.
  expect(screen.getByText('3 loaded')).toBeTruthy()
  // Both pages are re-read along the fresh cursor chain, and none is dropped.
  await waitFor(() => expect(state.documentsCalls).toHaveLength(2))
  expect(state.documentsCalls.map((call) => call.cursor)).toEqual([undefined, 'cursor-2'])
  await new Promise((resolve) => setTimeout(resolve, 20))
  expect(screen.getByText('3 loaded')).toBeTruthy()
  expect(screen.queryByRole('button', { name: 'Load next page' })).toBeNull()
})

const contextBundle = (query: string, included: number): ContextBundle => ({
  query,
  context: `context for ${query}`,
  evidence: [],
  metrics: { retrieved: included, included, omitted: 0, estimated_tokens: 1, max_tokens: 8000 },
})
const reflectionResult = (objective: string): ReflectResponse => ({
  contract_version: 'memory-reflection.v1',
  request_digest: 'digest',
  status: 'completed',
  objective,
  project: 'work',
  memory_revision: 1,
  privacy_scope_digest: 'privacy',
  provider: { policy: 'deterministic-only', selected: 'deterministic', status: 'succeeded' },
  claims: [],
  patterns: [],
  tensions: [],
  recommendations: [],
  chronology: [],
  proposed_candidates: [],
  derived_representations: [],
  memory_relations: [],
  evidence_ids: [],
  metrics: {
    memories_considered: 0,
    memories_included: 0,
    evidence_considered: 0,
    evidence_included: 0,
    estimated_tokens: 0,
    canonical_memory_mutated: false,
  },
})
const contextPanel = () => within(document.querySelector<HTMLElement>('[data-m7-context-panel]')!)
async function reflectOn(objective: string) {
  fireEvent.input(searchField(), { target: { value: objective } })
  const reflect = screen.getByRole('button', { name: 'Reflect on this objective' })
  await waitFor(() => expect(isActionDisabled(reflect)).toBe(false))
  fireEvent.click(reflect)
}

test('agent context still loading for the last question is dropped once a new one is answered', async () => {
  window.innerWidth = 1440
  const pending = deferred<ContextBundle>()
  state.getContext = () => pending.promise
  state.answer = () => Promise.resolve(answerResponse)
  render(() => <App />)
  await screen.findByText('Choose a document')
  submitSearch('first question')
  await screen.findByRole('heading', { name: 'first question', level: 1 })
  fireEvent.click(contextPanel().getByRole('button', { name: /MCP-equivalent context$/ }))
  submitSearch('second question')
  await screen.findByRole('heading', { name: 'second question', level: 1 })
  await act(async () => {
    pending.resolve(contextBundle('first question', 4321))
    await pending.promise
  })
  expect(contextPanel().queryByText('4321')).toBeNull()
  expect(contextPanel().getByRole('button', { name: 'Copy agent context' }).textContent).toContain(
    'Copy preview context'
  )
})

test('a reflection drops the agent context built for the previous question', async () => {
  window.innerWidth = 1440
  state.getContext = (query) => Promise.resolve(contextBundle(query, 4321))
  state.answer = () => Promise.resolve(answerResponse)
  state.reflection = (objective) => Promise.resolve(reflectionResult(objective))
  render(() => <App />)
  await screen.findByText('Choose a document')
  submitSearch('first question')
  await screen.findByRole('heading', { name: 'first question', level: 1 })
  fireEvent.click(contextPanel().getByRole('button', { name: /MCP-equivalent context$/ }))
  await waitFor(() => expect(contextPanel().getByText('4321')).toBeTruthy())
  await reflectOn('Review launch risk')
  await screen.findByRole('heading', { name: 'Review launch risk', level: 1 })
  expect(contextPanel().queryByText('4321')).toBeNull()
})

test('reflecting from another view shows the reflection', async () => {
  state.reflection = (objective) => Promise.resolve(reflectionResult(objective))
  render(() => <App />)
  await screen.findByText('Choose a document')
  fireEvent.click(screen.getByRole('button', { name: 'Conversations' }))
  await screen.findByRole('heading', { name: 'Conversations', level: 1 })
  await reflectOn('Review launch risk')
  await screen.findByRole('heading', { name: 'Review launch risk', level: 1 })
  expect(screen.getByRole('button', { name: 'Knowledge' }).getAttribute('aria-current')).toBe(
    'page'
  )
})

const stepFromConversations = async (control: string, question: string) => {
  fireEvent.click(screen.getByRole('button', { name: 'Conversations' }))
  await screen.findByRole('heading', { name: 'Conversations', level: 1 })
  fireEvent.click(screen.getByRole('button', { name: control }))
  await screen.findByRole('heading', { name: question, level: 1 })
  expect(screen.getByRole('button', { name: 'Knowledge' }).getAttribute('aria-current')).toBe(
    'page'
  )
}
test('stepping through search history from another view shows the answer', async () => {
  state.answer = () => Promise.resolve(answerResponse)
  render(() => <App />)
  await screen.findByText('Choose a document')
  submitSearch('first question')
  await screen.findByRole('heading', { name: 'first question', level: 1 })
  submitSearch('second question')
  await screen.findByRole('heading', { name: 'second question', level: 1 })
  await stepFromConversations('Previous search query', 'first question')
  await stepFromConversations('Next search query', 'second question')
})

async function chooseAction(name: string) {
  fireEvent.pointerDown(screen.getByRole('button', { name: 'Actions' }))
  fireEvent.click(await screen.findByRole('menuitem', { name }))
}

const sidebarHandle = () => screen.queryByRole('separator', { name: 'Resize sources panel' })
test('the source and filter actions bring back a collapsed Sources sidebar', async () => {
  const stored = window.localStorage.getItem('cortana.sidebar')
  window.localStorage.setItem('cortana.sidebar', 'closed')
  window.innerWidth = 1440
  try {
    const first = render(() => <App />)
    await screen.findByText('Choose a document')
    expect(sidebarHandle()).toBeNull()
    await chooseAction('Filter documents')
    await waitFor(() => expect(sidebarHandle()).not.toBeNull())
    first.unmount()
    window.localStorage.setItem('cortana.sidebar', 'closed')
    render(() => <App />)
    await screen.findByText('Choose a document')
    expect(sidebarHandle()).toBeNull()
    await chooseAction('Open sources')
    await waitFor(() => expect(sidebarHandle()).not.toBeNull())
  } finally {
    if (stored === null) window.localStorage.removeItem('cortana.sidebar')
    else window.localStorage.setItem('cortana.sidebar', stored)
  }
})

test('the document filter shortcut returns to Knowledge from another view', async () => {
  window.innerWidth = 1440
  render(() => <App />)
  await screen.findByText('Choose a document')
  fireEvent.click(screen.getByRole('button', { name: 'Conversations' }))
  await screen.findByRole('heading', { name: 'Conversations', level: 1 })
  fireEvent.keyDown(document.body, { key: 'F', ctrlKey: true, shiftKey: true })
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Knowledge' }).getAttribute('aria-current')).toBe(
      'page'
    )
  )
  await waitFor(() =>
    expect(document.activeElement === document.getElementById('document-filter')).toBe(true)
  )
})

test('a document opened from the sources drawer over another view is shown', async () => {
  window.innerWidth = 390
  render(() => <App />)
  await screen.findByText('Choose a document')
  await chooseAction('Open conversations')
  await screen.findByRole('heading', { name: 'Conversations', level: 1 })
  await chooseAction('Open sources')
  const drawer = await screen.findByRole('dialog', { name: 'Sources and documents' })
  fireEvent.click(await within(drawer).findByRole('option', { name: /Deployment playbook/ }))
  await waitFor(() =>
    expect(screen.queryByRole('dialog', { name: 'Sources and documents' })).toBeNull()
  )
  expect(screen.queryByRole('heading', { name: 'Conversations', level: 1 })).toBeNull()
  expect(await screen.findByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeTruthy()
})

test('a cited document that cannot be read says so where it was opened, and can be retried', async () => {
  window.innerWidth = 390
  const documentId = 'a'.repeat(64)
  state.answer = () =>
    Promise.resolve({
      ...answerResponse,
      evidence: [{ ...demoEvidence[0], chunk_id: `${documentId}:0` }],
    })
  state.getDocument = () => Promise.reject(new Error('Document read failed (502)'))
  render(() => <App />)
  await screen.findByText('Choose a document')
  submitSearch('release cadence')
  await screen.findByRole('heading', { name: 'release cadence', level: 1 })
  fireEvent.click(screen.getByRole('tab', { name: /^Evidence/ }))
  fireEvent.click(await screen.findByRole('button', { name: 'Open indexed document' }))
  const workspace = within(screen.getByRole('region', { name: 'Knowledge workspace' }))
  await workspace.findByText(/Document read failed \(502\)/)
  state.getDocument = (id) => Promise.resolve({ ...canonicalDocument, id })
  fireEvent.click(workspace.getByRole('button', { name: 'Try again' }))
  await workspace.findByRole('heading', { name: 'Deployment playbook', level: 1 })
  expect(workspace.queryByText(/Document read failed/)).toBeNull()
})

async function highlightPlaybook() {
  const pending = deferred<BrainDocument>()
  const reads: string[] = []
  state.getDocument = (id) => {
    reads.push(id)
    return reads.length === 1 ? pending.promise : Promise.resolve(canonicalDocument)
  }
  render(() => <App />)
  const row = await screen.findByRole('option', { name: /Deployment playbook/ })
  const list = screen.getByRole('listbox', { name: 'Documents' })
  await act(() => list.focus())
  fireEvent.keyDown(list, { key: 'ArrowDown' })
  expect(list.getAttribute('aria-activedescendant')).toBe(row.id)
  expect(reads).toEqual([canonicalDocument.id])
  expect(screen.getByText('Choose a document')).toBeTruthy()
  return { list, pending, reads }
}

test('a failed keyboard prefetch stays silent and Enter starts a fresh document read', async () => {
  const { list, pending, reads } = await highlightPlaybook()
  await act(async () => {
    pending.reject(new Error('Document read failed (502)'))
    await pending.promise.catch(() => {})
  })
  expect(screen.queryByText(/Document read failed/)).toBeNull()
  expect(screen.queryByRole('button', { name: 'Try again' })).toBeNull()
  expect(document.activeElement === list).toBe(true)

  fireEvent.keyDown(list, { key: 'Enter' })
  expect(reads).toEqual([canonicalDocument.id, canonicalDocument.id])
  await screen.findByRole('heading', { name: 'Deployment playbook', level: 1 })
})

test('Enter joins a pending keyboard prefetch and exposes a retry if it fails', async () => {
  const { list, pending, reads } = await highlightPlaybook()
  fireEvent.keyDown(list, { key: 'Enter' })
  await screen.findByText('Opening document')
  expect(reads).toEqual([canonicalDocument.id])

  await act(async () => {
    pending.reject(new Error('Document read failed (502)'))
    await pending.promise.catch(() => {})
  })
  const workspace = within(screen.getByRole('region', { name: 'Knowledge workspace' }))
  await workspace.findByText(/Document read failed \(502\)/)
  fireEvent.click(workspace.getByRole('button', { name: 'Try again' }))
  await workspace.findByRole('heading', { name: 'Deployment playbook', level: 1 })
  expect(workspace.queryByText(/Document read failed/)).toBeNull()
  expect(reads).toEqual([canonicalDocument.id, canonicalDocument.id])
})

test('one unreadable document leaves the document list in place', async () => {
  state.getDocument = () => Promise.reject(new Error('Document read failed (502)'))
  render(() => <App />)
  fireEvent.click(await screen.findByRole('option', { name: /Deployment playbook/ }))
  await screen.findByText(/Document read failed \(502\)/)
  expect(screen.getByRole('option', { name: /Deployment playbook/ })).toBeTruthy()
})

test('inspecting evidence from the agent context panel opens that passage', async () => {
  window.innerWidth = 1440
  state.answer = () => Promise.resolve(answerResponse)
  render(() => <App />)
  await screen.findByText('Choose a document')
  submitSearch('release cadence')
  await screen.findByRole('heading', { name: 'release cadence', level: 1 })
  fireEvent.click(contextPanel().getByRole('button', { name: /Deployment playbook/ }))
  await waitFor(() =>
    expect(screen.getByRole('tab', { name: /^Evidence/ }).getAttribute('aria-selected')).toBe(
      'true'
    )
  )
  expect(await screen.findByRole('heading', { name: 'Deployment playbook', level: 1 })).toBeTruthy()
})
