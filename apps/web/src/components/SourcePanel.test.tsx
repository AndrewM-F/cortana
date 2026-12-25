import { afterEach, expect, jest, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, within } from '../test/render'
import { createSignal, flush } from 'solid-js'
import { Bot, Code2, Cloud, Database, GitBranch, MessageCircle } from '@lucide/solid'
import {
  siApple,
  siDiscord,
  siGithub,
  siGmail,
  siGooglecalendar,
  siGoogledrive,
} from 'simple-icons'
import type {
  BrainDocumentSummary,
  BrainStatus,
  DesktopSourceJob,
  SourceKind,
  WorkspaceSettings,
} from '../types'
import { demoStatus } from '../demo/demo'
import { SourcePanel } from './SourcePanel'
import { SourceIcon } from './sourceIcons'
import {
  sourceBrandForKind,
  sourceDisplayName,
  sourceIconForKind,
  sourceKindMetadata,
} from './sourceIconData'
afterEach(cleanup)
const workspace: WorkspaceSettings = {
  id: 'work',
  name: 'Work',
  account_label: null,
  color: '#5A9BD5',
}
const personalWorkspace: WorkspaceSettings = {
  id: 'personal',
  name: 'Personal',
  account_label: null,
  color: '#E8A83B',
}
/** The props every panel here starts from; each test overrides what it exercises. */
const basePanelProps: Parameters<typeof SourcePanel>[0] = {
  status: demoStatus,
  statusError: '',
  workspace: 'work',
  workspaces: [workspace],
  documentQuery: '',
  selected: '',
  documents: [],
  selectedDocument: '',
  documentsLoading: false,
  documentsError: '',
  hasMoreDocuments: false,
  onSelect: () => {},
  onDocumentQueryChange: () => {},
  onSelectDocument: () => {},
  onLoadMoreDocuments: () => {},
  onOpenSourcesSettings: () => {},
  onClose: () => {},
  jobs: [],
}
function renderPanel(
  statusValue: BrainStatus | null,
  statusError: string,
  sourceJobError = '',
  onRetryStatus?: () => void,
  workspaceId = 'work',
  hasMoreDocuments = false
) {
  const docs: BrainDocumentSummary[] = []
  const noJobs: DesktopSourceJob[] = []
  const panel = (
    <SourcePanel
      {...basePanelProps}
      status={statusValue}
      statusError={statusError}
      onRetryStatus={onRetryStatus}
      sourceJobError={sourceJobError}
      workspace={workspaceId}
      workspaces={workspaceId === 'work' ? [workspace] : [personalWorkspace]}
      documents={docs}
      hasMoreDocuments={hasMoreDocuments}
      onToggleSource={() => {}}
      jobs={noJobs}
    />
  )
  render(() => panel)
}
test('shadcn renderer uses shared source controls without a redundant workspace selector', () => {
  renderPanel(demoStatus, '', '', undefined, 'work', true)
  expect(document.querySelector('[data-m7-source-panel]')).toBeTruthy()
  expect(screen.queryByLabelText('Workspace')).toBeNull()
  expect(document.querySelector('[data-slot="select-trigger"]')).toBeNull()
  expect(document.querySelector('[data-slot="input-group-input"]')).toBeTruthy()
  expect(document.querySelectorAll('button').length).toBeGreaterThan(0)
  expect(document.querySelector('[role="switch"]')).toBeTruthy()
})
test('source rows are tree items whose chevron expands without selecting or moving focus', () => {
  const selected: string[] = []
  render(() => <SourcePanel {...basePanelProps} onSelect={(source) => selected.push(source)} />)
  const tree = screen.getByRole('tree', { name: 'Indexed sources' })
  const row = within(tree).getAllByRole('treeitem', { expanded: true })[0]
  expect(row.getAttribute('aria-level')).toBe('1')
  const chevron = row.querySelector('[data-slot="tree-row-disclosure"]') as HTMLElement
  expect(chevron).toBeTruthy()
  // The chevron is a pointer target only: not focusable and not a button.
  expect(chevron.getAttribute('tabindex')).toBeNull()
  fireEvent.click(chevron)
  expect(row.getAttribute('aria-expanded')).toBe('false')
  expect(selected).toEqual([])
})
test('source rows expand and collapse with the arrow keys and keep focus on the row', () => {
  renderPanel(demoStatus, '', '', undefined, 'work', true)
  const row = screen.getAllByRole('treeitem', { expanded: true })[0]
  row.focus()
  flush()
  fireEvent.keyDown(row, { key: 'ArrowLeft' })
  expect(row.getAttribute('aria-expanded')).toBe('false')
  expect(document.activeElement).toBe(row)
  fireEvent.keyDown(row, { key: 'ArrowRight' })
  expect(row.getAttribute('aria-expanded')).toBe('true')
  expect(document.activeElement).toBe(row)
})
const workCodeRow = () => screen.getByRole('treeitem', { name: /^work-code \d/ })
test('a workspace switch keeps source rows keyed to the new workspace for pointer, Enter and Space', () => {
  const duplicateStatus: BrainStatus = {
    ...demoStatus,
    ingestion: {
      ...demoStatus.ingestion,
      configured_sources: [
        ...demoStatus.ingestion.configured_sources,
        {
          ...demoStatus.ingestion.configured_sources[0],
          project: 'personal',
          acl: ['personal'],
        },
      ],
    },
  }
  const selected: Array<[string, string]> = []
  const [workspaceId, setWorkspaceId] = createSignal('work')
  render(() => (
    <SourcePanel
      {...basePanelProps}
      status={duplicateStatus}
      workspace={workspaceId()}
      workspaces={[workspace, personalWorkspace]}
      selected="work-code"
      onSelect={(source, project) => selected.push([source, project])}
    />
  ))
  // Collapse the Work row so stale expansion state would show up after the switch.
  workCodeRow().focus()
  fireEvent.keyDown(workCodeRow(), { key: 'ArrowLeft' })
  expect(workCodeRow().getAttribute('aria-expanded')).toBe('false')

  setWorkspaceId('personal')
  flush()
  // The same-named connector in the other workspace is a different row: it is
  // expanded, selected (the shell keeps the source name) and addressed by its
  // own workspace.
  expect(workCodeRow().getAttribute('aria-expanded')).toBe('true')
  expect(workCodeRow().getAttribute('aria-selected')).toBe('true')
  expect(workCodeRow().getAttribute('data-tree-id')).toBe('personal:work-code')

  fireEvent.click(workCodeRow())
  workCodeRow().focus()
  fireEvent.keyDown(workCodeRow(), { key: 'Enter' })
  fireEvent.keyDown(workCodeRow(), { key: ' ' })
  expect(selected).toEqual([
    ['work-code', 'personal'],
    ['work-code', 'personal'],
    ['work-code', 'personal'],
  ])
  // Keyboard focus stays on the row and Left/Right still act on it.
  expect(document.activeElement).toBe(workCodeRow())
  fireEvent.keyDown(workCodeRow(), { key: 'ArrowLeft' })
  expect(workCodeRow().getAttribute('aria-expanded')).toBe('false')
  expect(document.activeElement).toBe(workCodeRow())
})
test('Enter and Space select the focused source row', () => {
  const selected: string[] = []
  render(() => <SourcePanel {...basePanelProps} onSelect={(source) => selected.push(source)} />)
  const row = screen.getAllByRole('treeitem', { expanded: true })[0]
  row.focus()
  flush()
  fireEvent.keyDown(row, { key: 'Enter' })
  fireEvent.keyDown(row, { key: ' ' })
  expect(selected).toHaveLength(2)
  expect(selected[0]).toBe(selected[1])
})
test('SourcePanel uses the shared secondary action style for pagination', () => {
  renderPanel(demoStatus, '', '', undefined, 'work', true)
  expect(
    screen.getByRole('button', {
      name: 'Load next page',
    }).className
  ).toContain('bg-secondary')
})
test('SourcePanel reports loading while status is still resolving', () => {
  renderPanel(null, '')
  expect(screen.getByText('Loading source index and health…')).toBeTruthy()
})
test('the document filter row renders a single input box', () => {
  renderPanel(demoStatus, '')
  const row = document.querySelector('[data-slot="input-group"]') as HTMLElement
  expect(row).toBeTruthy()
  // The shared input group owns the single border and focus ring.
  expect(row.querySelectorAll('input')).toHaveLength(1)
  const input = screen.getByLabelText('Filter documents') as HTMLInputElement
  expect(row.contains(input)).toBe(true)
  expect(input.getAttribute('placeholder')).toBe('Filter documents')
})
test('source panel uses the shell workspace scope without a duplicate picker', () => {
  renderPanel(demoStatus, '')
  expect(
    screen.queryByRole('combobox', {
      name: 'Workspace',
    })
  ).toBeNull()
  expect(screen.getByLabelText('Documents in Work / All sources')).toBeTruthy()
})
test('SourcePanel never falls back to an all-workspaces source tree', () => {
  render(() => (
    <SourcePanel {...basePanelProps} workspace="" workspaces={[workspace, personalWorkspace]} />
  ))
  expect(
    screen.getByRole('treeitem', {
      name: /^work-code/,
    })
  ).toBeTruthy()
  expect(
    screen.queryByRole('treeitem', {
      name: /^personal-gmail/,
    })
  ).toBeNull()
})
test('SourcePanel surfaces status errors instead of empty-source phantom state', () => {
  renderPanel(null, 'Status unavailable')
  expect(screen.getByText('Status unavailable')).toBeTruthy()
  expect(screen.getByText('Ingestion status unavailable')).toBeTruthy()
  expect(screen.queryByText('No indexed sources yet.')).toBeNull()
})
test('SourcePanel exposes a bounded retry action for status errors', () => {
  let retries = 0
  renderPanel(null, 'Status unavailable', '', () => {
    retries += 1
  })
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Retry status',
    })
  )
  expect(retries).toBe(1)
})
test('SourcePanel keeps the last known source index visible during a refresh failure', () => {
  renderPanel(demoStatus, 'Status refresh failed')
  expect(screen.getByText(/Status refresh failed Showing the last known source index/)).toBeTruthy()
  expect(
    screen.getByRole('treeitem', {
      name: /^work-code/,
    })
  ).toBeTruthy()
})
test('SourcePanel exposes a retry action for document list failures', () => {
  let retries = 0
  render(() => (
    <SourcePanel
      {...basePanelProps}
      documentsError="Document list unavailable"
      onRetryDocuments={() => {
        retries += 1
      }}
    />
  ))
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Retry documents',
    })
  )
  expect(retries).toBe(1)
})
test('SourcePanel keeps cancellation failures separate from runtime health', () => {
  renderPanel(demoStatus, '', 'Source job cancellation failed')
  expect(screen.getByText('Source job cancellation failed').getAttribute('role')).toBe('status')
  expect(screen.queryByText('Status unavailable')).toBeNull()
})
test('document filter exposes a clear action only when text is present', () => {
  let nextQuery = 'unchanged'
  render(() => (
    <SourcePanel
      {...basePanelProps}
      documentQuery="legacy"
      onDocumentQueryChange={(query) => {
        nextQuery = query
      }}
    />
  ))
  expect(
    screen.getByRole('button', {
      name: 'Clear document filter',
    })
  ).toBeTruthy()
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Clear document filter',
    })
  )
  expect(nextQuery).toBe('')
  cleanup()
  renderPanel(demoStatus, '')
  expect(
    screen.queryByRole('button', {
      name: 'Clear document filter',
    })
  ).toBeNull()
})
test('SourcePanel has one shortcut to the Sources settings section', () => {
  let sourcesOpenCalls = 0
  const openSourcesSettings = () => {
    sourcesOpenCalls += 1
  }
  render(() => (
    <SourcePanel {...basePanelProps} status={null} onOpenSourcesSettings={openSourcesSettings} />
  ))
  // Adding and configuring a source both happen in Settings, so one control
  // reaches it.
  expect(screen.queryByLabelText('Add source')).toBeNull()
  const settings = screen.getByLabelText('Source settings')
  expect(settings.getAttribute('title')).toBeNull()
  expect(settings.getAttribute('aria-label')).toBe('Source settings')
  fireEvent.click(settings)
  expect(sourcesOpenCalls).toBe(1)
})
test('source icons use the exact configured connector kind', () => {
  expect(sourceIconForKind('filesystem')).toBe(Code2)
  expect(sourceIconForKind('google-drive')).toBe(Cloud)
  expect(sourceIconForKind('github')).toBe(GitBranch)
  expect(sourceIconForKind('slack')).toBe(MessageCircle)
  expect(sourceIconForKind('buzz')).toBe(Bot)
  expect(sourceIconForKind('slack-archive')).toBe(Database)
})
test('source metadata covers every configured kind and keeps legacy fallbacks', () => {
  const kinds = [
    'filesystem',
    'apple-notes',
    'buzz',
    'google-drive',
    'gmail',
    'google-calendar',
    'github',
    'gitlab',
    'gitlab-activity',
    'slack',
    'discord',
    'website',
    'external',
  ] satisfies SourceKind[]

  expect(Object.keys(sourceKindMetadata).toSorted()).toEqual([...kinds].toSorted())
  for (const kind of kinds) {
    const metadata = sourceKindMetadata[kind]
    expect(sourceIconForKind(kind)).toBe(metadata.icon)
    expect(sourceDisplayName(kind, 'fallback')).toBe(metadata.displayName)
    expect(sourceBrandForKind(kind)).toBe(metadata.brand)
  }
  expect(sourceDisplayName('indexed', 'Indexed source')).toBe('Indexed source')
  for (const unknown of ['unknown-kind', 'constructor', 'toString', '__proto__']) {
    expect(sourceIconForKind(unknown)).toBe(Database)
    expect(sourceBrandForKind(unknown)).toBeUndefined()
    expect(sourceDisplayName(unknown, 'ignored')).toBe('External source')
  }
})
test('source icons keep brand fidelity for Notes and Drive and fall back to lucide glyphs', () => {
  // Apple Notes must not render as the generic code/folder glyph, and Drive
  // must render its brand mark rather than the plain cloud fallback.
  expect(sourceBrandForKind('apple-notes')).toBeDefined()
  expect(sourceBrandForKind('google-drive')).toBeDefined()
  expect(sourceBrandForKind('gmail')).toBeDefined()
  expect(sourceBrandForKind('google-calendar')).toBeDefined()
  const { container: notesContainer } = render(() => <SourceIcon kind="apple-notes" />)
  const notesPath = notesContainer.querySelector('svg path')
  expect(notesPath).toBeTruthy()
  expect(notesPath?.getAttribute('d')).toBe(sourceBrandForKind('apple-notes')?.path)
  const { container: driveContainer } = render(() => <SourceIcon kind="google-drive" />)
  const drivePath = driveContainer.querySelector('svg path')
  expect(drivePath).toBeTruthy()
  expect(drivePath?.getAttribute('d')).toBe(sourceBrandForKind('google-drive')?.path)
  // Brand marks take the surrounding ink; raw brand hexes vanish on dark chrome.
  expect(driveContainer.querySelector('svg')?.getAttribute('fill')).toBe('currentColor')

  // Connectors without a brand glyph render their lucide fallback icon.
  const { container: filesContainer } = render(() => <SourceIcon kind="filesystem" />)
  const filesSvg = filesContainer.querySelector('svg')
  expect(filesSvg).toBeTruthy()
  // Lucide glyphs are stroke-based (fill="none"); brand marks are filled.
  expect(filesSvg?.getAttribute('fill')).toBe('none')
  expect(filesSvg?.querySelector('path')).toBeTruthy()
})
test('source brand marks match the installed simple-icons glyphs', () => {
  for (const [kind, icon] of [
    ['apple-notes', siApple],
    ['google-drive', siGoogledrive],
    ['gmail', siGmail],
    ['google-calendar', siGooglecalendar],
    ['github', siGithub],
    ['discord', siDiscord],
  ] as const) {
    expect(sourceBrandForKind(kind)?.path).toBe(icon.path)
  }
})
test('source selection is scoped to the active workspace when names repeat', () => {
  const duplicateStatus: BrainStatus = {
    ...demoStatus,
    ingestion: {
      ...demoStatus.ingestion,
      configured_sources: [
        ...demoStatus.ingestion.configured_sources,
        {
          ...demoStatus.ingestion.configured_sources[0],
          project: 'personal',
          acl: ['personal'],
        },
      ],
    },
  }
  render(() => <SourcePanel {...basePanelProps} status={duplicateStatus} selected="work-code" />)
  const rows = screen.getAllByRole('treeitem', {
    name: /^work-code \d/,
  })
  expect(rows).toHaveLength(1)
  expect(rows.filter((row) => row.getAttribute('aria-selected') === 'true')).toHaveLength(1)
})
test('source rows are named tree items and report the selected source', () => {
  render(() => <SourcePanel {...basePanelProps} selected="work-code" />)
  const row = screen.getByRole('treeitem', {
    name: /work-code \d+/,
  })
  expect(row.getAttribute('aria-selected')).toBe('true')
  expect(row.getAttribute('aria-level')).toBe('1')
})
test('source panel exposes setup and browser authorization actions only when required', () => {
  let setupSource = ''
  let setupProject = ''
  let authorizedSource = ''
  let authorizedProject = ''
  const actionStatus: BrainStatus = {
    ...demoStatus,
    ingestion: {
      ...demoStatus.ingestion,
      configured_sources: demoStatus.ingestion.configured_sources.map((source) =>
        source.source === 'team-slack'
          ? {
              ...source,
              authorization: {
                method: 'token' as const,
                setup_required: true,
                authorized: false,
              },
            }
          : source.source === 'personal-drive'
            ? {
                ...source,
                authorization: {
                  method: 'google_oauth' as const,
                  setup_required: false,
                  authorized: false,
                },
              }
            : source
      ),
    },
  }
  actionStatus.ingestion.configured_sources.push({
    name: 'work-github',
    source: 'work-github',
    kind: 'github',
    project: 'work',
    enabled: true,
    acl: ['work'],
    max_documents: 100,
    max_bytes: 1_048_576,
    max_duration_seconds: 300,
    authorization: {
      method: 'github_oauth',
      setup_required: false,
      authorized: false,
    },
  })
  render(() => (
    <SourcePanel
      {...basePanelProps}
      status={actionStatus}
      workspaces={[workspace, personalWorkspace]}
      onOpenSourceSetup={(source, project) => {
        setupSource = source
        setupProject = project
      }}
      onAuthorizeSource={(source, project) => {
        authorizedSource = source
        authorizedProject = project
      }}
    />
  ))
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Open team-slack setup',
    })
  )
  expect(setupSource).toBe('team-slack')
  expect(setupProject).toBe('work')
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Authorize work-github',
    })
  )
  expect(authorizedSource).toBe('work-github')
  expect(authorizedProject).toBe('work')
  cleanup()
  render(() => (
    <SourcePanel
      {...basePanelProps}
      status={actionStatus}
      workspace="personal"
      workspaces={[personalWorkspace, workspace]}
      onAuthorizeSource={(source, project) => {
        authorizedSource = source
        authorizedProject = project
      }}
    />
  ))
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Authorize personal-drive',
    })
  )
  expect(authorizedSource).toBe('personal-drive')
  expect(authorizedProject).toBe('personal')
  expect(
    screen.queryByRole('button', {
      name: 'Authorize team-slack',
    })
  ).toBeNull()
})
test('Google setup action identifies the source editor instead of a provider URL', () => {
  let setupSource = ''
  const actionStatus: BrainStatus = {
    ...demoStatus,
    ingestion: {
      ...demoStatus.ingestion,
      configured_sources: demoStatus.ingestion.configured_sources.map((source) =>
        source.source === 'personal-drive'
          ? {
              ...source,
              authorization: {
                method: 'google_oauth' as const,
                setup_required: true,
                authorized: false,
              },
            }
          : source
      ),
    },
  }
  render(() => (
    <SourcePanel
      {...basePanelProps}
      status={actionStatus}
      workspace="personal"
      workspaces={[personalWorkspace]}
      onOpenSourceSetup={(source) => {
        setupSource = source
      }}
    />
  ))
  const setup = screen.getByRole('button', {
    name: 'Open personal-drive setup',
  })
  expect(setup.getAttribute('title')).toBeNull()
  expect(setup.getAttribute('aria-label')).toBe('Open personal-drive setup')
  fireEvent.click(setup)
  expect(setupSource).toBe('personal-drive')
})
test('active source jobs expose a cancellation control in the source panel', () => {
  let cancelled = ''
  const job: DesktopSourceJob = {
    id: 'source-1-1',
    operation: 'validation',
    source: 'work-code',
    kind: 'filesystem',
    project: 'work',
    acl: ['work'],
    status: 'running',
    summary: 'validating',
    log: '',
    started_at_unix_seconds: 1785000000,
    completed_at_unix_seconds: null,
    exit_code: null,
    retryable: false,
    writes_indexed_data: false,
    budget: null,
  }
  render(() => (
    <SourcePanel
      {...basePanelProps}
      onCancelSourceJob={(id) => {
        cancelled = id
      }}
      jobs={[job]}
    />
  ))
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Cancel work work-code validation',
    })
  )
  expect(cancelled).toBe('source-1-1')
})
test('the elapsed time of an active source job keeps counting', () => {
  jest.useFakeTimers()
  try {
    jest.setSystemTime(new Date('2026-10-23T00:00:10Z'))
    const job: DesktopSourceJob = {
      id: 'source-1-1',
      operation: 'validation',
      source: 'work-code',
      kind: 'filesystem',
      project: 'work',
      acl: ['work'],
      status: 'running',
      summary: '',
      log: '',
      started_at_unix_seconds: Date.parse('2026-10-23T00:00:00Z') / 1000,
      completed_at_unix_seconds: null,
      exit_code: null,
      retryable: false,
      writes_indexed_data: false,
      budget: null,
    }
    render(() => <SourcePanel {...basePanelProps} jobs={[job]} />)
    expect(screen.getByText(/running · 10s \//)).toBeTruthy()
    jest.advanceTimersByTime(5000)
    flush()
    expect(screen.getByText(/running · 15s \//)).toBeTruthy()
  } finally {
    cleanup()
    jest.useRealTimers()
  }
})
const explorerDocs: BrainDocumentSummary[] = [
  {
    id: 'doc-1',
    source: 'work-code',
    source_id: 'src/main.rs',
    title: 'Main entrypoint',
    uri: null,
    updated_at: '2026-07-28T14:42:00Z',
    project: 'work',
    chunk_count: 3,
    content_chars: 1200,
  },
  {
    id: 'doc-2',
    source: 'work-drive',
    source_id: 'release-process',
    title: 'Release checklist',
    uri: 'https://example.test/releases',
    updated_at: '2026-07-24T10:12:00Z',
    project: 'work',
    chunk_count: 2,
    content_chars: 800,
  },
]
function renderExplorer(selected: string) {
  return render(() => (
    <SourcePanel
      {...basePanelProps}
      selected={selected}
      documents={explorerDocs}
      onToggleSource={() => {}}
    />
  ))
}
test('document explorer heading follows the workspace -> source hierarchy', () => {
  renderExplorer('work-code')
  // Selected source: the breadcrumb names the workspace and then the
  // human-facing source label, never a legacy workflow/folder label.
  const heading = screen.getByLabelText('Documents in Work / Files & code')
  expect(heading.textContent).toContain('Work')
  expect(heading.textContent).toContain('Files & code')
})
test('document explorer heading stays workspace-scoped when no source is selected', () => {
  renderExplorer('')
  // Unselected: the explorer is scoped to the active workspace's sources,
  // not to an all-workspaces view.
  expect(screen.getByLabelText('Documents in Work / All sources')).toBeTruthy()
  expect(screen.queryByLabelText(/Documents in Personal/)).toBeNull()
})
test('shared document rows preserve source names and avoid legacy workflow/folder labels', () => {
  const { container } = renderExplorer('')
  const rows = container.querySelectorAll('[data-m7-document-row]')
  expect(rows).toHaveLength(explorerDocs.length)
  // Each shared row keeps its source disambiguation and option semantics.
  expect(
    screen.getByRole('option', {
      name: /Main entrypoint/,
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('option', {
      name: /Release checklist/,
    })
  ).toBeTruthy()
  // Legacy workflow/folder terminology must not appear anywhere in the
  // Knowledge sources panel or its document explorer.
  expect(screen.queryByText(/workflow/i)).toBeNull()
  expect(screen.queryByText(/folder/i)).toBeNull()
})
test('source panel is the only Knowledge surface with enable switches', () => {
  const { container } = renderExplorer('')
  const switches = container.querySelectorAll('[role="switch"]')
  expect(switches.length).toBeGreaterThan(0)
  for (const control of Array.from(switches)) {
    expect(control.closest('[data-m7-source-panel]')).toBeTruthy()
  }
  // The document explorer itself never offers an enable/disable control.
  expect(container.querySelector('.document-explorer [role="switch"]')).toBeNull()
})
test('active source jobs lock a source that uses a canonical label', () => {
  const labeledStatus: BrainStatus = {
    ...demoStatus,
    ingestion: {
      ...demoStatus.ingestion,
      configured_sources: demoStatus.ingestion.configured_sources.map((source) =>
        source.source === 'work-code'
          ? Object.assign({}, source, {
              source: 'code-label',
              enabled: true,
            })
          : source
      ),
    },
    sources: demoStatus.sources.map((source) =>
      source.source === 'work-code'
        ? Object.assign({}, source, {
            source: 'code-label',
          })
        : source
    ),
  }
  const job: DesktopSourceJob = {
    id: 'source-1-1',
    operation: 'validation',
    source: 'work-code',
    kind: 'filesystem',
    project: 'work',
    acl: ['work'],
    status: 'running',
    summary: 'validating',
    log: '',
    started_at_unix_seconds: 1785000000,
    completed_at_unix_seconds: null,
    exit_code: null,
    retryable: false,
    writes_indexed_data: false,
    budget: null,
  }
  render(() => (
    <SourcePanel
      {...basePanelProps}
      status={labeledStatus}
      onToggleSource={() => {}}
      jobs={[job]}
    />
  ))
  const toggle = screen.getByRole('switch', {
    name: 'Disable work-code',
  })
  // The switch role sits on ui's native checkbox, which carries the disabled state itself.
  expect((toggle as HTMLInputElement).disabled).toBe(true)
})
test('an emptied document list stays mounted for the next scope and starts it from the top', () => {
  const [documents, setDocuments] = createSignal<BrainDocumentSummary[]>(explorerDocs)
  const [loading, setLoading] = createSignal(false)
  render(() => (
    <SourcePanel {...basePanelProps} documents={documents()} documentsLoading={loading()} />
  ))
  const list = screen.getByRole('listbox', { name: 'Documents' })
  list.scrollTop = 120
  setLoading(true)
  flush()
  setDocuments([])
  flush()
  expect(screen.getByText('Loading documents…')).toBeTruthy()
  expect(screen.queryByRole('listbox', { name: 'Documents' })).toBeNull()
  setDocuments(explorerDocs.slice(1))
  flush()
  setLoading(false)
  flush()
  expect(screen.getByRole('listbox', { name: 'Documents' })).toBe(list)
  expect(list.scrollTop).toBe(0)
  expect(screen.queryByText('Loading documents…')).toBeNull()
  expect(screen.getAllByRole('option')).toHaveLength(explorerDocs.length - 1)
})
test('a source that came back empty offers to remove its documents', () => {
  const status = structuredClone(demoStatus)
  status.sync_runs[0].emptied_since = '2026-07-29T14:38:00Z'
  const removed: string[][] = []
  const props = { ...basePanelProps, workspace: 'personal', workspaces: [personalWorkspace] }
  render(() => (
    <SourcePanel
      {...props}
      status={status}
      onRemoveEmptied={(source, project) => removed.push([source, project])}
    />
  ))
  expect(screen.getByRole('treeitem', { name: /personal-gmail/ }).getAttribute('title')).toBe(
    'Found no documents; kept the indexed ones'
  )
  fireEvent.click(screen.getByRole('button', { name: /^Remove the documents of/ }))
  expect(removed).toEqual([['personal-gmail', 'personal']])
  cleanup()

  // The browser has no source actions: the mark stays, the action does not.
  render(() => <SourcePanel {...props} status={status} />)
  expect(screen.queryByRole('button', { name: /^Remove the documents of/ })).toBeNull()
  cleanup()

  render(() => <SourcePanel {...props} onRemoveEmptied={() => {}} />)
  expect(screen.queryByRole('button', { name: /^Remove the documents of/ })).toBeNull()
})
