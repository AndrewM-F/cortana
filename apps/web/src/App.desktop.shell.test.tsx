import { act } from './test/act'
import { findSearchField, submitSearch } from './test/searchMenu'
import { expect, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor, within } from './test/render'
import { shortcutLabel } from './shortcuts'
import { demoStatus } from './demo/demo'
import { answerResponse, desktopInfo, desktopSettings } from './test/fixtures'
import type { AnswerResponse } from './types'
import {
  App,
  flushDesktopBootstrap,
  getSystemAction,
  openSidebarDestination,
  openUpdaterFromMenu,
  state,
  utilitiesTrigger,
} from './test/desktopAppHarness'

test('global command shortcuts do not hijack editable fields', async () => {
  render(() => <App />)
  const search = await findSearchField()
  await flushDesktopBootstrap()
  fireEvent.keyDown(search, {
    key: 'p',
    ctrlKey: true,
  })
  expect(
    screen.queryByRole('dialog', {
      name: 'Cortana command palette',
    })
  ).toBeNull()
})
test('command shortcuts keep working while a switch or checkbox has the focus', async () => {
  render(() => <App />)
  await findSearchField()
  await flushDesktopBootstrap()
  const checkbox = document.createElement('input')
  checkbox.type = 'checkbox'
  document.body.append(checkbox)
  try {
    fireEvent.keyDown(checkbox, { key: ',', ctrlKey: true })
    expect(await screen.findByRole('heading', { level: 1, name: 'Settings' })).toBeTruthy()
  } finally {
    checkbox.remove()
  }
})
test('desktop shell restores workspace and source scope and clears stale selections', async () => {
  window.localStorage.setItem('cortana.workspace-selection.v1', 'work')
  window.localStorage.setItem('cortana.source-selection.v1', 'work-code')
  render(() => <App />)
  await waitFor(() => {
    expect(
      screen.getByRole('button', {
        name: /^Switch workspace/,
      }).textContent
    ).toContain('Work')
    expect(state.getDocumentsCalls.at(-1)?.source).toBe('work-code')
  })
  await act(async () => {
    cleanup()
    await Promise.resolve()
  })
  window.localStorage.setItem('cortana.workspace-selection.v1', 'work')
  window.localStorage.setItem('cortana.source-selection.v1', 'missing')
  render(() => <App />)
  await waitFor(() => {
    expect(state.getDocumentsCalls.at(-1)?.source).toBeUndefined()
    expect(window.localStorage.getItem('cortana.source-selection.v1')).toBeNull()
  })
  await act(async () => {
    cleanup()
    await Promise.resolve()
  })
  window.localStorage.setItem('cortana.workspace-selection.v1', 'missing')
  render(() => <App />)
  await waitFor(() => {
    const migrated = window.localStorage.getItem('cortana.workspace-selection.v1') ?? ''
    expect(migrated).toBeTruthy()
    expect(
      screen.getByRole('button', {
        name: /^Switch workspace/,
      }).textContent
    ).toContain('Work')
  })
  await act(async () => {
    cleanup()
    await Promise.resolve()
  })
  window.localStorage.setItem('cortana.workspace-selection.v1', 'personal')
  window.localStorage.setItem('cortana.source-selection.v1', 'work-code')
  render(() => <App />)
  await waitFor(() => {
    expect(state.getDocumentsCalls.at(-1)?.workspace).toBe('personal')
    expect(state.getDocumentsCalls.at(-1)?.source).toBeUndefined()
    expect(window.localStorage.getItem('cortana.source-selection.v1')).toBeNull()
  })
  await act(async () => {
    cleanup()
    await Promise.resolve()
  })
  window.localStorage.setItem('cortana.workspace-selection.v1', 'personal')
  window.localStorage.setItem('cortana.source-selection.v1', 'missing')
  render(() => <App />)
  await waitFor(() => {
    expect(state.getDocumentsCalls.at(-1)?.workspace).toBe('personal')
    expect(state.getDocumentsCalls.at(-1)?.source).toBeUndefined()
    expect(window.localStorage.getItem('cortana.source-selection.v1')).toBeNull()
  })
})
test('desktop shell ignores malformed persisted source scope', async () => {
  window.localStorage.setItem('cortana.workspace-selection.v1', 'work')
  window.localStorage.setItem('cortana.source-selection.v1', '   ')
  render(() => <App />)
  await waitFor(() => {
    expect(state.getDocumentsCalls.at(-1)?.source).toBeUndefined()
  })
})
test('desktop setup does not query documents before the control plane is ready', async () => {
  const originalSettings = state.settings
  try {
    state.settings = {
      ...desktopSettings,
      needs_setup: true,
    }
    render(() => <App />)
    await flushDesktopBootstrap()
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          level: 1,
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    await waitFor(() => expect(screen.getByText('Index online')).toBeTruthy())
    await waitFor(() =>
      expect(
        getSystemAction({
          name: 'Open service health',
        })
      ).toBeTruthy()
    )
    await flushDesktopBootstrap()
    expect(state.getDocumentsCalls).toHaveLength(0)
    await act(async () => {
      fireEvent.click(
        screen.getByRole('button', {
          name: 'Graph',
        })
      )
      await Promise.resolve()
      await Promise.resolve()
    })
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          level: 2,
          name: 'No graph data',
        })
      ).toBeTruthy()
    )
    expect(state.getGraphCalls).toBe(0)
    await flushDesktopBootstrap()
  } finally {
    state.settings = originalSettings
  }
})
test('graph retry issues a fresh scoped request after a failure', async () => {
  state.graphResult = new Error('Graph data unavailable')
  try {
    render(() => <App />)
    await flushDesktopBootstrap()
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Graph',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          level: 2,
          name: 'Graph unavailable',
        })
      ).toBeTruthy()
    )
    const callsBefore = state.getGraphCalls
    state.graphResult = {
      nodes: [
        {
          id: 'node-1',
          kind: 'document',
          label: 'Recovered graph node',
          project: 'work',
          source: 'work-code',
          document_id: 'doc-1',
        },
      ],
      edges: [],
      next_cursor: null,
    }
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Try again',
      })
    )
    // The retry nonce must reach the fetch effect; before the merged effect
    // the click only reset state and no new request was issued.
    await waitFor(() => expect(state.getGraphCalls).toBeGreaterThan(callsBefore))
    await waitFor(() => expect(screen.getByText('Recovered graph node')).toBeTruthy())
    await flushDesktopBootstrap()
  } finally {
    state.graphResult = null
  }
})
test('desktop shell pauses passive health polling while hidden and refreshes on restore', async () => {
  const descriptor = Object.getOwnPropertyDescriptor(document, 'visibilityState')
  // oxlint-disable-next-line unicorn/consistent-function-scoping -- test-local visibility state
  const setVisibility = (value: 'hidden' | 'visible') => {
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      value,
    })
    fireEvent(document, new Event('visibilitychange'))
  }
  try {
    await act(async () => {
      setVisibility('visible')
      await Promise.resolve()
    })
    render(() => <App />)
    await flushDesktopBootstrap()
    await waitFor(() => expect(state.getDesktopServicesCalls).toBeGreaterThan(0))
    const servicesBeforeHidden = state.getDesktopServicesCalls
    const statusBeforeHidden = state.statusCalls
    await act(async () => {
      setVisibility('hidden')
      await Promise.resolve()
    })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 25))
    })
    expect(state.getDesktopServicesCalls).toBe(servicesBeforeHidden)
    expect(state.statusCalls).toBe(statusBeforeHidden)

    // The webview may become visible before native focus is restored. That
    // event alone must not restart passive polling in the background.
    await act(async () => {
      window.dispatchEvent(new Event('blur'))
      setVisibility('visible')
      await Promise.resolve()
    })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 25))
    })
    expect(state.getDesktopServicesCalls).toBe(servicesBeforeHidden)
    expect(state.statusCalls).toBe(statusBeforeHidden)
    await act(async () => {
      window.dispatchEvent(new Event('focus'))
      await Promise.resolve()
    })
    await waitFor(() => expect(state.getDesktopServicesCalls).toBeGreaterThan(servicesBeforeHidden))
    expect(state.statusCalls).toBeGreaterThan(statusBeforeHidden)
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 10))
    })
    await flushDesktopBootstrap()
  } finally {
    if (descriptor) Object.defineProperty(document, 'visibilityState', descriptor)
    else setVisibility('visible')
  }
})
test('desktop shell surfaces service health without native memory details', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(
      getSystemAction({
        name: 'Open service health',
      })
    ).toBeTruthy()
  )
  expect(screen.getByText('Services: core attention')).toBeTruthy()
})
test('desktop Help links use the native external URL bridge', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(
      screen.getByRole('button', {
        name: 'User settings',
      })
    ).toBeTruthy()
  )
  await openSidebarDestination('Help Center')
  const documentation = await screen.findByRole('link', {
    name: /Documentation/,
  })
  fireEvent.click(documentation)
  await waitFor(() =>
    expect(state.openUrlCalls).toEqual(['https://adea.dev/docs/reference/cortana/'])
  )
})
test('desktop Help links surface native browser failures', async () => {
  state.openUrlError = new Error('browser unavailable')
  render(() => <App />)
  await waitFor(() =>
    expect(
      screen.getByRole('button', {
        name: 'User settings',
      })
    ).toBeTruthy()
  )
  await openSidebarDestination('Help Center')
  fireEvent.click(
    await screen.findByRole('link', {
      name: /Documentation/,
    })
  )
  await waitFor(() =>
    expect(screen.getByText('Could not open this help resource. Please try again.')).toBeTruthy()
  )
  expect(state.openUrlCalls).toEqual(['https://adea.dev/docs/reference/cortana/'])
})
test('desktop feedback opens the prefilled Cortana feedback form', async () => {
  render(() => <App />)
  await openSidebarDestination('Send Feedback')
  await waitFor(() => expect(state.openUrlCalls).toHaveLength(1))
  const feedback = new URL(state.openUrlCalls[0])
  expect(`${feedback.origin}${feedback.pathname}`).toBe(
    'https://gitlab.com/adea-ai/ade/cortana/-/issues/new'
  )
  const description = feedback.searchParams.get('issue[description]')
  expect(description).toContain('App: Cortana')
  expect(description).toContain(`Version: ${desktopInfo.desktop_version}`)
  expect(description).toContain('Platform: desktop')
  expect(description).toContain('## Feedback')
})
test('desktop feedback shows a retryable shared error and clears it after retry succeeds', async () => {
  state.openUrlError = new Error('browser unavailable')
  render(() => <App />)
  await openSidebarDestination('Send Feedback')
  await waitFor(() =>
    expect(
      [...document.querySelectorAll('[data-slot="toast"]')].some(
        (card) =>
          card.textContent?.includes('Could not open the Cortana feedback form') &&
          card.textContent.includes('browser unavailable')
      )
    ).toBe(true)
  )

  state.openUrlError = null
  await openSidebarDestination('Send Feedback')
  await waitFor(() => expect(document.querySelector('[data-slot="toast"][data-opened]')).toBeNull())
  expect(state.openUrlCalls).toHaveLength(2)
})
test('the title bar carries the workspace picker with its own mark', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  // The workspace picker lives in the title strip now; the rail carries
  // destinations only.
  const picker = screen.getByRole('button', {
    name: /^Switch workspace/,
  })
  expect(picker.closest('[data-slot="shell-top-bar"]')).not.toBeNull()
  // The mark draws once the workspace inventory has been committed.
  await waitFor(() => expect(picker.querySelector('[data-workspace-logo]')).not.toBeNull())
  expect(
    document.querySelector('[data-slot="shell-rail"] [aria-label^="Switch workspace"]')
  ).toBeNull()
  // The switcher sits beside the sidebar toggle, left of the divider that
  // separates the window's controls from the view's.
  const leading = picker.closest('[data-slot="shell-top-bar-leading"]')
  expect(leading).not.toBeNull()
  expect(leading!.querySelector('[data-slot="shell-top-bar-toggle"]')).not.toBeNull()
  expect(leading!.querySelector('[aria-label="Search history"]')).not.toBeNull()
})
test('the title bar workspace picker follows the rail breakpoint (800 px)', async () => {
  // The picker used to show from 768 px while the rail became a sheet below
  // 800 px, leaving 768-799 px with a picker and no rail.
  const originalMatchMedia = Object.getOwnPropertyDescriptor(window, 'matchMedia')
  const listeners = new Set<(event: MediaQueryListEvent) => void>()
  let mobile = false
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    value: (query: string) =>
      ({
        get matches() {
          return query === '(max-width: 799px)' && mobile
        },
        media: query,
        onchange: null,
        addListener: () => {},
        removeListener: () => {},
        addEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) =>
          listeners.add(listener),
        removeEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) =>
          listeners.delete(listener),
        dispatchEvent: () => true,
      }) as MediaQueryList,
  })
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    expect(screen.getByRole('button', { name: /^Switch workspace/ })).toBeTruthy()
    mobile = true
    listeners.forEach((listener) => listener({ matches: true } as MediaQueryListEvent))
    await waitFor(() =>
      expect(screen.queryByRole('button', { name: /^Switch workspace/ })).toBeNull()
    )
    mobile = false
    listeners.forEach((listener) => listener({ matches: false } as MediaQueryListEvent))
    await waitFor(() =>
      expect(screen.getByRole('button', { name: /^Switch workspace/ })).toBeTruthy()
    )
  } finally {
    if (originalMatchMedia) Object.defineProperty(window, 'matchMedia', originalMatchMedia)
    else Reflect.deleteProperty(window, 'matchMedia')
  }
})
test('desktop windows keep their native chrome', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  const bar = document.querySelector('[data-slot="shell-top-bar"]') as HTMLElement | null
  expect(bar).not.toBeNull()
  expect(bar!.className).not.toContain('window-inset-macos')
  // The rail sits below the strip, so it has no header row of its own; the
  // workspace picker is part of the strip itself.
  expect(document.querySelector('[data-slot="side-rail-header"]')).toBeNull()
  expect(
    screen.getByRole('button', { name: /^Switch workspace/ }).closest('[data-slot="shell-top-bar"]')
  ).not.toBeNull()
})
test('the utilities menu opens the identity dialog with the packaged version', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  const trigger = utilitiesTrigger()
  const originalRects = Object.getOwnPropertyDescriptor(trigger, 'getClientRects')
  Object.defineProperty(trigger, 'getClientRects', {
    configurable: true,
    value: () => [{ width: 1, height: 1 }] as unknown as DOMRectList,
  })
  try {
    await openSidebarDestination('About')
    const dialog = await screen.findByRole('dialog', {
      name: 'About Cortana',
    })
    expect(dialog).toBeTruthy()
    expect(within(dialog).getByText(`Version ${desktopInfo.desktop_version}`)).toBeTruthy()
    // Copy version info is the dialog's only action besides the source link.
    expect(
      within(dialog).getByRole('button', {
        name: 'Copy version info',
      })
    ).toBeTruthy()
    expect(
      within(dialog)
        .getByRole('link', {
          name: /View source/,
        })
        .getAttribute('href')
    ).toBe('https://gitlab.com/adea-ai/ade/cortana')
    fireEvent.click(
      within(dialog).getByRole('button', {
        name: 'Close',
      })
    )
    await waitFor(() =>
      expect(
        screen.queryByRole('dialog', {
          name: 'About Cortana',
        })
      ).toBeNull()
    )
    await waitFor(() => expect(trigger === document.activeElement).toBe(true))
  } finally {
    if (originalRects) Object.defineProperty(trigger, 'getClientRects', originalRects)
    else Reflect.deleteProperty(trigger, 'getClientRects')
  }
})
test('the desktop utilities menu puts Index first and omits session actions', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  fireEvent.pointerDown(screen.getByRole('button', { name: 'User settings' }))
  const items = await screen.findAllByRole('menuitem')
  expect(items.map((item) => item.textContent)).toEqual([
    'Index',
    'About',
    'Help Center',
    'Send Feedback',
    'Updates',
    'Settings' + shortcutLabel('MOD,'),
  ])
  expect(screen.queryByRole('menuitem', { name: /Sign in|Sign out/i })).toBeNull()
})
test('the utilities trigger marks the active destination and clears when it changes', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  // The menu's own entry tests run against the live view, not the one captured
  // when the shell first rendered.
  expect(utilitiesTrigger().hasAttribute('data-active')).toBe(false)
  await openSidebarDestination('Settings')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Settings',
      })
    ).toBeTruthy()
  )
  expect(utilitiesTrigger().hasAttribute('data-active')).toBe(true)
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Knowledge',
    })
  )
  await waitFor(() => expect(utilitiesTrigger().hasAttribute('data-active')).toBe(false))
})
test('the settings chord advertised by the utilities menu opens settings', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  fireEvent.keyDown(window, { key: ',', metaKey: true })
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Settings',
      })
    ).toBeTruthy()
  )
})
test('the top bar toggle collapses the Sources sidebar and the rail keeps the app mark and search', async () => {
  const originalMatchMedia = Object.getOwnPropertyDescriptor(window, 'matchMedia')
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    value: (query: string) =>
      ({
        matches: false,
        media: query,
        onchange: null,
        addListener: () => {},
        removeListener: () => {},
        addEventListener: () => {},
        removeEventListener: () => {},
        dispatchEvent: () => true,
      }) as MediaQueryList,
  })
  window.localStorage.removeItem('cortana.sidebar')
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    // The rail stays collapsed: it carries the app mark and the search entry.
    const rail = screen.getByRole('navigation', { name: 'Cortana navigation' })
    expect(rail.querySelector('img[src="/app-icon.svg"]')).not.toBeNull()
    expect(within(rail).getByRole('button', { name: 'Search knowledge' })).toBeTruthy()
    // The toggle controls the sidebar, not the rail.
    const collapse = await screen.findByRole('button', { name: 'Collapse sidebar' })
    expect(collapse.getAttribute('aria-expanded')).toBe('true')
    expect(collapse.getAttribute('aria-controls')).toBe('m7-sources-sidebar')
    expect(document.getElementById('m7-sources-sidebar')).not.toBeNull()
    fireEvent.click(collapse)
    const expand = await screen.findByRole('button', { name: 'Expand sidebar' })
    expect(expand.getAttribute('aria-expanded')).toBe('false')
    expect(window.localStorage.getItem('cortana.sidebar')).toBe('closed')
    expect(rail.getAttribute('data-collapsed')).toBe('true')
    fireEvent.click(expand)
    await screen.findByRole('button', { name: 'Collapse sidebar' })
    expect(window.localStorage.getItem('cortana.sidebar')).toBe('open')
  } finally {
    window.localStorage.removeItem('cortana.sidebar')
    if (originalMatchMedia) Object.defineProperty(window, 'matchMedia', originalMatchMedia)
    else Reflect.deleteProperty(window, 'matchMedia')
  }
})
test('mobile About and Updates restore focus to the live navigation trigger', async () => {
  const originalMatchMedia = Object.getOwnPropertyDescriptor(window, 'matchMedia')
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    value: (query: string) =>
      ({
        matches: query === '(max-width: 799px)',
        media: query,
        onchange: null,
        addListener: () => {},
        removeListener: () => {},
        addEventListener: () => {},
        removeEventListener: () => {},
        dispatchEvent: () => true,
      }) as MediaQueryList,
  })
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    const navigationTrigger = await screen.findByRole('button', { name: 'Toggle navigation' })
    const originalRects = Object.getOwnPropertyDescriptor(navigationTrigger, 'getClientRects')
    Object.defineProperty(navigationTrigger, 'getClientRects', {
      configurable: true,
      value: () => [{ width: 1, height: 1 }] as unknown as DOMRectList,
    })
    fireEvent.click(navigationTrigger)
    await screen.findByRole('dialog', { name: 'Cortana navigation' })
    await openSidebarDestination('About')
    const about = await screen.findByRole('dialog', { name: 'About Cortana' })
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Cortana navigation' }) === null).toBe(true)
    )
    fireEvent.click(within(about).getByRole('button', { name: 'Close' }))
    await waitFor(() => expect(navigationTrigger === document.activeElement).toBe(true))

    fireEvent.click(navigationTrigger)
    await screen.findByRole('dialog', { name: 'Cortana navigation' })
    const updates = await openUpdaterFromMenu()
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Cortana navigation' }) === null).toBe(true)
    )
    fireEvent.click(updates.querySelector<HTMLButtonElement>('[data-slot="dialog-corner-close"]')!)
    await waitFor(() => expect(navigationTrigger === document.activeElement).toBe(true))

    fireEvent.click(navigationTrigger)
    const navigation = await screen.findByRole('dialog', { name: 'Cortana navigation' })
    fireEvent.keyDown(navigation, { key: 'Escape' })
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Cortana navigation' }) === null).toBe(true)
    )
    expect(screen.queryByRole('dialog', { name: 'About Cortana' }) === null).toBe(true)
    if (originalRects) Object.defineProperty(navigationTrigger, 'getClientRects', originalRects)
    else Reflect.deleteProperty(navigationTrigger, 'getClientRects')
  } finally {
    if (originalMatchMedia) Object.defineProperty(window, 'matchMedia', originalMatchMedia)
    else Reflect.deleteProperty(window, 'matchMedia')
  }
})
test('mobile support launch pending after sheet close is cleared when the app unmounts', async () => {
  const originalMatchMedia = Object.getOwnPropertyDescriptor(window, 'matchMedia')
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    value: (query: string) =>
      ({
        matches: query === '(max-width: 799px)',
        media: query,
        onchange: null,
        addListener: () => {},
        removeListener: () => {},
        addEventListener: () => {},
        removeEventListener: () => {},
        dispatchEvent: () => true,
      }) as MediaQueryList,
  })
  try {
    const app = render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    const navigationTrigger = await screen.findByRole('button', { name: 'Toggle navigation' })
    fireEvent.click(navigationTrigger)
    await screen.findByRole('dialog', { name: 'Cortana navigation' })
    navigationTrigger.setAttribute('aria-hidden', 'true')
    await openSidebarDestination('About')
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Cortana navigation' }) === null).toBe(true)
    )
    app.unmount()
    await new Promise((resolve) => setTimeout(resolve, 50))
    expect(document.querySelector('[role="dialog"][aria-label="About Cortana"]') === null).toBe(
      true
    )
  } finally {
    if (originalMatchMedia) Object.defineProperty(window, 'matchMedia', originalMatchMedia)
    else Reflect.deleteProperty(window, 'matchMedia')
  }
})
test('a completed recovered source job does not leave the boot state loading', async () => {
  // Launch recovers finished jobs, whose completion triggers its own status
  // read. That read must not strand the first poll's end of the boot state.
  const first = Promise.withResolvers<typeof demoStatus>()
  const originalStatus = state.status
  let reads = 0
  state.status = () => {
    reads += 1
    return reads === 1 ? first.promise : Promise.resolve(demoStatus)
  }
  state.recoveredSourceJobs = [
    {
      id: 'job-recovered-1',
      operation: 'validation',
      source: 'work-code',
      kind: 'filesystem',
      project: 'work',
      acl: ['work'],
      status: 'succeeded',
      summary: 'Validated work-code',
      log: '',
      started_at_unix_seconds: 1785000000,
      completed_at_unix_seconds: 1785000010,
      exit_code: 0,
      retryable: false,
      writes_indexed_data: false,
      budget: null,
    },
  ]
  try {
    render(() => <App />)
    await waitFor(() => expect(reads).toBeGreaterThanOrEqual(2))
    await act(async () => {
      first.resolve(demoStatus)
      await first.promise
    })
    await waitFor(() => expect(screen.queryByRole('tab', { name: 'Answer' })).toBeNull())
  } finally {
    state.status = originalStatus
  }
})
test('switching workspace with a source selected reads documents once, for the new scope', async () => {
  window.localStorage.setItem('cortana.workspace-selection.v1', 'work')
  window.localStorage.setItem('cortana.source-selection.v1', 'work-code')
  try {
    render(() => <App />)
    await flushDesktopBootstrap()
    await waitFor(() => expect(state.getDocumentsCalls.at(-1)?.source).toBe('work-code'))
    await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())
    state.getDocumentsCalls = []
    fireEvent.pointerDown(screen.getByRole('button', { name: /^Switch workspace/ }))
    const personal = await screen.findByRole('menuitemradio', { name: 'Personal' })
    await act(async () => {
      fireEvent.click(personal)
      await Promise.resolve()
    })
    await waitFor(() => expect(state.getDocumentsCalls.length).toBeGreaterThan(0))
    await new Promise((resolve) => setTimeout(resolve, 50))
    // One batched switch: no read for the new workspace with the old source.
    expect(state.getDocumentsCalls).toEqual([
      { workspace: 'personal', source: undefined, query: undefined, cursor: undefined },
    ])
  } finally {
    window.localStorage.removeItem('cortana.workspace-selection.v1')
    window.localStorage.removeItem('cortana.source-selection.v1')
  }
})
test('an Escape a nested popover already handled leaves the sources drawer open', async () => {
  const width = window.innerWidth
  window.innerWidth = 320
  try {
    render(() => <App />)
    await flushDesktopBootstrap()
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Actions' }))
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Open sources' }))
    await screen.findByRole('dialog', { name: 'Sources and documents' })
    // The nested layer (a menu or popover inside the drawer) closed itself and
    // marked the key handled before it reached the window.
    const handled = new KeyboardEvent('keydown', { key: 'Escape', cancelable: true })
    handled.preventDefault()
    await act(async () => {
      window.dispatchEvent(handled)
      await Promise.resolve()
    })
    expect(screen.getByRole('dialog', { name: 'Sources and documents' })).toBeTruthy()
    // An unhandled Escape still closes the drawer.
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }))
      await Promise.resolve()
    })
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Sources and documents' })).toBeNull()
    )
  } finally {
    window.innerWidth = width
  }
})

test('a search running when its source is dropped from the scope does not spin forever', async () => {
  window.localStorage.setItem('cortana.workspace-selection.v1', 'work')
  window.localStorage.setItem('cortana.source-selection.v1', 'missing')
  let reportStatus!: (status: typeof demoStatus) => void
  state.status = () => new Promise((resolve) => (reportStatus = resolve))
  let finishAnswer!: (answer: AnswerResponse) => void
  state.answer = () => new Promise((resolve) => (finishAnswer = resolve))
  try {
    render(() => <App />)
    await waitFor(() => expect(state.getDocumentsCalls.at(-1)?.source).toBe('missing'))
    await findSearchField()
    submitSearch('release cadence')
    await screen.findByText('Searching your brain')
    // The first status names the configured sources; the remembered one is gone.
    await act(async () => reportStatus(demoStatus))
    await waitFor(() =>
      expect(window.localStorage.getItem('cortana.source-selection.v1')).toBeNull()
    )
    await act(async () => finishAnswer(answerResponse))
    await waitFor(() => expect(screen.queryByText('Searching your brain')).toBeNull())
    expect(screen.queryByLabelText('Searching')).toBeNull()
  } finally {
    state.status = null
  }
})
