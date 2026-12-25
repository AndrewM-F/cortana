import { afterEach, beforeEach, expect, mock, test } from 'bun:test'
import { createSignal, flush, Show } from 'solid-js'
import { ThemeProvider } from '@adea-ai/ui/components/theme/lazy'
import userEvent from '@testing-library/user-event'
import { cleanup, screen, waitFor } from '../test/render'
import { renderWithToaster as render } from '../test/toast'
import { desktopSettings } from '../test/fixtures'
import { settingsApiMock, type SettingsMockState } from '../test/settingsApiMock'
import { readWorkspaceLogo, writeWorkspaceLogo } from '../preferences/workspaceLogoStore'
import {
  readWorkspaceThemePreference,
  writeWorkspaceThemePreference,
} from '../preferences/workspaceThemePreference'
import type {
  DesktopServiceActivity,
  DesktopServiceReport,
  DesktopSettings,
  SourceSettings,
} from '../types'

afterEach(cleanup)

const report: DesktopServiceReport = {
  platform: 'macos',
  supported: true,
  services: [
    {
      name: 'sync',
      label: 'Recurring sync',
      installed: true,
      loaded: true,
      state: 'waiting',
      pid: null,
      last_exit_status: null,
    },
  ],
}
const state: SettingsMockState = { settings: desktopSettings, savedUpdates: [], saved: null }
/** Holds the next save or restart until the test lets it finish. */
let saveGate = Promise.resolve()
let restartGate = Promise.resolve()
let restartRequired = false
beforeEach(() => {
  state.settings = desktopSettings
  state.savedUpdates = []
  state.saved = null
  saveGate = Promise.resolve()
  restartGate = Promise.resolve()
  restartRequired = false
})
const base = settingsApiMock(state)
const apiDouble = {
  ...(await import('../api/settingsApi')),
  ...(await import('../api/api')),
  ...base,
  saveDesktopSettings: async (update: Parameters<typeof base.saveDesktopSettings>[0]) => {
    await saveGate
    if (update.revision !== state.settings.revision)
      throw new Error('Settings changed outside this window, so nothing was saved.')
    const saved = await base.saveDesktopSettings(update)
    return { ...saved, restart_required: restartRequired }
  },
  runDesktopServicesActionAll: async () => {
    await restartGate
    return report
  },
}
mock.module('../api/api', () => apiDouble)
mock.module('../api/settingsApi', () => apiDouble)
const { SettingsView } = await import('./SettingsView')

/** The part of the Desktop shell that Settings reports to. */
function renderInShell(
  initial: DesktopSettings = desktopSettings,
  section: 'ingestion' | 'services' | 'workspaces' = 'ingestion'
) {
  const [settings, setSettings] = createSignal<DesktopSettings>(initial)
  const [activity, setActivity] = createSignal<DesktopServiceActivity | null>(null)
  const [dirty, setDirty] = createSignal(false)
  const [open, setOpen] = createSignal(true)
  render(() => (
    <ThemeProvider>
      <Show when={open()}>
        <SettingsView
          initialSection={section}
          desktopSettings={settings()}
          services={report}
          serviceActivity={activity()}
          onServiceActivity={setActivity}
          onDirtyChange={setDirty}
          onLoaded={setSettings}
          onSaved={(next) => {
            setSettings(next)
            setDirty(false)
          }}
        />
      </Show>
    </ThemeProvider>
  ))
  return { settings, activity, dirty, setOpen }
}
const number = (label: string) => screen.findByLabelText<HTMLInputElement>(label)
const save = () => screen.getByRole<HTMLButtonElement>('button', { name: /Save changes/ })

test('an edit made while a save is running stays in the form and stays unsaved', async () => {
  const user = userEvent.setup()
  const shell = renderInShell()
  const pending = Promise.withResolvers<void>()
  saveGate = pending.promise
  await user.type(await number('Documents per source'), '1')
  await user.click(save())
  await user.type(await number('Bytes per source'), '1')
  pending.resolve()
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  await waitFor(() => expect(shell.settings().ingestion.max_documents_per_source).toBe(20001))
  flush()
  expect((await number('Bytes per source')).value).toBe('1342177281')
  expect(shell.dirty()).toBe(true)
  expect(screen.queryByText('Settings saved.')).toBeNull()

  await user.click(save())
  await waitFor(() => expect(state.savedUpdates).toHaveLength(2))
  expect(state.savedUpdates[1].ingestion.max_documents_per_source).toBe(20001)
  expect(state.savedUpdates[1].ingestion.max_bytes_per_source).toBe(1342177281)
  await waitFor(() => expect(shell.dirty()).toBe(false))
})

test('a draft started after leaving during a save keeps what that save wrote', async () => {
  const user = userEvent.setup()
  const shell = renderInShell()
  const pending = Promise.withResolvers<void>()
  saveGate = pending.promise
  await user.type(await number('Documents per source'), '1')
  await user.click(save())
  shell.setOpen(false)
  flush()
  shell.setOpen(true)
  await user.type(await number('Bytes per source'), '1')
  pending.resolve()
  await waitFor(() => expect(shell.settings().ingestion.max_documents_per_source).toBe(20001))
  flush()
  expect(shell.dirty()).toBe(true)
  expect((await number('Documents per source')).value).toBe('20001')
  expect((await number('Bytes per source')).value).toBe('1342177281')

  await user.click(save())
  await waitFor(() => expect(state.savedUpdates).toHaveLength(2))
  expect(state.savedUpdates[1].ingestion.max_documents_per_source).toBe(20001)
  expect(state.savedUpdates[1].ingestion.max_bytes_per_source).toBe(1342177281)
  await waitFor(() => expect(shell.dirty()).toBe(false))
})

test('a save refused because the CLI added a source keeps that source and the draft', async () => {
  const user = userEvent.setup()
  const shell = renderInShell({ ...desktopSettings, revision: 'first' })
  const added: SourceSettings = {
    name: 'added-by-cli',
    kind: 'filesystem',
    enabled: true,
    project: 'work',
    root: null,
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
  state.settings = { ...desktopSettings, revision: 'second', sources: [added] }
  await user.type(await number('Documents per source'), '1')
  await user.click(save())
  await waitFor(() => expect(shell.settings().revision).toBe('second'))
  expect(screen.getAllByText(/Settings changed outside this window/).length).toBeGreaterThan(0)
  expect(state.savedUpdates).toHaveLength(0)
  expect(shell.dirty()).toBe(true)
  expect((await number('Documents per source')).value).toBe('20001')

  await waitFor(() => expect(save().disabled).toBe(false))
  await user.click(save())
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  expect(state.savedUpdates[0].sources).toEqual([added])
  expect(state.savedUpdates[0].ingestion.max_documents_per_source).toBe(20001)
  await waitFor(() => expect(shell.dirty()).toBe(false))
})

test('an edit made while services restart after a save is kept', async () => {
  const user = userEvent.setup()
  const shell = renderInShell()
  const pending = Promise.withResolvers<void>()
  restartGate = pending.promise
  restartRequired = true
  await user.type(await number('Documents per source'), '1')
  await user.click(save())
  await waitFor(() => expect(shell.activity()?.status).toBe('running'))
  await user.type(await number('Bytes per source'), '1')
  pending.resolve()
  await waitFor(() => expect(shell.activity()?.status).toBe('succeeded'))
  flush()
  expect((await number('Bytes per source')).value).toBe('1342177281')
  expect(shell.dirty()).toBe(true)
  expect(shell.settings().restart_required).toBe(false)
  expect(shell.settings().ingestion.max_bytes_per_source).toBe(134217728)
})

test('a restart that ends after Settings was left is still reported', async () => {
  const user = userEvent.setup()
  const shell = renderInShell()
  const pending = Promise.withResolvers<void>()
  restartGate = pending.promise
  restartRequired = true
  await user.type(await number('Documents per source'), '1')
  await user.click(save())
  await waitFor(() => expect(shell.activity()?.status).toBe('running'))
  shell.setOpen(false)
  flush()
  pending.resolve()
  await waitFor(() => expect(shell.activity()?.status).toBe('succeeded'))
  expect(shell.settings().restart_required).toBe(false)
  expect(shell.settings().ingestion.max_documents_per_source).toBe(20001)
})

test('restarting everything from Services clears the pending restart in the shell', async () => {
  const user = userEvent.setup()
  const shell = renderInShell({ ...desktopSettings, restart_required: true }, 'services')
  await user.click(await screen.findByRole('button', { name: 'Restart all' }))
  await user.click(await screen.findByRole('button', { name: 'Continue' }))
  await waitFor(() => expect(shell.activity()?.status).toBe('succeeded'))
  expect(shell.settings().restart_required).toBe(false)
})

const LOGO = 'data:image/png;base64,AAAA'
function workspaceWithLookAndFeel() {
  writeWorkspaceThemePreference('personal', 'nord')
  writeWorkspaceLogo('personal', LOGO)
}

test('renaming a workspace carries its theme and logo over when it is saved', async () => {
  workspaceWithLookAndFeel()
  const user = userEvent.setup()
  renderInShell(desktopSettings, 'workspaces')
  await user.type((await screen.findAllByLabelText('Display name'))[1], ' two')
  // The shell still shows the saved workspace.
  expect(readWorkspaceThemePreference('personal')).toBe('nord')
  await user.click(save())
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  expect(state.savedUpdates[0].workspaces[1].id).toBe('personal-two')
  await waitFor(() => expect(readWorkspaceThemePreference('personal-two')).toBe('nord'))
  expect(readWorkspaceLogo('personal-two')).toBe(LOGO)
  expect(readWorkspaceThemePreference('personal')).toBeNull()
  expect(readWorkspaceLogo('personal')).toBeNull()
})

test('a new workspace does not share the theme of one renamed in the same draft', async () => {
  const user = userEvent.setup()
  const shell = renderInShell(desktopSettings, 'workspaces')
  const add = async () => user.click(await screen.findByRole('button', { name: /Add workspace/ }))
  await add()
  const names = await screen.findAllByLabelText('Display name')
  await user.clear(names.at(-1)!)
  await user.type(names.at(-1)!, 'Research')
  await add()
  await user.selectOptions(await screen.findByLabelText('Theme for New workspace'), 'nord')
  expect(screen.getByLabelText<HTMLSelectElement>('Theme for Research').value).toBe('')
  await user.click(save())
  await waitFor(() => expect(shell.dirty()).toBe(false))
  const added = state.savedUpdates[0].workspaces.at(-1)!
  expect(added.name).toBe('New workspace')
  expect(added.id).toBe('new-workspace')
  expect(readWorkspaceThemePreference(added.id)).toBe('nord')
  expect(readWorkspaceThemePreference('research')).toBeNull()
})

test('discarding a workspace rename leaves its theme and logo alone', async () => {
  workspaceWithLookAndFeel()
  const user = userEvent.setup()
  const shell = renderInShell(desktopSettings, 'workspaces')
  await user.type((await screen.findAllByLabelText('Display name'))[1], ' two')
  await user.click(screen.getByRole('button', { name: 'Discard' }))
  await user.click(await screen.findByRole('button', { name: 'Continue' }))
  await waitFor(() => expect(shell.dirty()).toBe(false))
  expect(readWorkspaceThemePreference('personal')).toBe('nord')
  expect(readWorkspaceLogo('personal')).toBe(LOGO)
})

test('a saved schedule still asks to be applied after leaving Services', async () => {
  const user = userEvent.setup()
  const shell = renderInShell(desktopSettings, 'services')
  await user.type(await number('Sync interval (seconds)'), '0')
  await user.click(screen.getByRole('button', { name: 'Save schedule' }))
  const apply = { name: 'Apply recurring sync schedule' }
  await screen.findByRole('button', apply)
  shell.setOpen(false)
  flush()
  shell.setOpen(true)
  expect(await screen.findByRole('button', apply)).toBeTruthy()
})
