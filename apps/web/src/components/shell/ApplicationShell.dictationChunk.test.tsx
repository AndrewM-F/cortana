import { afterEach, expect, mock, test } from 'bun:test'
import { cleanup, render, screen } from '../../test/render'
import { act } from '../../test/act'
import { AppErrorBoundary } from '../AppErrorBoundary'

// Its own file, because the button's module is broken for the whole process.
mock.module('@/voice/SearchDictationButton', () => {
  throw new TypeError('Failed to fetch dynamically imported module')
})
const { ApplicationShell, ShellProvider } = await import('./ApplicationShell')

afterEach(cleanup)

function renderShell() {
  return render(() => (
    <AppErrorBoundary>
      <ShellProvider sidebarOpen={() => true} onSidebarOpenChange={() => {}}>
        <ApplicationShell
          header={{
            query: '',
            loading: false,
            searchRef: { current: null },
            searchTriggerRef: { current: null },
            searchOpen: true,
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
            systemActions: () => <span>System</span>,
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
    </AppErrorBoundary>
  ))
}

test('search works without dictation when the dictation button cannot be fetched', async () => {
  renderShell()
  await act(() => new Promise<void>((resolve) => setTimeout(resolve, 50)))
  expect(screen.queryByText('Cortana needs a reload')).toBeNull()
  expect(screen.getByLabelText('Search your knowledge')).toBeTruthy()
})
