import { afterEach, expect, test } from 'bun:test'
import type { JSX } from '@solidjs/web'
import { cleanup, fireEvent, render, screen } from '../../test/render'

import { ApplicationShell, ShellProvider } from './ApplicationShell'

afterEach(cleanup)

function renderShell(systemActions: () => JSX.Element = () => <span>System</span>) {
  return render(() => (
    <ShellProvider sidebarOpen={() => true} onSidebarOpenChange={() => {}}>
      <ApplicationShell
        header={{
          query: '',
          loading: false,
          searchRef: { current: null },
          searchTriggerRef: { current: null },
          searchOpen: false,
          onSearchOpenChange: () => {},
          canGoBack: false,
          canGoForward: false,
          onQueryChange: () => {},
          onSubmit: () => {},
          onReflect: () => {},
          onHistoryBack: () => {},
          onHistoryForward: () => {},
          onOpenSources: () => {},
          onOpenFilters: () => {},
          onOpenHistory: () => {},
          onOpenContext: () => {},
          onOpenCommands: () => {},
          hasSidebar: true,
          location: 'Knowledge',
          systemActions,
        }}
        navigation={{ view: 'knowledge', onNavigate: () => {}, onOpenGraph: () => {} }}
        workspaces={[]}
        workspace=""
        onWorkspaceChange={() => {}}
        status={<span>Status</span>}
      >
        <p>Content</p>
      </ApplicationShell>
    </ShellProvider>
  ))
}

/**
 * The header's controls must stay in the order the bar draws them.
 *
 * The shared shell bar keeps its DOM order when it wraps to a second row, so
 * the keyboard order follows the visual order only while the search belongs to
 * the trailing group. A search placed in the shared centre slot would be drawn
 * on the second row and still be tabbed before the trailing group, so the
 * focus would drop to the second row and return to the first: the finding
 * #2599 recorded for the top bar's two-row layout. The browser audit
 * (`scripts/eval/capture-m7-visuals.mjs`) proves the two orders agree on a wrapped
 * bar; this test keeps the structure that makes them agree.
 */
test('the header keeps its controls in the order the bar draws them', async () => {
  renderShell()

  // The framework loads the toggle's ActionButton on demand, so wait for it to
  // replace the sizing placeholder before reading the bar's controls.
  await screen.findByRole('button', { name: 'Collapse sidebar' })
  const bar = document.querySelector('[data-slot="shell-top-bar"]')
  expect(bar).not.toBeNull()
  const labels = [...(bar as HTMLElement).querySelectorAll('button')].map((button) =>
    button.getAttribute('aria-label')
  )
  expect(labels).toEqual([
    'Previous search query',
    'Next search query',
    'Collapse sidebar',
    'Search and reflect',
    'System status',
    'Actions',
  ])

  // The search belongs to the trailing group, the one the bar draws last.
  expect(
    screen
      .getByRole('button', { name: 'Search and reflect' })
      .closest('[data-slot="shell-top-bar-actions"]')
  ).not.toBeNull()
  // It is not in the shared centre slot, which the bar moves to a second row
  // on a narrow bar while the DOM keeps it before the trailing group.
  expect(document.querySelector('[data-slot="shell-top-bar-search"]')).toBeNull()
})

test('the system status actions are built only when their popover opens', async () => {
  let builds = 0
  renderShell(() => {
    builds += 1
    return <span>System</span>
  })
  expect(builds).toBe(0)
  fireEvent.click(screen.getByRole('button', { name: 'System status' }))
  expect(await screen.findByText('System')).toBeTruthy()
  expect(builds).toBe(1)
})
