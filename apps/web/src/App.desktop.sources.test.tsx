import { isActionDisabled } from './test/actionState'
import { expect, test } from 'bun:test'
import userEvent from '@testing-library/user-event'
import { fireEvent, render, screen, waitFor, within } from './test/render'
import { demoStatus } from './demo/demo'
import { desktopSettings } from './test/fixtures'
import type { SourceSettings } from './types'
import { activeView } from './test/activeView'
import {
  App,
  continueConfirmation,
  editSettingsDraftBehindConfirmation,
  findSystemAction,
  googleEnvOnlySource,
  googleSource,
  openSidebarDestination,
  openSystemStatus,
  saveSettingsBehindConfirmation,
  state,
  updatesButtonName,
  workSource,
} from './test/desktopAppHarness'

test('settings add controls avoid reusing removed identifiers', async () => {
  const originalSettings = state.settings
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.settings = {
    ...desktopSettings,
    workspaces: [
      {
        id: 'workspace-1',
        name: 'One',
        account_label: null,
        color: '#5A9BD5',
      },
      {
        id: 'workspace-2',
        name: 'Two',
        account_label: null,
        color: '#E8A83B',
      },
    ],
    sources: [
      {
        ...workSource,
        name: 'source-1',
        project: 'workspace-2',
      },
      {
        ...workSource,
        name: 'source-2',
        project: 'workspace-2',
      },
    ],
    auth_principals: [
      {
        principal: 'agent-1',
        token_env: 'CORTANA_AGENT_1_TOKEN',
        scopes: ['query', 'status'],
        acl: ['workspace-1'],
      },
      {
        principal: 'agent-2',
        token_env: 'CORTANA_AGENT_2_TOKEN',
        scopes: ['query', 'status'],
        acl: ['workspace-2'],
      },
    ],
  }
  try {
    render(() => <App />)
    await screen.findByRole('button', { name: 'Search and reflect' })
    await openSidebarDestination('Settings')
    await screen.findByRole('heading', {
      level: 1,
      name: 'Settings',
    })
    fireEvent.click(
      await screen.findByRole('tab', {
        name: 'Workspaces',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Remove One',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: /Add workspace/,
      })
    )
    fireEvent.click(
      screen
        .getAllByRole('button', {
          name: 'Advanced workspace details',
        })
        .at(-1)!
    )
    expect(
      (screen.getAllByLabelText(/Scope ID/) as HTMLInputElement[]).map((input) => input.value)
    ).toContain('new-workspace')
    fireEvent.click(
      await screen.findByRole('tab', {
        name: 'Sources',
      })
    )
    fireEvent.click(
      await screen.findByRole('tab', {
        name: /Two/,
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Remove source-1',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Add source',
      })
    )
    expect(
      await screen.findByRole('dialog', {
        name: 'Choose a source type',
      })
    ).toBeTruthy()
    fireEvent.click(
      await screen.findByRole('radio', {
        name: 'Buzz',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Add Buzz',
      })
    )
    fireEvent.click(
      await screen.findByRole('tab', {
        name: /Two/,
      })
    )
    fireEvent.click(
      screen
        .getAllByRole('button', {
          name: /Advanced source settings/,
        })
        .at(-1)!
    )
    expect(
      (screen.getAllByLabelText(/Source name/) as HTMLInputElement[]).map((input) => input.value)
    ).toContain('source-1')
    expect(
      await screen.findByRole('img', {
        name: 'Buzz connector',
      })
    ).toBeTruthy()
    expect(
      screen.queryByRole('combobox', {
        name: 'Workspace for source-1',
      })
    ).toBeNull()
    fireEvent.click(
      await screen.findByRole('tab', {
        name: 'Access',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Add principal',
      })
    )
    expect(
      (screen.getAllByLabelText('Principal name') as HTMLInputElement[]).map((input) => input.value)
    ).toContain('agent-3')
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
  }
})
test('adding files and code opens the native picker before creating a populated source', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [],
  }
  state.pickedPath = '/Users/you/Developer/example-repo'
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Add source',
      })
    )
    fireEvent.click(
      screen.getByRole('radio', {
        name: 'Files and code',
      })
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Choose folder',
      })
    )
    await waitFor(() => expect(state.pathPickerCalls).toEqual(['directory']))
    expect(await screen.findByText('/Users/you/Developer/example-repo')).toBeTruthy()
    expect(
      screen
        .getByRole('switch', {
          name: /Enable example-repo/,
        })
        .getAttribute('aria-checked')
    ).toBe('true')
    fireEvent.click(
      screen.getByRole('button', {
        name: /Advanced source settings/,
      })
    )
    expect((screen.getByLabelText('Source name') as HTMLInputElement).value).toBe('example-repo')
  } finally {
    state.settings = originalSettings
  }
})
test('connecting a provider collects its files before persisting and authorizing the source', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [],
  }
  state.applySettingsUpdate = true
  state.pickedPaths = [
    '/Users/you/Downloads/google-oauth-client.json',
    '/Users/you/.config/cortana/google-calendar-token.json',
  ]
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Add source',
      })
    )
    fireEvent.click(
      screen.getByRole('radio', {
        name: 'Google Calendar',
      })
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Connect Google Calendar',
      })
    )
    await waitFor(() => expect(state.pathPickerCalls).toEqual(['oauth-client', 'google-token']))
    await waitFor(() => expect(state.authorizationCalls).toEqual(['google-calendar']))
    expect(state.lastSettingsUpdate?.sources).toContainEqual(
      expect.objectContaining({
        name: 'google-calendar',
        kind: 'google-calendar',
        oauth_client_path: '/Users/you/Downloads/google-oauth-client.json',
        token_path: '/Users/you/.config/cortana/google-calendar-token.json',
      })
    )
    // The authorization call returns before its result is committed, so the
    // chooser closes and the job shows on the next flush.
    await waitFor(() =>
      expect(
        screen.queryByRole('dialog', {
          name: 'Choose a source type',
        })
      ).toBeNull()
    )
    expect(await screen.findByText('Authorization · running')).toBeTruthy()
  } finally {
    state.settings = originalSettings
    state.sourceJob = null
    state.applySettingsUpdate = false
  }
})
test('cancelling provider connection creates no source', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [],
  }
  state.pickedPaths = ['/Users/you/Downloads/google-oauth-client.json']
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Add source',
      })
    )
    fireEvent.click(
      screen.getByRole('radio', {
        name: 'Google Drive',
      })
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Connect Google Drive',
      })
    )
    await waitFor(() => expect(state.pathPickerCalls).toEqual(['oauth-client', 'google-token']))
    expect(state.saveSettingsCalls).toBe(0)
    expect(state.authorizationCalls).toEqual([])
    expect(state.settings.sources).toEqual([])
  } finally {
    state.settings = originalSettings
  }
})
test('workspace controls protect scopes assigned to sources', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [
      {
        ...workSource,
        project: 'work',
      },
    ],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          level: 1,
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Workspaces',
      })
    )
    fireEvent.click(
      (
        await screen.findAllByRole('button', {
          name: 'Advanced workspace details',
        })
      )[0]
    )
    expect(
      isActionDisabled(
        screen.getByRole('button', {
          name: 'Remove Work',
        }) as HTMLButtonElement
      )
    ).toBe(true)
    const workScope = (screen.getAllByLabelText(/Scope ID/) as HTMLInputElement[]).find(
      (input) => input.value === 'work'
    )
    expect(workScope?.disabled).toBe(true)
  } finally {
    state.settings = originalSettings
  }
})
test('source cards report authorization and validation state', async () => {
  const originalStatus = state.status
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [
      workSource,
      {
        ...workSource,
        name: 'personal-notes',
        project: 'personal',
        enabled: true,
      },
    ],
  }
  state.status = () =>
    Promise.resolve({
      ...demoStatus,
      ingestion: {
        ...demoStatus.ingestion,
        configured_sources: demoStatus.ingestion.configured_sources.map((summary) =>
          summary.name === 'personal-notes'
            ? {
                ...summary,
                authorization: {
                  method: 'none' as const,
                  setup_required: true,
                  authorized: false,
                },
                validation: {
                  source: summary.source,
                  project: summary.project,
                  kind: summary.kind,
                  status: 'failed' as const,
                  validated_at: '2026-09-25T05:12:00Z',
                  documents: null,
                  bytes: null,
                  max_documents: 2000,
                  max_bytes: 134217728,
                  max_seconds: 900,
                  error: 'Apple Notes automation timed out; open Notes and grant Automation access',
                  error_category: 'authorization' as const,
                },
              }
            : summary
        ),
      },
    })
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    fireEvent.click(
      await screen.findByRole('tab', {
        name: /Personal/,
      })
    )
    // The card names the access problem and its reason instead of leaving it to
    // surface later as a connector failure during a sync.
    await waitFor(() => expect(screen.getByText(/Needs re-authorization/)).toBeTruthy())
    expect(screen.getByText(/Automation access/)).toBeTruthy()
  } finally {
    state.status = originalStatus
    state.settings = originalSettings
  }
})
test('source actions stay visible while the settings form has unsaved changes', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [workSource],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    // Sources are grouped in workspace tabs; the fixture source lives under Work.
    fireEvent.click(
      await screen.findByRole('tab', {
        // The source workspace tab, not the Workspaces settings tab.
        name: /Work(?!spaces)/,
      })
    )
    const actions = ['Test connection', 'Initial sync']
    for (const label of actions) {
      expect(
        isActionDisabled(screen.getByRole('button', { name: label }) as HTMLButtonElement)
      ).toBe(false)
    }
    // Making the form dirty used to remove every per-source action, leaving an
    // empty row with no hint that anything was missing.
    fireEvent.click(await activeView().findByLabelText('Enable work-code'))
    await waitFor(() =>
      expect(
        isActionDisabled(screen.getByRole('button', { name: 'Save changes' }) as HTMLButtonElement)
      ).toBe(false)
    )
    // The action stays reachable: hidden-while-dirty was the bug. (The initial
    // sync action is intentionally tied to an enabled source, so only the
    // connection test is unconditional.)
    const connection = screen.queryByRole('button', {
      name: 'Test connection',
    }) as HTMLButtonElement | null
    expect(connection).not.toBeNull()
    expect(connection!.disabled).toBe(false)
  } finally {
    state.settings = originalSettings
  }
})
test('source settings opens the Sources section directly', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  fireEvent.click(screen.getByLabelText('Source settings'))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Settings',
      })
    ).toBeTruthy()
  )
  const sources = screen.getByRole('tab', {
    name: 'Sources',
  })
  expect(sources.getAttribute('aria-selected')).toBe('true')
})
test('Inbox and Index settings actions open their relevant settings sections', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Inbox',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Inbox',
      })
    ).toBeTruthy()
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Manage ingestion in settings',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Settings',
      })
    ).toBeTruthy()
  )
  expect(
    screen
      .getByRole('tab', {
        name: 'Sources',
      })
      .getAttribute('aria-selected')
  ).toBe('true')
  await openSidebarDestination('Index')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Index',
      })
    ).toBeTruthy()
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Open settings',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Settings',
      })
    ).toBeTruthy()
  )
  expect(
    screen
      .getByRole('tab', {
        // The Index page's settings action routes to the Sources section.
        name: 'Sources',
      })
      .getAttribute('aria-selected')
  ).toBe('true')
})
test('source settings use workspace tabs without repeating assigned workspace controls', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [
      workSource,
      {
        ...workSource,
        name: 'personal-notes',
        project: 'personal',
        enabled: false,
      },
    ],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    expect(await activeView().findByText('Files & code')).toBeTruthy()
    expect(screen.getByText('Enabled')).toBeTruthy()
    expect(screen.queryByLabelText('Workspace for work-code')).toBeNull()
    expect(screen.queryByText('Disabled')).toBeNull()
    const sourceIcon = screen.getByRole('img', {
      name: 'Files and code connector',
    })
    expect(sourceIcon).toBeTruthy()
    expect(sourceIcon.getAttribute('title')).toBeNull()
    fireEvent.click(
      screen.getByRole('tab', {
        name: /Personal/,
      })
    )
    expect(screen.getByText('Disabled')).toBeTruthy()
    expect(screen.queryByLabelText('Workspace for personal-notes')).toBeNull()
    expect(screen.queryByText('Enabled')).toBeNull()
    fireEvent.click(
      screen.getByRole('tab', {
        // The source workspace tab, not the Workspaces settings tab.
        name: /Work(?!spaces)/,
      })
    )
    const summary = screen.getByRole('button', {
      name: /Advanced source settings/,
    })
    expect(summary.getAttribute('aria-expanded')).toBe('false')
    fireEvent.click(summary)
    expect(summary.getAttribute('aria-expanded')).toBe('true')
    expect(screen.getByLabelText('Source label')).toBeTruthy()
    for (const label of ['Test connection', 'Initial sync']) {
      const action = screen.getByRole('button', {
        name: label,
      })
      expect(action.getAttribute('aria-label')).toBeTruthy()
    }
    const remove = screen.getByRole('button', {
      name: 'Remove work-code',
    })
    expect(remove.getAttribute('aria-label')).toBeTruthy()
    expect(remove.className).toContain('text-destructive')
  } finally {
    state.settings = originalSettings
  }
})
test('Apple Notes sources expose exact include and exclude folder filters', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [
      {
        ...workSource,
        name: 'work-notes',
        kind: 'apple-notes',
        folders: ['Nifty League'],
        exclude_folders: ['The Pink Binder'],
      },
    ],
  }
  try {
    render(() => <App />)
    await screen.findByRole('button', { name: 'Search and reflect' })
    await openSidebarDestination('Settings')
    await screen.findByRole('heading', {
      name: 'Settings',
    })
    fireEvent.click(
      await screen.findByRole('tab', {
        name: 'Sources',
      })
    )
    expect(
      await screen.findByRole('button', {
        name: 'Grant Apple Notes access',
      })
    ).toBeTruthy()
    fireEvent.click(await screen.findByText('Advanced source settings'))
    expect(
      (
        (await screen.findByRole('textbox', {
          name: 'Include Apple Notes folders',
        })) as HTMLTextAreaElement
      ).value
    ).toBe('Nifty League')
    expect(
      (
        (await screen.findByRole('textbox', {
          name: 'Exclude Apple Notes folders',
        })) as HTMLTextAreaElement
      ).value
    ).toBe('The Pink Binder')
  } finally {
    state.settings = originalSettings
  }
})
test('source settings quarantine legacy scopes and offer workspace assignment', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [
      {
        ...workSource,
        name: 'community-discord',
        kind: 'discord',
        project: 'community',
        enabled: false,
      },
    ],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    fireEvent.click(
      await screen.findByRole('tab', {
        name: /Needs assignment/,
      })
    )
    const assignmentNote = screen.getByText(/uses the legacy/)
    expect(assignmentNote.textContent).toContain('uses the legacy community scope')
    expect(assignmentNote.getAttribute('role')).toBe('note')
    expect(screen.getByRole('switch').getAttribute('aria-disabled')).toBe('true')
    expect(
      screen.queryByRole('button', {
        name: 'Test connection',
      })
    ).toBeNull()
    expect(
      screen.queryByRole('button', {
        name: 'Initial sync',
      })
    ).toBeNull()
    const workspace = await screen.findByRole('combobox', {
      name: /Workspace for community-discord/,
    })
    expect(workspace.textContent).toContain('Unassigned: community')
    expect((workspace as HTMLSelectElement).value).toBe('community')
    expect((workspace as HTMLSelectElement).selectedOptions[0]?.textContent).toBe(
      'Unassigned: community'
    )
  } finally {
    state.settings = originalSettings
  }
})
test('GitHub code sources expose an explicit workspace-scoped repository allowlist', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [
      {
        ...workSource,
        name: 'work-github',
        kind: 'github',
        repositories: ['adea-ai/cortana'],
        token_env: 'GITHUB_TOKEN',
      },
    ],
  }
  try {
    render(() => <App />)
    await screen.findByRole('button', { name: 'Search and reflect' })
    await openSidebarDestination('Settings')
    await screen.findByRole('heading', {
      name: 'Settings',
    })
    fireEvent.click(
      await screen.findByRole('tab', {
        name: 'Sources',
      })
    )
    fireEvent.click(await screen.findByText('Advanced source settings'))
    const repositories = await screen.findByRole('textbox', {
      name: 'GitHub repositories',
    })
    expect((repositories as HTMLTextAreaElement).value).toBe('adea-ai/cortana')
    expect(
      await screen.findByRole('button', {
        name: 'Setup',
      })
    ).toBeTruthy()
    expect(await screen.findByText(/only these are indexed/)).toBeTruthy()
  } finally {
    state.settings = originalSettings
  }
})
test('source tree toggles a saved connector without touching indexed data', async () => {
  const originalConfirm = window.confirm
  const originalSettings = state.settings
  window.confirm = () => true
  state.applySettingsUpdate = true
  state.settings = {
    ...desktopSettings,
    sources: [
      {
        ...workSource,
        enabled: false,
      },
    ],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    const toggle = await screen.findByRole('switch', {
      name: 'Enable work-code',
    })
    fireEvent.click(toggle)
    await waitFor(() => expect(state.saveSettingsCalls).toBe(1))
    expect(screen.getByText('Source setting saved for future ingestion.')).toBeTruthy()
    expect(state.lastSettingsUpdate?.sources).toEqual([
      expect.objectContaining({
        name: 'work-code',
        project: 'work',
        enabled: true,
      }),
    ])
    expect(state.lastSettingsUpdate?.secrets).toEqual([])
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
    state.applySettingsUpdate = false
    state.lastSettingsUpdate = null
  }
})
const workCodeToggle = () => screen.findByRole('switch', { name: 'Enable work-code' })

test('a source toggle refused because settings changed elsewhere works the next time', async () => {
  const originalConfirm = window.confirm
  const originalSettings = state.settings
  window.confirm = () => true
  state.applySettingsUpdate = true
  const added = { ...workSource, name: 'added-by-cli', source: 'added-by-cli' }
  state.settings = {
    ...desktopSettings,
    revision: 'first',
    sources: [{ ...workSource, enabled: false }],
  }
  try {
    render(() => <App />)
    await workCodeToggle()
    state.settings = {
      ...state.settings,
      revision: 'second',
      sources: [...state.settings.sources, added],
    }
    const reads = state.getDesktopSettingsCalls
    fireEvent.click(await workCodeToggle())
    await waitFor(() => expect(state.getDesktopSettingsCalls).toBe(reads + 1))
    expect((await screen.findAllByText(/Settings changed outside this window/)).length).not.toBe(0)
    await waitFor(async () =>
      expect((await workCodeToggle()).getAttribute('aria-disabled')).not.toBe('true')
    )
    fireEvent.click(await workCodeToggle())
    await screen.findByText('Source setting saved for future ingestion.')
    expect(state.lastSettingsUpdate?.sources.map(({ name, enabled }) => [name, enabled])).toEqual([
      ['work-code', true],
      ['added-by-cli', added.enabled],
    ])
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
    state.applySettingsUpdate = false
    state.lastSettingsUpdate = null
  }
})

test('a source toggle explains a saved change that the running server has not applied', async () => {
  const originalSettings = state.settings
  state.saveSettingsCalls = 0
  // The server still reports the source as it was before Settings changed it.
  state.settings = { ...desktopSettings, sources: [{ ...workSource, enabled: true }] }
  try {
    render(() => <App />)
    fireEvent.click(await workCodeToggle())
    expect(
      await screen.findByText(
        'work-code is already enabled in Settings. Restart the Cortana server to apply it.'
      )
    ).toBeTruthy()
    expect(state.saveSettingsCalls).toBe(0)
  } finally {
    state.settings = originalSettings
  }
})

test('source tree toggle waits for the shared dialog and cancelling saves nothing', async () => {
  const originalSettings = state.settings
  state.applySettingsUpdate = true
  state.saveSettingsCalls = 0
  state.settings = {
    ...desktopSettings,
    sources: [{ ...workSource, enabled: false }],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    fireEvent.click(await screen.findByRole('switch', { name: 'Enable work-code' }))
    const confirmation = await screen.findByRole('alertdialog')
    expect(within(confirmation).getByText(/Enable work-code in work\?/)).toBeTruthy()
    fireEvent.click(within(confirmation).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expect(state.saveSettingsCalls).toBe(0)
    fireEvent.click(screen.getByRole('switch', { name: 'Enable work-code' }))
    const second = await screen.findByRole('alertdialog')
    fireEvent.click(within(second).getByRole('button', { name: 'Continue' }))
    await waitFor(() => expect(state.saveSettingsCalls).toBe(1))
    expect(state.lastSettingsUpdate?.sources).toEqual([
      expect.objectContaining({ name: 'work-code', enabled: true }),
    ])
  } finally {
    state.settings = originalSettings
    state.applySettingsUpdate = false
    state.lastSettingsUpdate = null
  }
})
test('source saves keep website crawl and Drive permission fields the editor does not show', async () => {
  const originalSettings = state.settings
  state.applySettingsUpdate = true
  state.saveSettingsCalls = 0
  const website: SourceSettings = {
    ...workSource,
    name: 'docs',
    kind: 'website',
    root: null,
    enabled: false,
    urls: ['https://docs.example.test/sitemap.xml'],
    allowed_domains: ['.example.test'],
  }
  const drive: SourceSettings = { ...googleSource, project: 'work', permission_acl: true }
  state.settings = {
    ...desktopSettings,
    sources: [{ ...workSource, enabled: false }, website, drive],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    // Saving any source sends every source back, so the fields the editor
    // does not render must ride along unchanged.
    fireEvent.click(await screen.findByRole('switch', { name: 'Enable work-code' }))
    const confirmation = await screen.findByRole('alertdialog')
    fireEvent.click(within(confirmation).getByRole('button', { name: 'Continue' }))
    await waitFor(() => expect(state.saveSettingsCalls).toBe(1))
    expect(state.lastSettingsUpdate?.sources).toEqual([
      expect.objectContaining({ name: 'work-code', enabled: true }),
      expect.objectContaining({
        name: 'docs',
        enabled: false,
        urls: ['https://docs.example.test/sitemap.xml'],
        allowed_domains: ['.example.test'],
      }),
      expect.objectContaining({ name: 'personal-drive', permission_acl: true }),
    ])
  } finally {
    state.settings = originalSettings
    state.applySettingsUpdate = false
    state.lastSettingsUpdate = null
  }
})
test('source toggle does not save when Settings became dirty while the confirmation was open', async () => {
  const originalSettings = state.settings
  state.settings = { ...desktopSettings, sources: [{ ...workSource, enabled: false }] }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    fireEvent.click(await screen.findByRole('switch', { name: 'Enable work-code' }))
    await screen.findByRole('alertdialog')
    await editSettingsDraftBehindConfirmation()
    await continueConfirmation()
    expect(state.saveSettingsCalls).toBe(0)
    expect((await screen.findAllByLabelText('Display name'))[0]).toHaveProperty(
      'value',
      'Draft work'
    )
  } finally {
    state.settings = originalSettings
  }
})
test('source toggle does not save when the source reached the requested state during the confirmation', async () => {
  const originalSettings = state.settings
  state.settings = { ...desktopSettings, sources: [{ ...workSource, enabled: false }] }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    fireEvent.click(await screen.findByRole('switch', { name: 'Enable work-code' }))
    await screen.findByRole('alertdialog')
    await editSettingsDraftBehindConfirmation()
    await saveSettingsBehindConfirmation({ ...desktopSettings, sources: [workSource] })
    await continueConfirmation()
    // Only the Settings save happened; the toggle did not write a second time.
    expect(state.saveSettingsCalls).toBe(1)
  } finally {
    state.settings = originalSettings
  }
})
test('source toggle does not save a source that was removed during the confirmation', async () => {
  const originalSettings = state.settings
  state.settings = { ...desktopSettings, sources: [{ ...workSource, enabled: false }] }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    fireEvent.click(await screen.findByRole('switch', { name: 'Enable work-code' }))
    await screen.findByRole('alertdialog')
    await editSettingsDraftBehindConfirmation()
    await saveSettingsBehindConfirmation({ ...desktopSettings, sources: [] })
    await continueConfirmation()
    expect(state.saveSettingsCalls).toBe(1)
    expect(state.lastSettingsUpdate?.sources).toEqual([
      expect.objectContaining({ name: 'work-code', enabled: false }),
    ])
  } finally {
    state.settings = originalSettings
  }
})
test('source toggle does not enable a different connector that took over the label during the confirmation', async () => {
  const originalSettings = state.settings
  state.settings = { ...desktopSettings, sources: [{ ...workSource, enabled: false }] }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    fireEvent.click(await screen.findByRole('switch', { name: 'Enable work-code' }))
    await screen.findByRole('alertdialog')
    await editSettingsDraftBehindConfirmation()
    // A reload leaves a different connector answering to the confirmed label:
    // another name whose canonical source label is work-code.
    await saveSettingsBehindConfirmation({
      ...desktopSettings,
      sources: [
        {
          ...workSource,
          name: 'work-drive',
          root: '/Users/you/drive',
          source: 'work-code',
          enabled: false,
        },
      ],
    })
    await continueConfirmation()
    // Only the Settings save happened; the replacement stayed disabled.
    expect(state.saveSettingsCalls).toBe(1)
    fireEvent.click(await screen.findByRole('button', { name: 'Knowledge', hidden: true }))
    expect(
      await screen.findByText(/work-code in work changed while waiting for confirmation/)
    ).toBeTruthy()
  } finally {
    state.settings = originalSettings
    state.lastSettingsUpdate = null
  }
})
test('source toggle does not enable a connector of a different kind under the same name', async () => {
  const originalSettings = state.settings
  state.settings = { ...desktopSettings, sources: [{ ...workSource, enabled: false }] }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    fireEvent.click(await screen.findByRole('switch', { name: 'Enable work-code' }))
    await screen.findByRole('alertdialog')
    await editSettingsDraftBehindConfirmation()
    await saveSettingsBehindConfirmation({
      ...desktopSettings,
      sources: [{ ...workSource, kind: 'google-drive', enabled: false }],
    })
    await continueConfirmation()
    expect(state.saveSettingsCalls).toBe(1)
    fireEvent.click(await screen.findByRole('button', { name: 'Knowledge', hidden: true }))
    expect(
      await screen.findByText(/work-code in work changed while waiting for confirmation/)
    ).toBeTruthy()
  } finally {
    state.settings = originalSettings
    state.lastSettingsUpdate = null
  }
})
test('source toggle saves against the settings current after the confirmation', async () => {
  const originalSettings = state.settings
  state.settings = { ...desktopSettings, sources: [{ ...workSource, enabled: false }] }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    fireEvent.click(await screen.findByRole('switch', { name: 'Enable work-code' }))
    await screen.findByRole('alertdialog')
    await editSettingsDraftBehindConfirmation()
    // A reload replaces the saved source with a newer copy of itself (a changed
    // document cap) while the question is open. Continue must enable the source
    // in that newer configuration instead of matching the object it saw before.
    await saveSettingsBehindConfirmation({
      ...desktopSettings,
      sources: [{ ...workSource, enabled: false, max_documents: 7 }],
    })
    await continueConfirmation()
    await waitFor(() => expect(state.saveSettingsCalls).toBe(2))
    expect(state.lastSettingsUpdate?.sources).toEqual([
      expect.objectContaining({ name: 'work-code', enabled: true, max_documents: 7 }),
    ])
  } finally {
    state.settings = originalSettings
    state.lastSettingsUpdate = null
  }
})
test('settings refuses duplicate canonical source labels in one workspace', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [
      {
        ...workSource,
        source: null,
      },
      {
        ...workSource,
        name: 'work-drive',
        root: '/Users/you/drive',
        source: 'work-code',
      },
    ],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Workspaces',
      })
    )
    fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
      target: {
        value: 'Draft workspace',
      },
    })
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Save changes',
      })
    )
    await waitFor(() =>
      expect(screen.getByText(/Source identifier `work-code` is duplicated/)).toBeTruthy()
    )
    expect(state.saveSettingsCalls).toBe(0)
  } finally {
    state.settings = originalSettings
  }
})
test('settings refuses padded or control-character source labels before save', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [
      {
        ...workSource,
        source: ' work-code ',
      },
    ],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Workspaces',
      })
    )
    fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
      target: {
        value: 'Draft workspace',
      },
    })
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Save changes',
      })
    )
    await waitFor(() =>
      expect(screen.getByText(/Source label for `work-code` must not be empty/)).toBeTruthy()
    )
    expect(state.saveSettingsCalls).toBe(0)
  } finally {
    state.settings = originalSettings
  }
})
test('source tree actions resolve a configured source by its canonical label', async () => {
  const originalConfirm = window.confirm
  const originalSettings = state.settings
  const originalConfiguredSources = demoStatus.ingestion.configured_sources
  const originalIndexedSources = demoStatus.sources
  window.confirm = () => true
  state.applySettingsUpdate = true
  const labeledSource = {
    ...workSource,
    source: 'code-label',
    enabled: false,
  }
  state.settings = {
    ...desktopSettings,
    sources: [labeledSource],
  }
  demoStatus.ingestion = {
    ...demoStatus.ingestion,
    configured_sources: demoStatus.ingestion.configured_sources.map((item) =>
      item.name === 'work-code'
        ? {
            ...item,
            source: 'code-label',
            enabled: false,
          }
        : item
    ),
  }
  demoStatus.sources = demoStatus.sources.map((item) =>
    item.source === 'work-code'
      ? {
          ...item,
          source: 'code-label',
        }
      : item
  )
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    const toggle = await screen.findByRole('switch', {
      name: 'Enable work-code',
    })
    fireEvent.click(toggle)
    await waitFor(() => expect(state.saveSettingsCalls).toBe(1))
    expect(screen.getByText('Source setting saved for future ingestion.')).toBeTruthy()
    expect(state.lastSettingsUpdate?.sources).toEqual([
      expect.objectContaining({
        name: 'work-code',
        source: 'code-label',
        enabled: true,
      }),
    ])
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
    state.applySettingsUpdate = false
    state.lastSettingsUpdate = null
    demoStatus.ingestion = {
      ...demoStatus.ingestion,
      configured_sources: originalConfiguredSources,
    }
    demoStatus.sources = originalIndexedSources
  }
})
test('Google source settings expose env-backed token credentials', async () => {
  state.settings = {
    ...desktopSettings,
    sources: [googleSource],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          level: 1,
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: /Advanced source settings/,
      })
    )
    await waitFor(() =>
      expect(screen.getByText('Google token path environment variable')).toBeTruthy()
    )
    expect(screen.getByLabelText('Source label')).toBeTruthy()
    expect(screen.getByText('Google token path value')).toBeTruthy()
  } finally {
    state.settings = desktopSettings
  }
})
test('Google source authorization action starts a tracked browser job', async () => {
  const originalSettings = state.settings
  const originalConfirm = window.confirm
  state.settings = {
    ...desktopSettings,
    sources: [googleSource],
  }
  state.authorizationCalls = []
  window.confirm = () => true
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: 'Authorize',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Authorize',
      })
    )
    await waitFor(() => expect(state.authorizationCalls).toEqual(['personal-drive']))
    expect(screen.getByText('Authorization · running')).toBeTruthy()
    expect(screen.getByText(/Waiting for Google authorization/)).toBeTruthy()
  } finally {
    state.settings = originalSettings
    state.sourceJob = null
    state.authorizationCalls = []
    window.confirm = originalConfirm
  }
})
test('source tree Google authorization asks in the shared dialog and cancelling starts nothing', async () => {
  const originalSettings = state.settings
  const originalStatus = state.status
  state.settings = { ...desktopSettings, sources: [workSource] }
  state.status = () =>
    Promise.resolve({
      ...demoStatus,
      ingestion: {
        ...demoStatus.ingestion,
        configured_sources: demoStatus.ingestion.configured_sources.map((summary) =>
          summary.name === 'work-code'
            ? Object.assign({}, summary, {
                authorization: {
                  method: 'google_oauth' as const,
                  setup_required: false,
                  authorized: false,
                },
              })
            : summary
        ),
      },
    })
  state.authorizationCalls = []
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    fireEvent.click(await screen.findByRole('button', { name: 'Authorize work-code' }))
    const confirmation = await screen.findByRole('alertdialog')
    expect(within(confirmation).getByText(/Authorize work-code in work with Google\?/)).toBeTruthy()
    fireEvent.click(within(confirmation).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expect(state.authorizationCalls).toEqual([])
    fireEvent.click(screen.getByRole('button', { name: 'Authorize work-code' }))
    const second = await screen.findByRole('alertdialog')
    fireEvent.click(within(second).getByRole('button', { name: 'Continue' }))
    await waitFor(() => expect(state.authorizationCalls).toEqual(['work-code']))
  } finally {
    state.settings = originalSettings
    state.status = originalStatus
    state.sourceJob = null
    state.authorizationCalls = []
  }
})
test.each([
  ['github', 'GitHub', 'Opens your browser', 'your browser'],
  ['discord', 'Discord', 'Asks for approval in Discord Desktop', 'Discord Desktop'],
] as const)(
  'source tree authorization names the provider of a %s source',
  async (kind, provider, how, where) => {
    const originalSettings = state.settings
    const originalStatus = state.status
    state.settings = { ...desktopSettings, sources: [{ ...workSource, kind }] }
    state.status = () =>
      Promise.resolve({
        ...demoStatus,
        ingestion: {
          ...demoStatus.ingestion,
          configured_sources: demoStatus.ingestion.configured_sources.map((summary) =>
            summary.name === 'work-code'
              ? Object.assign({}, summary, {
                  kind,
                  authorization: {
                    method:
                      kind === 'github' ? ('github_oauth' as const) : ('discord_rpc' as const),
                    setup_required: false,
                    authorized: false,
                  },
                })
              : summary
          ),
        },
      })
    state.authorizationCalls = []
    try {
      render(() => <App />)
      fireEvent.click(await screen.findByRole('button', { name: 'Authorize work-code' }))
      const confirmation = await screen.findByRole('alertdialog')
      expect(
        within(confirmation).getByText(
          `Authorize work-code in work with ${provider}? ${how}; the token is saved.`
        )
      ).toBeTruthy()
      fireEvent.click(within(confirmation).getByRole('button', { name: 'Continue' }))
      await waitFor(() => expect(state.authorizationCalls).toEqual(['work-code']))
      expect(await screen.findByText(`${provider} authorization opened in ${where}.`)).toBeTruthy()
    } finally {
      state.settings = originalSettings
      state.status = originalStatus
      state.sourceJob = null
      state.authorizationCalls = []
    }
  }
)
const tooltipElapsed = () => /1m \d+s/.exec(screen.queryByRole('tooltip')?.textContent ?? '')?.[0]
test('the system status keeps counting the time of a running source job', async () => {
  state.recoveredSourceJobs = [
    {
      id: 'job-elapsed',
      operation: 'validation',
      source: 'work-code',
      kind: 'filesystem',
      project: 'work',
      acl: ['work'],
      status: 'running',
      summary: '',
      log: '',
      started_at_unix_seconds: Math.floor(Date.now() / 1000) - 100,
      completed_at_unix_seconds: null,
      exit_code: null,
      retryable: false,
      writes_indexed_data: false,
      budget: null,
    },
  ]
  state.sourceJob = state.recoveredSourceJobs[0]
  try {
    render(() => <App />)
    const button = await findSystemAction({ name: 'Open active source jobs' })
    await userEvent.setup().hover(button)
    await waitFor(() => expect(tooltipElapsed()).toBeTruthy())
    const first = tooltipElapsed()
    await waitFor(() => expect(tooltipElapsed()).not.toBe(first), { timeout: 2500 })
  } finally {
    state.sourceJob = null
  }
})
async function renderGoogleSourceNeedingAuthorization() {
  state.settings = { ...desktopSettings, sources: [workSource] }
  state.status = () =>
    Promise.resolve({
      ...demoStatus,
      ingestion: {
        ...demoStatus.ingestion,
        configured_sources: demoStatus.ingestion.configured_sources.map((summary) =>
          summary.name === 'work-code'
            ? Object.assign({}, summary, {
                authorization: {
                  method: 'google_oauth' as const,
                  setup_required: false,
                  authorized: false,
                },
              })
            : summary
        ),
      },
    })
  state.authorizationCalls = []
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  fireEvent.click(await screen.findByRole('button', { name: 'Authorize work-code' }))
  await screen.findByRole('alertdialog')
}
test('Google authorization does not start when Settings became dirty while the confirmation was open', async () => {
  const originalSettings = state.settings
  const originalStatus = state.status
  try {
    await renderGoogleSourceNeedingAuthorization()
    await editSettingsDraftBehindConfirmation()
    await continueConfirmation()
    expect(state.authorizationCalls).toEqual([])
  } finally {
    state.settings = originalSettings
    state.status = originalStatus
    state.sourceJob = null
    state.authorizationCalls = []
  }
})
test('Google authorization does not start for a source removed during the confirmation', async () => {
  const originalSettings = state.settings
  const originalStatus = state.status
  try {
    await renderGoogleSourceNeedingAuthorization()
    await editSettingsDraftBehindConfirmation()
    await saveSettingsBehindConfirmation({ ...desktopSettings, sources: [] })
    await continueConfirmation()
    expect(state.authorizationCalls).toEqual([])
  } finally {
    state.settings = originalSettings
    state.status = originalStatus
    state.sourceJob = null
    state.authorizationCalls = []
  }
})
test('Google authorization does not start for a source whose kind changed during the confirmation', async () => {
  const originalSettings = state.settings
  const originalStatus = state.status
  try {
    await renderGoogleSourceNeedingAuthorization()
    await editSettingsDraftBehindConfirmation()
    await saveSettingsBehindConfirmation({
      ...desktopSettings,
      sources: [{ ...workSource, kind: 'google-drive' }],
    })
    await continueConfirmation()
    expect(state.authorizationCalls).toEqual([])
  } finally {
    state.settings = originalSettings
    state.status = originalStatus
    state.sourceJob = null
    state.authorizationCalls = []
  }
})
test('Google authorization accepts a token path supplied through the configured environment variable', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [googleEnvOnlySource],
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    const authorize = await screen.findByRole('button', {
      name: 'Authorize',
    })
    expect(isActionDisabled(authorize)).toBe(false)
  } finally {
    state.settings = originalSettings
  }
})
test('source limits keep blank as null and report only accepted numbers', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [{ ...workSource, max_bytes: 4096 }],
  }
  try {
    render(() => <App />)
    await findSystemAction({
      name: updatesButtonName,
    })
    await openSidebarDestination('Settings')
    await screen.findByRole('heading', {
      level: 1,
      name: 'Settings',
    })
    fireEvent.click(
      await screen.findByRole('tab', {
        name: 'Sources',
      })
    )
    await screen.findByText(/1 enabled · 1 configured/)
    fireEvent.click(
      await screen.findByRole('button', {
        name: /Advanced source settings/,
      })
    )
    const documents = (await screen.findByLabelText('Document limit')) as HTMLInputElement
    const bytes = screen.getByLabelText('Content limit (bytes)') as HTMLInputElement
    const characters = screen.getByLabelText('Content limit (characters)') as HTMLInputElement
    const seconds = screen.getByLabelText('Duration limit (seconds)') as HTMLInputElement
    // A null limit shows a blank field; a set one shows its number.
    expect([documents.value, bytes.value, characters.value, seconds.value]).toEqual([
      '',
      '4096',
      '',
      '',
    ])

    fireEvent.input(documents, { target: { value: '25' } })
    fireEvent.input(seconds, { target: { value: '3600' } })
    // Out of range: not reported, and restored to the last accepted value on blur.
    fireEvent.input(characters, { target: { value: '0' } })
    fireEvent.blur(characters)
    expect(characters.value).toBe('')
    // Clearing a set limit reports null, not 0 or NaN.
    fireEvent.input(bytes, { target: { value: '' } })

    fireEvent.click(
      screen.getByRole('button', {
        name: 'Save changes',
      })
    )
    await waitFor(() => expect(state.lastSettingsUpdate).not.toBeNull())
    expect(state.lastSettingsUpdate?.sources).toEqual([
      expect.objectContaining({
        name: 'work-code',
        max_documents: 25,
        max_bytes: null,
        max_content_chars: null,
        max_duration_seconds: 3600,
      }),
    ])
  } finally {
    state.settings = originalSettings
    state.lastSettingsUpdate = null
  }
})
function sourceLimitInputs() {
  return [
    'Document limit',
    'Content limit (bytes)',
    'Content limit (characters)',
    'Duration limit (seconds)',
  ].map((name) => screen.getByLabelText(name) as HTMLInputElement)
}

async function openAdvancedSourceLimits() {
  render(() => <App />)
  await findSystemAction({
    name: updatesButtonName,
  })
  await openSidebarDestination('Settings')
  await screen.findByRole('heading', {
    level: 1,
    name: 'Settings',
  })
  fireEvent.click(
    await screen.findByRole('tab', {
      name: 'Sources',
    })
  )
  await screen.findByText(/1 enabled · 1 configured/)
  fireEvent.click(
    await screen.findByRole('button', {
      name: /Advanced source settings/,
    })
  )
  return (await screen.findByLabelText('Document limit')) as HTMLInputElement
}
test('source limits reject fractional, over-range and incomplete drafts and keep the saved value', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [{ ...workSource, max_documents: 7 }],
  }
  try {
    const documents = await openAdvancedSourceLimits()
    expect(documents.value).toBe('7')

    // A fractional draft is rejected with its own message, as a range change is.
    fireEvent.input(documents, { target: { value: '2.5' } })
    expect(await screen.findByText('Document limit must be a whole number.')).toBeTruthy()
    fireEvent.blur(documents)
    expect(documents.value).toBe('7')
    expect(screen.queryByText('Document limit must be a whole number.')).toBeNull()

    // The upper bound is inclusive: 1,000,000 is accepted, 1,000,001 is not.
    fireEvent.input(documents, { target: { value: '1000001' } })
    expect(await screen.findByText('Document limit must be between 1 and 1000000.')).toBeTruthy()
    fireEvent.blur(documents)
    expect(documents.value).toBe('7')
    fireEvent.input(documents, { target: { value: '1000000' } })
    expect(screen.queryByText('Document limit must be between 1 and 1000000.')).toBeNull()
    fireEvent.input(documents, { target: { value: '7' } })

    // Incomplete numeric text ("1e", "-") reads as '' but is not blank: it must
    // not clear the limit. happy-dom has no number-input parsing, so report the
    // browser's `validity.badInput` the way Chromium does for such text.
    Object.defineProperty(documents, 'validity', {
      configurable: true,
      value: { badInput: true },
    })
    fireEvent.input(documents, { target: { value: '' } })
    expect(await screen.findByText('Document limit must be a valid number.')).toBeTruthy()
    fireEvent.blur(documents)
    expect(documents.value).toBe('7')
    delete (documents as unknown as { validity?: unknown }).validity

    fireEvent.click(
      screen.getByRole('button', {
        name: 'Save changes',
      })
    )
    await waitFor(() => expect(state.lastSettingsUpdate).not.toBeNull())
    expect(state.lastSettingsUpdate?.sources).toEqual([
      expect.objectContaining({ name: 'work-code', max_documents: 7 }),
    ])
  } finally {
    state.settings = originalSettings
    state.lastSettingsUpdate = null
  }
})
test('a failed source cancellation returns the operation to running so it can be retried', async () => {
  const originalSettings = state.settings
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.settings = { ...desktopSettings, sources: [{ ...workSource, max_documents: 7 }] }
  state.sourceCancelError = new Error('Cancellation unavailable')
  try {
    await openAdvancedSourceLimits()
    fireEvent.click(await screen.findByRole('button', { name: 'Test connection' }))
    const running = await screen.findByText(/Connection check · running/)
    const card = running.closest('.source-validation-job') as HTMLElement
    const cancel = within(card).getByRole('button', { name: 'Cancel' })
    fireEvent.click(cancel)
    expect(await activeView().findByText('Cancellation unavailable')).toBeTruthy()
    await waitFor(() => expect(isActionDisabled(cancel)).toBe(false))
    expect(screen.getByText(/Connection check · running/)).toBeTruthy()
    state.sourceCancelError = null
    fireEvent.click(cancel)
    await waitFor(() => expect(state.sourceJob?.status).toBe('cancelling'))
  } finally {
    state.settings = originalSettings
    window.confirm = originalConfirm
    state.sourceJob = null
    state.sourceCancelError = null
  }
})

test('a failed cancellation in the Inbox keeps the source job retryable', async () => {
  const originalSettings = state.settings
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.settings = { ...desktopSettings, sources: [workSource] }
  state.sourceCancelError = new Error('Cancellation unavailable')
  try {
    await openAdvancedSourceLimits()
    fireEvent.click(await screen.findByRole('button', { name: 'Test connection' }))
    await screen.findByText('Connection check · running')
    fireEvent.click(await screen.findByRole('button', { name: 'Knowledge' }))
    await screen.findByRole('button', { name: 'Search and reflect' })
    openSystemStatus()
    fireEvent.click(await findSystemAction({ name: 'Open active source jobs' }))
    await screen.findByRole('heading', { name: 'Inbox' })
    const cancel = await screen.findByRole('button', {
      name: 'Cancel work work-code connection-check',
    })
    fireEvent.click(cancel)
    expect(await activeView().findByText('Cancellation unavailable')).toBeTruthy()
    await waitFor(() => expect(isActionDisabled(cancel)).toBe(false))
    state.sourceCancelError = null
    fireEvent.click(cancel)
    await waitFor(() => expect(state.sourceJob?.status).toBe('cancelling'))
  } finally {
    state.settings = originalSettings
    state.sourceJob = null
    state.sourceCancelError = null
    window.confirm = originalConfirm
  }
})

test('source limits lock while a source job runs and unlock when it finishes', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [{ ...workSource, max_documents: 7 }],
  }
  try {
    const documents = await openAdvancedSourceLimits()
    const limits = sourceLimitInputs
    expect(limits().map((input) => input.disabled)).toEqual([false, false, false, false])

    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Test connection',
      })
    )
    await waitFor(() => expect(state.sourceJob?.status).toBe('running'))
    await waitFor(() =>
      expect(limits().map((input) => input.disabled)).toEqual([true, true, true, true])
    )
    // Locked fields keep their value.
    expect(documents.value).toBe('7')

    state.sourceJob = {
      ...state.sourceJob!,
      status: 'succeeded',
      summary: 'Validation succeeded.',
      completed_at_unix_seconds: state.sourceJob!.started_at_unix_seconds + 1,
      exit_code: 0,
    }
    await waitFor(
      () => expect(limits().map((input) => input.disabled)).toEqual([false, false, false, false]),
      { timeout: 6_000 }
    )
    expect(documents.value).toBe('7')
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
    state.sourceJob = null
  }
})
test('navigation keys in the source limit fields stay with the field', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [{ ...workSource, max_documents: 7 }],
  }
  try {
    await openAdvancedSourceLimits()
    for (const input of sourceLimitInputs()) {
      for (const key of ['ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown']) {
        // fireEvent returns false when the event was cancelled, which would stop the field stepping.
        expect(fireEvent.keyDown(input, { key }), `${input.id} ${key}`).toBe(true)
      }
    }
    // The field guard leaves the accordion's own trigger alone. The ui-sdk
    // accordion (Solid 2) does not claim arrow keys on its trigger, so the
    // key goes through uncancelled there as well.
    const trigger = screen.getByRole('button', { name: /Advanced source settings/ })
    expect(fireEvent.keyDown(trigger, { key: 'ArrowDown' })).toBe(true)
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
  }
})
test('running source jobs stay visible in the shell after leaving the settings view', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  try {
    state.settings = {
      ...desktopSettings,
      sources: [workSource],
    }
    render(() => <App />)
    await findSystemAction({
      name: updatesButtonName,
    })

    // No jobs have started yet, so no shell indicator is shown.
    expect(screen.queryByText(/active source job/)).toBeNull()

    // Start a bounded validation from the settings sources section.
    await openSidebarDestination('Settings')
    await screen.findByRole('heading', {
      level: 1,
      name: 'Settings',
    })
    fireEvent.click(
      await screen.findByRole('tab', {
        name: 'Sources',
      })
    )
    await screen.findByText(/1 enabled · 1 configured/)
    fireEvent.click(
      await screen.findByRole('button', {
        name: /Advanced source settings/,
      })
    )
    expect(await screen.findByText('Content limit (characters)')).toBeTruthy()
    expect(await screen.findByText('Duration limit (seconds)')).toBeTruthy()
    expect(await screen.findByText('Document labels')).toBeTruthy()
    expect(await screen.findByText('Document ACL labels')).toBeTruthy()
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Test connection',
      })
    )
    const validationJob = (await screen.findByText('Connection check · running')).closest(
      '.source-validation-job'
    )
    expect(validationJob?.querySelector('[role=img][aria-label="In progress"]')).toBeTruthy()

    // Leaving the settings view must not hide the running job: the status
    // bar indicator and the read-only source-panel strip keep it visible.
    // The indicators live in the System status popover, which dismisses on
    // the navigation click, so reopen it before reading its contents.
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Knowledge',
      })
    )
    await screen.findByRole('button', { name: 'Search and reflect' })
    openSystemStatus()
    expect(await screen.findByText('1 active source job')).toBeTruthy()
    const activeJobs = await findSystemAction({
      name: 'Open active source jobs',
    })
    expect(activeJobs).toBeTruthy()
    expect(activeJobs.getAttribute('aria-label')).toBeTruthy()
    fireEvent.click(activeJobs)
    await screen.findByRole('heading', {
      name: 'Inbox',
    })
    expect(
      await screen.findByRole('heading', {
        name: 'Active source jobs',
      })
    ).toBeTruthy()
    const cancel = await screen.findByRole('button', {
      name: 'Cancel work work-code connection-check',
    })
    fireEvent.click(cancel)
    await waitFor(() => expect(isActionDisabled(cancel as HTMLButtonElement)).toBe(true))
  } finally {
    window.confirm = originalConfirm
    state.settings = desktopSettings
    state.sourceJob = null
    state.installerJob = null
  }
})
test('completed source jobs refresh source health without waiting for the status interval', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.settings = {
    ...desktopSettings,
    sources: [workSource],
  }
  state.sourceJob = null
  state.statusCalls = 0
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    const initialStatusCalls = state.statusCalls
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Sources',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: 'Test connection',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Test connection',
      })
    )
    await waitFor(() => expect(state.sourceJob?.status).toBe('running'))
    state.sourceJob = {
      ...state.sourceJob!,
      status: 'succeeded',
      summary: 'Validation succeeded.',
      completed_at_unix_seconds: state.sourceJob!.started_at_unix_seconds + 1,
      exit_code: 0,
    }
    await waitFor(() => expect(state.statusCalls).toBeGreaterThan(initialStatusCalls), {
      timeout: 3_000,
    })
  } finally {
    window.confirm = originalConfirm
    state.settings = desktopSettings
    state.sourceJob = null
  }
})
const removeWorkDocuments = () =>
  screen.findByRole('button', { name: 'Remove the documents of work-code' })
test('an emptied source keeps its documents until their removal is confirmed', async () => {
  const originalConfirm = window.confirm
  const originalSettings = state.settings
  const originalStatus = state.status
  const questions: string[] = []
  let answer = false
  window.confirm = (question) => {
    questions.push(String(question))
    return answer
  }
  state.settings = { ...desktopSettings, sources: [workSource] }
  const status = structuredClone(demoStatus)
  status.ingestion.configured_sources.find((item) => item.name === 'work-code')!.enabled = true
  status.sync_runs.push({
    ...status.sync_runs[0],
    source: 'work-code',
    project: 'work',
    documents: 0,
    deleted: 0,
    emptied_since: '2026-07-29T14:38:00Z',
  })
  state.status = () => Promise.resolve(status)
  try {
    render(() => <App />)
    fireEvent.click(await removeWorkDocuments())
    await waitFor(() => expect(questions).toHaveLength(1))
    expect(questions[0]).toBe(
      'Remove the documents of work-code in work? Cortana checks the source again first and removes them only if it is still empty.'
    )
    expect(state.emptiedRemovalCalls).toEqual([])

    answer = true
    fireEvent.click(await removeWorkDocuments())
    await waitFor(() => expect(state.emptiedRemovalCalls).toEqual(['work-code']))
    // The running job blocks a second removal.
    await waitFor(async () => expect(isActionDisabled(await removeWorkDocuments())).toBe(true))

    // Settings shows the same mark on the source.
    await openSidebarDestination('Settings')
    fireEvent.click(await screen.findByRole('tab', { name: 'Sources' }))
    await waitFor(() =>
      expect(document.querySelector('.source-settings-list')?.textContent).toContain(
        'Found no documents; kept the indexed ones'
      )
    )
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
    state.status = originalStatus
    state.sourceJob = null
  }
})
