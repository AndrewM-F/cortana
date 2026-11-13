import { isActionDisabled } from './test/actionState'
import { searchField } from './test/searchMenu'
import { expect, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor } from 'solid-testing-library'
import { demoEvidence, demoStatus } from './demo/demo'
import { answerResponse } from './test/fixtures'
import { activeView } from './test/activeView'
import type { DesktopSourceJob } from './types'
import {
  ActivityInbox,
  UtilityView,
  contextBundle,
  openSidebarDestination,
  railButton,
  renderApp,
  state,
} from './test/utilityAppHarness'

test('Inbox renders current sync attention and a truthful idle empty state', async () => {
  // The demo status contains a budget-exceeded sync run that needs attention.
  await renderApp()
  fireEvent.click(railButton('Inbox'))
  await screen.findByRole('heading', {
    level: 1,
    name: 'Inbox',
  })
  expect(screen.getByText('community-discord')).toBeTruthy()
  expect(screen.getByText('Budget exceeded')).toBeTruthy()
  // A clean sync run must not be listed as attention.
  expect(screen.queryByText('Succeeded')).toBeNull()

  // An idle index renders the truthful empty state instead of fabricated history.
  cleanup()
  state.status = {
    ...demoStatus,
    sync_runs: [],
  }
  await renderApp()
  fireEvent.click(railButton('Inbox'))
  await waitFor(() => expect(screen.getByText('No sync attention')).toBeTruthy())
  expect(
    screen.getByRole('button', {
      name: 'Open settings',
    })
  ).toBeTruthy()
})
test('shadcn Inbox shares the responsive utility-page spacing contract', () => {
  render(() => <ActivityInbox status={demoStatus} sourceJobs={[]} onOpenSettings={() => {}} />)
  const inbox = screen
    .getByRole('heading', {
      level: 1,
      name: 'Inbox',
    })
    .closest('.utility-view')
  expect(inbox?.className).toContain('utility-view')
  expect(inbox?.querySelector('[data-slot="page-header"]')).toBeTruthy()
  expect(inbox?.querySelector('[data-m7-activity-body][data-utility-body]')).toBeTruthy()
  expect(inbox?.querySelector('[data-slot="card-title"]')?.textContent).toContain(
    'community-discord'
  )
  expect(screen.getByRole('heading', { level: 2, name: 'Sync attention' })).toBeTruthy()
  expect(inbox?.querySelector('[data-slot="card-description"]')?.textContent).toContain('started')
  expect(inbox?.querySelector('.max-w-5xl')).toBeNull()
})
test('Inbox shows an indeterminate bar for a running sync without a document budget', () => {
  const status = {
    ...demoStatus,
    sync_runs: [
      {
        ...demoStatus.sync_runs[0],
        source: 'unbounded-drive',
        status: 'running' as const,
        completed_at: null,
        budget_documents: 0,
      },
    ],
  }
  render(() => <ActivityInbox status={status} sourceJobs={[]} onOpenSettings={() => {}} />)
  const bar = screen.getByRole('progressbar', { name: 'unbounded-drive sync progress' })
  expect(bar.querySelector('.animate-indeterminate')).toBeTruthy()
})
test('Inbox does not claim clean sync history while runtime status is unavailable', () => {
  let retries = 0
  render(() => (
    <ActivityInbox
      status={null}
      statusError="Runtime status unavailable"
      sourceJobs={[]}
      onOpenSettings={() => {}}
      onRetryStatus={() => {
        retries += 1
      }}
    />
  ))
  expect(screen.getByText('Sync health unavailable')).toBeTruthy()
  expect(screen.getByText('Runtime status unavailable')).toBeTruthy()
  expect(screen.queryByText('No sync attention')).toBeNull()
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Retry status',
    })
  )
  expect(retries).toBe(1)
})
test('Inbox retains terminal source-job history after the job stops running', () => {
  const job: DesktopSourceJob = {
    id: 'source-1',
    operation: 'validation',
    source: 'work-code',
    kind: 'filesystem',
    project: 'work',
    acl: ['work'],
    status: 'failed',
    summary: 'Connector validation failed.',
    log: 'permission denied',
    started_at_unix_seconds: 1_785_000_000,
    completed_at_unix_seconds: 1_785_000_012,
    exit_code: 1,
    retryable: true,
    writes_indexed_data: false,
    budget: null,
  }
  render(() => (
    <ActivityInbox
      status={{
        ...demoStatus,
        sync_runs: [],
      }}
      sourceJobs={[job]}
      sourceJobError="Source job cancellation failed"
      onOpenSettings={() => {}}
    />
  ))
  expect(screen.getByText('Recent source jobs')).toBeTruthy()
  expect(screen.getByText('work-code · Budget validation')).toBeTruthy()
  expect(screen.getByText('Failed')).toBeTruthy()
  expect(screen.getByText('Completed in 12 seconds')).toBeTruthy()
  fireEvent.click(screen.getByText('View job log'))
  expect(screen.getByText('permission denied')).toBeTruthy()
  expect(screen.getByText('Source jobs unavailable')).toBeTruthy()
  expect(screen.getByText('Source job cancellation failed')).toBeTruthy()
})
test('Inbox keeps a cancelling source job visibly in progress until it exits', () => {
  const job: DesktopSourceJob = {
    id: 'source-cancelling',
    operation: 'trial-sync',
    source: 'work-code',
    kind: 'filesystem',
    project: 'work',
    acl: ['work'],
    status: 'cancelling',
    summary: 'Cancelling source trial-sync…',
    log: '',
    started_at_unix_seconds: 1_785_000_000,
    completed_at_unix_seconds: null,
    exit_code: null,
    retryable: false,
    writes_indexed_data: true,
    budget: null,
  }
  render(() => (
    <ActivityInbox
      status={{
        ...demoStatus,
        sync_runs: [],
      }}
      sourceJobs={[job]}
      onOpenSettings={() => {}}
      onCancelSourceJob={() => {}}
    />
  ))
  expect(screen.getByText('Cancelling…')).toBeTruthy()
  expect(
    isActionDisabled(
      screen.getByRole('button', {
        name: 'Cancel work work-code trial-sync',
      })
    )
  ).toBe(true)
})
test('Index renders live BrainStatus metrics and a truthful loading empty state', async () => {
  await renderApp()
  await openSidebarDestination('Index')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Index',
      })
    ).toBeTruthy()
  )

  // Real metric content from the current status snapshot.
  expect(screen.getByText('9,834')).toBeTruthy()
  expect(screen.getByText('128,412')).toBeTruthy()
  expect(screen.getByText('42,891 entries')).toBeTruthy()
  expect(screen.getByText('synthesized')).toBeTruthy()

  // Without a status error, the shell is still waiting for the runtime rather
  // than claiming that the index is offline.
  cleanup()
  state.status = null
  await renderApp()
  await openSidebarDestination('Index')
  await waitFor(() => expect(screen.getByText('Loading index')).toBeTruthy())
  expect(screen.getByText('Open settings')).toBeTruthy()
})
test('Agent tools prompts retrieval and then shows the generated context metrics', async () => {
  await renderApp()
  fireEvent.click(railButton('Agent tools'))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Agent tools',
      })
    ).toBeTruthy()
  )

  // No bundle has been generated yet: the view clearly prompts retrieval.
  expect(screen.getByText('No context generated yet')).toBeTruthy()
  expect(
    screen.getByRole('button', {
      name: 'Retrieve context',
    })
  ).toBeTruthy()
  // The agent context window reflects the real current session state.
  expect(screen.getByText(/tokens assembled from the active query/)).toBeTruthy()

  // Retrieval succeeds and the generated bundle's real metrics render.
  state.context = contextBundle
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Retrieve context',
    })
  )
  await waitFor(() => expect(screen.getByText('Retrieved')).toBeTruthy())
  expect(screen.getByText('512')).toBeTruthy()
  expect(screen.getByText('8,000')).toBeTruthy()
  expect(screen.getByText('Deployment playbook')).toBeTruthy()
  expect(screen.getByText('How do releases work?')).toBeTruthy()
})
test('Agent tools copies the exact generated context bundle for local agent handoff', async () => {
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
  try {
    render(() => (
      <UtilityView
        kind="agent-tools"
        status={demoStatus}
        query={contextBundle.query}
        answer={answerResponse}
        evidence={contextBundle.evidence}
        loading={false}
        error=""
        contextBundle={contextBundle}
        contextLoading={false}
        contextError=""
        contextTokens={contextBundle.metrics.estimated_tokens}
        onSearchFocus={() => {}}
        onRetrieveContext={() => {}}
        onOpenSettings={() => {}}
      />
    ))
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Copy MCP-equivalent context',
      })
    )
    await waitFor(() => expect(screen.getByText('Context copied')).toBeTruthy())
    expect(copiedText).toBe(contextBundle.context)
  } finally {
    Object.defineProperty(navigator, 'clipboard', {
      value: originalClipboard,
      configurable: true,
    })
  }
})
test('Conversations shows the session state and offers search focus', async () => {
  await renderApp()
  fireEvent.click(railButton('Conversations'))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Conversations',
      })
    ).toBeTruthy()
  )

  // No question has been answered yet: truthful empty state with search focus.
  expect(screen.getByText('No conversation yet')).toBeTruthy()
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Search the brain',
    })
  )
  // Compare nodes by identity so retries do not serialize the whole DOM.
  await waitFor(() => {
    const input = screen.queryByLabelText('Search your knowledge')
    expect(input !== null && document.activeElement === input).toBe(true)
  })

  // After a successful search, the current query/answer/evidence state renders.
  state.answer = () => Promise.resolve(answerResponse)
  const input = searchField()
  fireEvent.input(input, {
    target: {
      value: 'release cadence',
    },
  })
  fireEvent.submit(input.closest('form')!)
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'release cadence',
      })
    ).toBeTruthy()
  )
  fireEvent.click(railButton('Conversations'))
  await waitFor(() => expect(activeView().getByText('4 cited passages')).toBeTruthy())
  expect(activeView().getByText(/Merge short-lived changes into main/)).toBeTruthy()
  expect(activeView().getByText('How do releases work?')).toBeTruthy()
})
test('Conversations separates the unreachable-brain error from the offline hint', () => {
  render(() => (
    <UtilityView
      kind="conversations"
      status={null}
      query="release"
      answer={null}
      evidence={[]}
      loading={false}
      error="Failed to fetch"
      contextBundle={null}
      contextLoading={false}
      contextError=""
      contextTokens={0}
      onSearchFocus={() => {}}
      onRetrieveContext={() => {}}
      onOpenSettings={() => {}}
    />
  ))
  expect(screen.getByText('The brain is unreachable')).toBeTruthy()
  expect(
    screen.getByText('Failed to fetch. Start the API, or add ?demo=1 to preview.')
  ).toBeTruthy()
  // An error that already ends a sentence is not given a second stop.
  cleanup()
  render(() => (
    <UtilityView
      kind="conversations"
      status={null}
      query="release"
      answer={null}
      evidence={[]}
      loading={false}
      error="Answer request failed (503)."
      contextBundle={null}
      contextLoading={false}
      contextError=""
      contextTokens={0}
      onSearchFocus={() => {}}
      onRetrieveContext={() => {}}
      onOpenSettings={() => {}}
    />
  ))
  expect(
    screen.getByText('Answer request failed (503). Start the API, or add ?demo=1 to preview.')
  ).toBeTruthy()
})
test('shadcn conversations compose cards and actions from the generated primitives', () => {
  render(() => (
    <UtilityView
      kind="conversations"
      status={demoStatus}
      query={answerResponse.query}
      answer={answerResponse}
      evidence={demoEvidence}
      loading={false}
      error=""
      contextBundle={null}
      contextLoading={false}
      contextError=""
      contextTokens={0}
      onSearchFocus={() => {}}
      onRetrieveContext={() => {}}
      onOpenSettings={() => {}}
    />
  ))
  expect(document.querySelector('[data-m7-utility-view="conversations"]')).toBeTruthy()
  expect(document.querySelector('[data-slot="card"]')).toBeTruthy()
  expect(
    screen
      .getByRole('button', {
        name: 'Search the brain',
      })
      .getAttribute('type')
  ).toBe('button')
})
