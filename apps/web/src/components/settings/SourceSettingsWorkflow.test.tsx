import { afterEach, beforeEach, expect, mock, test } from 'bun:test'
import userEvent from '@testing-library/user-event'
import { cleanup, screen, waitFor, within } from '../../test/render'
import { renderWithToaster as render } from '../../test/toast'
import { desktopSettings } from '../../test/fixtures'
import { settingsApiMock, settingsWith, type SettingsMockState } from '../../test/settingsApiMock'
import type { SourceSettings } from '../../types'

afterEach(cleanup)

const baseSource: SourceSettings = {
  name: 'notes',
  kind: 'filesystem',
  enabled: true,
  project: 'work',
  root: '/Users/you/Documents/notes',
  source: null,
  channels: [],
  folders: [],
  exclude_folders: [],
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
const state: SettingsMockState & { authorizationError: Error | null; authorized: string[] } = {
  settings: desktopSettings,
  savedUpdates: [],
  saved: null,
  authorizationError: null,
  authorized: [],
}
beforeEach(() => {
  state.settings = desktopSettings
  state.savedUpdates = []
  state.saved = null
  state.authorizationError = null
  state.authorized = []
})
const base = settingsApiMock(state)
const apiDouble = {
  ...(await import('../../api/settingsApi')),
  ...(await import('../../api/api')),
  ...base,
  pickDesktopPath: (kind: string) => Promise.resolve(`/Users/you/private/${kind}.json`),
  startDesktopSourceAuthorization: (source: string) => {
    state.authorized.push(source)
    return Promise.reject(new Error('Authorization is unavailable in tests'))
  },
  // The desktop refuses an enabled provider source that has nothing selected yet.
  saveDesktopSettings: (update: Parameters<typeof base.saveDesktopSettings>[0]) => {
    const refused = update.sources.find(
      (source) =>
        source.enabled &&
        ((source.kind === 'github' && !source.repositories.length) ||
          (['slack', 'discord'].includes(source.kind) && !source.channels.length))
    )
    return refused
      ? Promise.reject(new Error(`source \`${refused.name}\` needs a selection`))
      : base.saveDesktopSettings(update)
  },
}
mock.module('../../api/api', () => apiDouble)
mock.module('../../api/settingsApi', () => apiDouble)
const { SettingsView } = await import('../SettingsView')

function renderSources(source?: Partial<SourceSettings>) {
  if (source) state.settings = settingsWith(desktopSettings, { ...baseSource, ...source })
  render(() => (
    <SettingsView
      initialSection="sources"
      desktopSettings={state.settings}
      onSaved={(next) => {
        state.saved = next
      }}
    />
  ))
  return userEvent.setup()
}
const openAdvanced = async (user: ReturnType<typeof userEvent.setup>) =>
  user.click(await screen.findByRole('button', { name: /Advanced source settings/ }))
const save = (user: ReturnType<typeof userEvent.setup>) =>
  user.click(screen.getByRole('button', { name: 'Save changes' }))

test('an Apple Notes folder may have a comma in its name', async () => {
  const user = renderSources({ kind: 'apple-notes', root: null })
  await openAdvanced(user)
  await user.type(screen.getByLabelText('Include Apple Notes folders'), 'Trips, 2026{Enter}Work')
  await save(user)
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  expect(state.savedUpdates[0].sources[0].folders).toEqual(['Trips, 2026', 'Work'])
})

test('changing a Buzz source to another connector drops its communities', async () => {
  const user = renderSources({ kind: 'buzz', communities: ['c1'], community_names: ['Team'] })
  await openAdvanced(user)
  await user.selectOptions(screen.getByLabelText('Connector'), 'filesystem')
  await save(user)
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  expect(state.savedUpdates[0].sources[0]).toMatchObject({
    kind: 'filesystem',
    communities: [],
    community_names: [],
  })
})

test('a website source shows its connector and drops its addresses when it changes', async () => {
  const user = renderSources({
    kind: 'website',
    root: null,
    urls: ['https://example.test/sitemap.xml'],
    allowed_domains: ['example.test'],
  })
  await openAdvanced(user)
  const connector = screen.getByLabelText<HTMLSelectElement>('Connector')
  expect(connector.value).toBe('website')
  await user.selectOptions(connector, 'apple-notes')
  await save(user)
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  expect(state.savedUpdates[0].sources[0]).toMatchObject({ urls: [], allowed_domains: [] })
})

for (const [kind, name] of [
  ['gitlab', 'GitLab code'],
  ['gitlab-activity', 'GitLab activity'],
] as const) {
  test(`a ${name} source shows its connector and projects`, async () => {
    const user = renderSources({ kind, root: null, repositories: ['team/app'], token_env: 'T' })
    expect(await screen.findByText('team/app')).toBeTruthy()
    expect(screen.getByText(name)).toBeTruthy()
    await openAdvanced(user)
    const connector = screen.getByLabelText<HTMLSelectElement>('Connector')
    expect(connector.value).toBe(kind)
    expect(connector.selectedOptions[0].textContent).toBe(name)
  })
}

test('the source name rule is a pattern the browser can compile', async () => {
  const user = renderSources({})
  await openAdvanced(user)
  const { pattern } = screen.getByLabelText<HTMLInputElement>(/^Source name/)
  // Browsers compile the attribute with the `v` flag and ignore it when that fails.
  const rule = new RegExp(`^(?:${pattern})$`, 'v')
  expect(rule.test('my_notes-2')).toBe(true)
  expect(rule.test('My notes')).toBe(false)
})

for (const [kind, label, tokenEnv] of [
  ['github', 'GitHub code', null],
  ['slack', 'Slack', 'SLACK_BOT_TOKEN'],
  ['discord', 'Discord', null],
] as const) {
  test(`connecting ${label} saves a source the desktop accepts, then authorizes it`, async () => {
    const user = renderSources()
    await user.click(await screen.findByRole('button', { name: 'Add source' }))
    await user.click(screen.getByRole('radio', { name: label }))
    await user.click(screen.getByRole('button', { name: `Connect ${label}` }))
    await waitFor(() => expect(state.authorized).toEqual([kind]))
    expect(state.savedUpdates[0].sources[0]).toMatchObject({
      kind,
      enabled: false,
      token_env: tokenEnv,
    })
  })
}

test('a connection refused before it starts is explained inside the dialog', async () => {
  const user = renderSources({})
  await openAdvanced(user)
  await user.type(screen.getByLabelText(/^Source name/), '2')
  await user.click(screen.getByRole('button', { name: 'Add source' }))
  await user.click(screen.getByRole('radio', { name: 'Gmail' }))
  await user.click(screen.getByRole('button', { name: 'Connect Gmail' }))
  const dialog = screen.getByRole('dialog', { name: 'Choose a source type' })
  await waitFor(() =>
    expect(within(dialog).getByRole('status').textContent).toContain('Save or discard')
  )
  await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
  await user.click(screen.getByRole('button', { name: 'Add source' }))
  expect(
    within(screen.getByRole('dialog', { name: 'Choose a source type' })).queryByRole('status')
  ).toBeNull()
})
