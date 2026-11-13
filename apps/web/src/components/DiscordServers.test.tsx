import { isActionDisabled } from '../test/actionState'
import { afterEach, beforeEach, expect, mock, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor } from 'solid-testing-library'
import userEvent from '@testing-library/user-event'
import { desktopSettings } from '../test/fixtures'
import type {
  DesktopSettings,
  DesktopSettingsUpdate,
  DiscordChannelList,
  DiscordServerList,
  SourceSettings,
} from '../types'
import { settingsApiMock, settingsWith as sharedSettingsWith } from '../test/settingsApiMock'
afterEach(cleanup)
const realApi = await import('../api/api')
const channels: DiscordChannelList = {
  truncated: false,
  guilds: [
    {
      id: '175928847299117063',
      name: 'Engineering',
      truncated: false,
      channels: [
        {
          id: '175928847299117064',
          name: 'release',
          kind: 'text',
        },
      ],
    },
    {
      id: '175928847299117067',
      name: 'Community',
      truncated: false,
      channels: [
        {
          id: '175928847299117068',
          name: 'announcements',
          kind: 'announcement',
        },
      ],
    },
  ],
}
const servers: DiscordServerList = {
  truncated: false,
  guilds: [
    {
      id: '175928847299117063',
      name: 'Engineering',
    },
    {
      id: '175928847299117067',
      name: 'Community',
    },
  ],
}
const discordSource: SourceSettings = {
  name: 'work-discord',
  kind: 'discord',
  enabled: true,
  project: 'work',
  root: null,
  source: null,
  channels: ['175928847299117064'],
  repositories: [],
  servers: [],
  teams: [],
  team_names: [],
  communities: [],
  community_names: [],
  token_env: null,
  token_path: '/Users/test/.config/cortana/discord-rpc-token.json',
  oauth_client_path: '/Users/test/.config/cortana/discord-rpc-client.json',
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
  settings: settingsWith(discordSource),
  discoverCalls: [] as string[],
  serversResult: servers as DiscordServerList | null,
  serversError: null as Error | null,
  authorizationCalls: [] as string[],
  savedUpdates: [] as DesktopSettingsUpdate[],
  saved: null as DesktopSettings | null,
}
beforeEach(() => {
  state.settings = settingsWith(discordSource)
  state.discoverCalls = []
  state.serversResult = servers
  state.serversError = null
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
  listDesktopDiscordChannels: () => Promise.resolve(channels),
  listDesktopDiscordServers: (source: string) => {
    state.discoverCalls.push(source)
    if (state.serversError) return Promise.reject(state.serversError)
    return Promise.resolve(state.serversResult)
  },
  startDesktopSourceAuthorization: (source: string) => {
    state.authorizationCalls.push(source)
    return Promise.reject(new Error('authorization job cannot start in tests'))
  },
}
mock.module('../api/api', () => apiDouble)
mock.module('../api/settingsApi', () => apiDouble)
const { SettingsView } = await import('./SettingsView')
async function renderDiscordSettings() {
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
test('discord server chooser discovers guilds and persists per-workspace assignment', async () => {
  const user = userEvent.setup()
  await renderDiscordSettings()
  fireEvent.click(
    screen.getByRole('button', {
      name: /Discover servers/,
    })
  )
  await waitFor(() => expect(screen.getByText('Engineering')).toBeTruthy())
  expect(state.discoverCalls).toEqual(['work-discord'])
  expect(screen.getByText('Community')).toBeTruthy()

  // Server selection lands in the `servers` field, which is persisted per
  // source (each Discord source belongs to exactly one workspace).
  await user.click(
    screen.getByRole('checkbox', {
      name: /Engineering/,
    })
  )
  await user.click(
    screen.getByRole('checkbox', {
      name: /Community/,
    })
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Save changes',
    })
  )
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  expect(state.savedUpdates[0].sources[0].servers).toEqual([
    '175928847299117063',
    '175928847299117067',
  ])
  expect(state.saved?.sources[0].servers).toEqual(['175928847299117063', '175928847299117067'])
})
test('discord server chooser refuses to discover unsaved changes and surfaces failures', async () => {
  await renderDiscordSettings()

  // Editing the source makes the native command unsafe until it is saved, so
  // the discovery button is disabled and no IPC call can start.
  fireEvent.input(screen.getByLabelText(/^Source name/), {
    target: {
      value: 'work-discord-renamed',
    },
  })
  const discoverButton = screen.getByRole('button', {
    name: /Discover servers/,
  }) as HTMLButtonElement
  expect(isActionDisabled(discoverButton)).toBe(true)
  fireEvent.click(discoverButton)
  expect(state.discoverCalls).toEqual([])

  // After saving the edit, a native failure surfaces the bounded diagnostic.
  state.serversError = new Error(
    'Discord server discovery failed; check Discord Desktop RPC authorization: Discord Desktop RPC is unavailable; run `cortana authorize-discord work-discord-renamed` while Discord is running'
  )
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Save changes',
    })
  )
  await waitFor(() => expect(state.savedUpdates).toHaveLength(1))
  fireEvent.click(
    screen.getByRole('button', {
      name: /Discover servers/,
    })
  )
  await waitFor(() =>
    expect(
      screen
        .getAllByRole('alert')
        .some((alert) => alert.textContent?.includes('Discord Desktop RPC is unavailable'))
    ).toBe(true)
  )
})
test('discord server chooser warns when discovery is truncated at 100 servers', async () => {
  state.serversResult = {
    ...servers,
    truncated: true,
  }
  await renderDiscordSettings()
  fireEvent.click(
    screen.getByRole('button', {
      name: /Discover servers/,
    })
  )
  await waitFor(() =>
    expect(
      screen
        .getAllByRole('alert')
        .some((alert) => alert.textContent?.includes('Showing the first 100 servers.'))
    ).toBe(true)
  )
})
test('discord channels outside assigned servers are marked when servers are assigned', async () => {
  state.settings = settingsWith({
    ...discordSource,
    servers: ['175928847299117063'],
  })
  await renderDiscordSettings()
  fireEvent.click(
    screen.getByRole('button', {
      name: /Discover channels/,
    })
  )
  await waitFor(() => expect(screen.getByText('release · text')).toBeTruthy())
  // The unassigned guild is labeled; the assigned guild is not.
  expect(screen.getByText(/not assigned to this workspace/)).toBeTruthy()
  const engineering = screen.getByText('Engineering')
  expect(engineering.closest('.discord-guild')?.className ?? '').not.toContain(
    'discord-guild-unassigned'
  )
  const community = screen.getAllByText('Community')[0]
  expect(community.closest('.discord-guild')?.className ?? '').toContain('discord-guild-unassigned')
})
test('discord authorize action names Discord and starts Desktop authorization', async () => {
  state.settings = settingsWith({
    ...discordSource,
    token_path: '/Users/you/.config/cortana/discord-rpc-token.json',
    oauth_client_path: '/Users/you/.config/cortana/discord-rpc-client.json',
  })
  await renderDiscordSettings()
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
  await waitFor(() => expect(state.authorizationCalls).toEqual(['work-discord']))
  expect(confirmMessage).toContain('Authorize work-discord with Discord')
  window.confirm = originalConfirm
})
test('discord authorize action stays hidden until OAuth paths are saved', async () => {
  state.settings = settingsWith({
    ...discordSource,
    token_path: null,
    oauth_client_path: null,
  })
  await renderDiscordSettings()
  expect(
    screen.queryByRole('button', {
      name: 'Authorize',
    })
  ).toBeNull()
  expect(state.authorizationCalls).toEqual([])

  // A token destination without a client JSON is still incomplete, and the
  // native runtime must not be invoked with unsaved edits anyway.
  fireEvent.input(
    screen.getByPlaceholderText('/Users/you/.config/cortana/discord-rpc-token.json'),
    {
      target: {
        value: '/Users/you/.config/cortana/discord-rpc-token.json',
      },
    }
  )
  fireEvent.input(
    screen.getByPlaceholderText('/Users/you/.config/cortana/discord-rpc-client.json'),
    {
      target: {
        value: '/Users/you/.config/cortana/discord-rpc-client.json',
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

  // Once the paths are saved, the same source card offers Desktop RPC
  // authorization for Discord.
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
    '/Users/you/.config/cortana/discord-rpc-token.json'
  )
  expect(state.saved?.sources[0].oauth_client_path).toBe(
    '/Users/you/.config/cortana/discord-rpc-client.json'
  )
})
// Compared by identity: a deep diff of detached DOM nodes is not readable.
function sameNodes(now: HTMLElement[], before: HTMLElement[]) {
  return now.length === before.length && now.every((node, index) => node === before[index])
}
test('discovered checkboxes keep their nodes, and focus, when one is toggled', async () => {
  const user = userEvent.setup()
  await renderDiscordSettings()
  fireEvent.click(screen.getByRole('button', { name: /Discover servers/ }))
  fireEvent.click(screen.getByRole('button', { name: /Discover channels/ }))
  await waitFor(() => expect(screen.getByText('release · text')).toBeTruthy())
  const serverBoxes = screen.getAllByRole('checkbox', { name: /Include / })
  const channelBoxes = screen.getAllByRole('checkbox', { name: / · (text|announcement)$/ })
  await user.click(screen.getByRole('checkbox', { name: /Include Engineering/ }))
  const server = screen.getByRole('checkbox', { name: /Include Engineering/ })
  // The toggled row and every other row are the same nodes as before.
  expect(sameNodes(screen.getAllByRole('checkbox', { name: /Include / }), serverBoxes)).toBe(true)
  expect(
    sameNodes(screen.getAllByRole('checkbox', { name: / · (text|announcement)$/ }), channelBoxes)
  ).toBe(true)
  expect((server as HTMLInputElement).checked).toBe(true)
  expect(document.activeElement).toBe(server)
  // Assigning a server is still reflected in the existing channel rows.
  expect(screen.getByText(/not assigned to this workspace/)).toBeTruthy()
})
