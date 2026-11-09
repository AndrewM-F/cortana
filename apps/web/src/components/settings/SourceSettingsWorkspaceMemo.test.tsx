import { afterEach, expect, test } from 'bun:test'
import { cleanup, render, screen, waitFor } from 'solid-testing-library'
import { createSignal } from 'solid-js'
import { desktopSettings } from '../../test/fixtures'
import type { DesktopSettings, SourceSettings } from '../../types'
import { SettingsConfirmProvider } from './SettingsConfirm'
import { SourcesSection } from './SourceSettingsWorkflow'

afterEach(cleanup)

const workspaceIds = ['memo-workspace-a', 'memo-workspace-b'] as const

function source(name: string, project: string): SourceSettings {
  return {
    name,
    kind: 'filesystem',
    enabled: true,
    project,
    root: '/tmp/source-settings-memo',
    source: null,
    channels: [],
    repositories: [],
    servers: [],
    teams: [],
    team_names: [],
    communities: [],
    community_names: [],
    token_env: null,
    token_path: null,
    oauth_client_path: null,
    query: null,
    labels: [],
    max_content_chars: null,
    max_documents: null,
    max_bytes: null,
    max_duration_seconds: null,
    exclude: [],
    acl: [],
    editable: true,
  }
}

function settingsWithSources(sources: SourceSettings[]): DesktopSettings {
  return {
    ...desktopSettings,
    workspaces: workspaceIds.map((id, index) => ({
      id,
      name: `Memo workspace ${index + 1}`,
      account_label: null,
      color: index === 0 ? '#5A9BD5' : '#E8A83B',
    })),
    sources,
  }
}

test('source workspace IDs stay current while source drafts change', async () => {
  const initialSettings = settingsWithSources([
    source('memo-source-a', 'legacy-a'),
    source('memo-source-b', 'legacy-b'),
    source('memo-source-assigned', workspaceIds[0]),
  ])
  const [settings, setSettings] = createSignal(initialSettings, { equals: false })
  const nativeSet = globalThis.Set
  let workspaceSetBuilds = 0

  class CountingSet<T> extends nativeSet<T> {
    constructor(values?: Iterable<T> | null) {
      super(values)
      if (this.has(workspaceIds[0] as T) && this.has(workspaceIds[1] as T)) {
        workspaceSetBuilds += 1
      }
    }
  }

  Object.defineProperty(globalThis, 'Set', {
    configurable: true,
    writable: true,
    value: CountingSet,
  })

  try {
    render(() => (
      <SettingsConfirmProvider>
        <SourcesSection
          settings={settings()}
          update={(change) => setSettings((current) => change(current))}
          canValidate
          secretValues={{}}
          onSecret={() => undefined}
          clearedSecrets={new Set()}
          onClearSecret={() => undefined}
          sourceJobs={[]}
        />
      </SettingsConfirmProvider>
    ))

    expect(screen.getByRole('tab', { name: /Needs assignment/ })).toBeTruthy()
    workspaceSetBuilds = 0

    setSettings((current) => ({
      ...current,
      sources: [
        ...current.sources,
        source('memo-source-c', 'legacy-c'),
        source('memo-source-d', 'legacy-d'),
      ],
    }))
    await waitFor(() => {
      expect(screen.getAllByRole('combobox', { name: /Workspace for memo-source-/ })).toHaveLength(
        4
      )
    })
    expect(screen.getByRole('tab', { name: /Needs assignment.*4/ })).toBeTruthy()
    expect(workspaceSetBuilds).toBe(0)

    workspaceSetBuilds = 0
    setSettings((current) => {
      current.sources.push(source('memo-source-e', 'legacy-e'))
      return current
    })
    await waitFor(() => {
      expect(screen.getAllByRole('combobox', { name: /Workspace for memo-source-/ })).toHaveLength(
        5
      )
    })
    expect(screen.getByRole('tab', { name: /Needs assignment.*5/ })).toBeTruthy()
    expect(workspaceSetBuilds).toBe(0)

    workspaceSetBuilds = 0
    setSettings((current) => ({
      ...current,
      workspaces: [
        ...current.workspaces,
        {
          id: 'legacy-a',
          name: 'Legacy A',
          account_label: null,
          color: '#777777',
        },
      ],
    }))
    await waitFor(() => {
      expect(screen.getAllByRole('combobox', { name: /Workspace for memo-source-/ })).toHaveLength(
        4
      )
    })
    expect(screen.getByRole('tab', { name: /Needs assignment.*4/ })).toBeTruthy()
    expect(screen.queryByRole('combobox', { name: 'Workspace for memo-source-a' })).toBeNull()
    expect(workspaceSetBuilds).toBe(1)

    workspaceSetBuilds = 0
    setSettings((current) => {
      current.workspaces.push({
        id: 'legacy-b',
        name: 'Legacy B',
        account_label: null,
        color: '#888888',
      })
      return current
    })
    await waitFor(() => {
      expect(screen.getAllByRole('combobox', { name: /Workspace for memo-source-/ })).toHaveLength(
        3
      )
    })
    expect(screen.getByRole('tab', { name: /Needs assignment.*3/ })).toBeTruthy()
    expect(screen.queryByRole('combobox', { name: 'Workspace for memo-source-b' })).toBeNull()
    expect(workspaceSetBuilds).toBe(1)
  } finally {
    Object.defineProperty(globalThis, 'Set', {
      configurable: true,
      writable: true,
      value: nativeSet,
    })
  }
})
