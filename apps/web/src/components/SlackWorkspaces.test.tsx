import { isActionDisabled } from '../test/actionState'
import { afterEach, beforeEach, expect, mock, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor } from 'solid-testing-library'
import userEvent from '@testing-library/user-event'
import { desktopSettings } from '../test/fixtures'
import type {
  DesktopSettings,
  DesktopSettingsUpdate,
  SlackWorkspaceList,
  SourceSettings,
} from '../types'
import { settingsApiMock, settingsWith as sharedSettingsWith } from '../test/settingsApiMock'
afterEach(cleanup)
const realApi = await import('../api/api')
const workspaces: SlackWorkspaceList = {
  truncated: false,
  teams: [
    {
      id: 'T0123456789',
      name: 'Acme Engineering',
    },
    {
      id: 'T9876543210',
      name: 'Acme Community',
    },
  ],
}
const slackSource: SourceSettings = {
  name: 'work-slack',
  kind: 'slack',
  enabled: true,
  project: 'work',
  root: null,
  source: null,
  channels: ['C0123456789'],
  repositories: [],
  servers: [],
  teams: [],
  team_names: [],
  communities: [],
  community_names: [],
  token_env: 'SLACK_BOT_TOKEN',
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
const settingsWith = (source: SourceSettings) => sharedSettingsWith(desktopSettings, source)
const state = {
  settings: settingsWith(slackSource),
  discoverCalls: [] as string[],
  workspacesResult: workspaces as SlackWorkspaceList | null,
  workspacesError: null as Error | null,
  authorizationCalls: [] as string[],
  savedUpdates: [] as DesktopSettingsUpdate[],
  saved: null as DesktopSettings | null,
}
beforeEach(() => {
  state.settings = settingsWith(slackSource)
  state.discoverCalls = []
  state.workspacesResult = workspaces
  state.workspacesError = null
  state.authorizationCalls = []
  state.savedUpdates = []
  state.saved = null
})
// Settings reaches the desktop through both API modules; one double serves them.
const realSettingsApi = await import('../api/settingsApi')
const apiDouble = {
  ...realSettingsApi,
  ...realApi,
  ...settingsApiMock(state),
  listDesktopSlackWorkspaces: (source: string) => {
    state.discoverCalls.push(source)
    if (state.workspacesError) return Promise.reject(state.workspacesError)
    return Promise.resolve(state.workspacesResult)
  },
  startDesktopSourceAuthorization: (source: string) => {
    state.authorizationCalls.push(source)
    return Promise.reject(new Error('authorization job cannot start in tests'))
  },
}
mock.module('../api/api', () => apiDouble)
mock.module('../api/settingsApi', () => apiDouble)
const { SettingsView } = await import('./SettingsView')
async function renderSlackSettings() {
  render(() => (
    <SettingsView
      initialSection="sources"
      desktopSettings={state.settings}
      onSaved={(next) => {
        state.saved = next
      }}
    />
  ))
  fireEvent.click(
    await screen.findByRole('button', {
      name: /Advanced source settings/,
    })
  )
  await screen.findByLabelText(/^Source name/)
}
test('slack workspace chooser discovers teams and persists per-workspace assignment', async () => {
  const user = userEvent.setup()
  await renderSlackSettings()
  fireEvent.click(
    screen.getByRole('button', {
      name: /Discover workspaces/,
    })
  )
  await waitFor(() => expect(screen.getByText('Acme Engineering')).toBeTruthy())
  expect(state.discoverCalls).toEqual(['work-slack'])
  expect(screen.getByText('Acme Community')).toBeTruthy()

  // Team selection lands in the `teams` field with the display name kept
  // index-aligned in `team_names`, persisted per source (each Slack source
  // belongs to exactly one workspace). A Slack user token is scoped to
  // exactly one workspace, so assigning a second team replaces the first.
  await user.click(
    screen.getByRole('checkbox', {
      name: /Acme Engineering/,
    })
  )
  await user.click(
    screen.getByRole('checkbox', {
      name: /Acme Community/,
    })
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Save changes',
    })
  )
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  expect(state.savedUpdates[0].sources[0].teams).toEqual(['T9876543210'])
  expect(state.savedUpdates[0].sources[0].team_names).toEqual(['Acme Community'])
  expect(state.saved?.sources[0].teams).toEqual(['T9876543210'])
  expect(state.saved?.sources[0].team_names).toEqual(['Acme Community'])
})
test('slack workspace chooser refuses to discover unsaved changes and surfaces failures', async () => {
  await renderSlackSettings()

  // Editing the source makes the native command unsafe until it is saved, so
  // the discovery button is disabled and no IPC call can start.
  fireEvent.input(screen.getByLabelText(/^Source name/), {
    target: {
      value: 'work-slack-renamed',
    },
  })
  const discoverButton = screen.getByRole('button', {
    name: /Discover workspaces/,
  }) as HTMLButtonElement
  expect(isActionDisabled(discoverButton)).toBe(true)
  fireEvent.click(discoverButton)
  expect(state.discoverCalls).toEqual([])

  // After saving the edit, a native failure surfaces the bounded diagnostic.
  state.workspacesError = new Error(
    'Slack workspace discovery failed; check browser authorization: Slack workspace discovery requires browser authorization; run `cortana authorize-slack work-slack-renamed` first'
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Save changes',
    })
  )
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  fireEvent.click(
    screen.getByRole('button', {
      name: /Discover workspaces/,
    })
  )
  await waitFor(() =>
    expect(
      screen
        .getAllByRole('alert')
        .some((alert) => alert.textContent?.includes('requires browser authorization'))
    ).toBe(true)
  )
})
test('slack workspace chooser warns when discovery is truncated at 100 teams', async () => {
  state.workspacesResult = {
    ...workspaces,
    truncated: true,
  }
  await renderSlackSettings()
  fireEvent.click(
    screen.getByRole('button', {
      name: /Discover workspaces/,
    })
  )
  await waitFor(() =>
    expect(
      screen
        .getAllByRole('alert')
        .some((alert) => alert.textContent?.includes('Showing the first 100 teams.'))
    ).toBe(true)
  )
})
test('slack authorize action names Slack and starts browser authorization', async () => {
  state.settings = settingsWith({
    ...slackSource,
    token_path: '/Users/you/.config/cortana/slack-user-token.json',
    oauth_client_path: '/Users/you/.config/cortana/slack-oauth-client.json',
  })
  await renderSlackSettings()
  const confirm = mock((message?: string) => {
    confirmMessage = message ?? ''
    return true
  })
  let confirmMessage = ''
  const originalConfirm = window.confirm
  window.confirm = confirm
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Authorize',
    })
  )
  await waitFor(() => expect(state.authorizationCalls).toEqual(['work-slack']))
  expect(confirmMessage).toContain('Authorize work-slack with Slack')
  window.confirm = originalConfirm
})
test('slack authorize action stays hidden until saved OAuth paths are available', async () => {
  await renderSlackSettings()
  expect(
    screen.queryByRole('button', {
      name: 'Authorize',
    })
  ).toBeNull()
  expect(state.authorizationCalls).toEqual([])

  // A token destination without a client JSON is still incomplete, and the
  // native runtime must not be invoked with unsaved edits anyway.
  fireEvent.input(screen.getByPlaceholderText('/Users/you/.config/cortana/slack-user-token.json'), {
    target: {
      value: '/Users/you/.config/cortana/slack-user-token.json',
    },
  })
  fireEvent.input(
    screen.getByPlaceholderText('/Users/you/.config/cortana/slack-oauth-client.json'),
    {
      target: {
        value: '/Users/you/.config/cortana/slack-oauth-client.json',
      },
    }
  )
  // With the paths filled in the action is offered even before saving (the row
  // no longer empties itself), but activating it must not reach the native
  // runtime while the configuration is unsaved.
  const unsavedAuthorize = await screen.findByRole('button', {
    name: 'Authorize',
  })
  fireEvent.click(unsavedAuthorize)
  expect(state.authorizationCalls).toEqual([])

  // Once the paths are saved, the same source card offers browser
  // authorization for Slack.
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Save changes',
    })
  )
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  await waitFor(() =>
    expect(
      isActionDisabled(
        screen.getByRole('button', {
          name: 'Authorize',
        }) as HTMLButtonElement
      )
    ).toBe(false)
  )
  expect(state.saved?.sources[0].token_path).toBe(
    '/Users/you/.config/cortana/slack-user-token.json'
  )
  expect(state.saved?.sources[0].oauth_client_path).toBe(
    '/Users/you/.config/cortana/slack-oauth-client.json'
  )
})
