import { act } from './test/act'
import { expect, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor, within } from './test/render'
import { desktopUpdate } from './test/fixtures'
import type { DesktopUpdate } from './types'
import {
  App,
  getSystemAction,
  installUpdateFromDialog,
  openSidebarDestination,
  openUpdaterFromMenu,
  state,
  updatesButtonName,
  utilitiesTrigger,
} from './test/desktopAppHarness'

test('the shared updater opens public GitHub releases through the native URL bridge', async () => {
  const originalError = state.openUrlError
  state.openUrlError = new Error('browser unavailable')
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openUpdaterFromMenu()
    fireEvent.click(await screen.findByRole('button', { name: 'View releases' }))
    await waitFor(() =>
      expect(state.openUrlCalls).toEqual(['https://github.com/AndrewM-F/cortana/releases'])
    )
  } finally {
    state.openUrlError = originalError
  }
})
test('updates require confirmation before invoking native installation', async () => {
  const originalConfirm = window.confirm
  state.installDesktopUpdateCalls = 0
  state.lastInstallDesktopUpdate = null
  window.confirm = () => false
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openUpdaterFromMenu()
    await installUpdateFromDialog()
    expect(state.installDesktopUpdateCalls).toBe(0)
    window.confirm = () => true
    await installUpdateFromDialog()
    await waitFor(() => expect(state.installDesktopUpdateCalls).toBe(1))
    expect(state.lastInstallDesktopUpdate as unknown).toEqual({
      expectedVersion: '9.9.9',
      restart: true,
    })
    await waitFor(() =>
      expect(screen.getByText('Restart Cortana to finish the update.')).toBeTruthy()
    )
  } finally {
    window.confirm = originalConfirm
  }
})
test('updates confirm in the shared dialog and cancelling keeps the update retryable', async () => {
  state.installDesktopUpdateCalls = 0
  state.lastInstallDesktopUpdate = null
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await openUpdaterFromMenu()
  await installUpdateFromDialog()
  const confirmation = await screen.findByRole('alertdialog')
  expect(within(confirmation).getByText(/Install signed Cortana 9\.9\.9 and restart/)).toBeTruthy()
  fireEvent.click(within(confirmation).getByRole('button', { name: 'Cancel' }))
  await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
  expect(state.installDesktopUpdateCalls).toBe(0)
  await installUpdateFromDialog()
  const retry = await screen.findByRole('alertdialog')
  fireEvent.click(within(retry).getByRole('button', { name: 'Continue' }))
  await waitFor(() => expect(state.installDesktopUpdateCalls).toBe(1))
  expect(state.lastInstallDesktopUpdate as unknown).toEqual({
    expectedVersion: '9.9.9',
    restart: true,
  })
})
// While the confirmation is open the dialog polls the native updater (it shows
// the install as in progress), so a changed offer reaches the shell before the
// operator answers. Continue must not install what is no longer on offer.
async function changeUpdateOfferWhileConfirming(snapshot: DesktopUpdate) {
  state.installDesktopUpdateCalls = 0
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await openUpdaterFromMenu()
  await installUpdateFromDialog()
  const confirmation = await screen.findByRole('alertdialog')
  const polls = state.getDesktopUpdateCalls
  state.desktopUpdateSnapshot = snapshot
  await waitFor(() => expect(state.getDesktopUpdateCalls).toBeGreaterThan(polls), {
    timeout: 3000,
  })
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20))
  })
  fireEvent.click(within(confirmation).getByRole('button', { name: 'Continue' }))
  await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
}
test('updates do not install a version that changed while the confirmation was open', async () => {
  await changeUpdateOfferWhileConfirming({ ...desktopUpdate, available_version: '10.0.0' })
  expect(state.installDesktopUpdateCalls).toBe(0)
  expect(await screen.findByText(/Version 10\.0\.0 is ready/)).toBeTruthy()
})
test('updates do not install an offer that disappeared while the confirmation was open', async () => {
  await changeUpdateOfferWhileConfirming({
    ...desktopUpdate,
    available_version: null,
    phase: 'current',
  })
  expect(state.installDesktopUpdateCalls).toBe(0)
  expect(screen.queryByRole('button', { name: 'Install and restart' })).toBeNull()
})
test('updates do not start a second install while one began during the confirmation', async () => {
  await changeUpdateOfferWhileConfirming({ ...desktopUpdate, phase: 'installing' })
  expect(state.installDesktopUpdateCalls).toBe(0)
})
test('closing the app while an update confirmation is open never installs', async () => {
  state.installDesktopUpdateCalls = 0
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await openUpdaterFromMenu()
  await installUpdateFromDialog()
  await screen.findByRole('alertdialog')
  cleanup()
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 60))
  })
  expect(state.installDesktopUpdateCalls).toBe(0)
})
// What the native updater reports after the payload's signature check rejects it.
// The offer is dropped, so the same bytes cannot be installed again.
const signatureRejectedMessage = 'verify and install signed Cortana update: signature check failed'
const signatureRejectedUpdate: DesktopUpdate = {
  ...desktopUpdate,
  available_version: null,
  release_date: null,
  release_notes: null,
  phase: 'failed',
  error: signatureRejectedMessage,
}
test('updates stop offering a payload the native signature check rejected', async () => {
  const originalConfirm = window.confirm
  const originalError = state.installDesktopUpdateError
  const originalFailure = state.installDesktopUpdateFailureSnapshot
  window.confirm = () => true
  state.installDesktopUpdateCalls = 0
  state.installDesktopUpdateError = new Error(signatureRejectedMessage)
  state.installDesktopUpdateFailureSnapshot = signatureRejectedUpdate
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openUpdaterFromMenu()
    await installUpdateFromDialog()
    await waitFor(() => expect(state.installDesktopUpdateCalls).toBe(1))
    await waitFor(() =>
      expect(screen.getAllByText(signatureRejectedMessage).length).toBeGreaterThan(0)
    )
    await waitFor(() =>
      expect(screen.queryByRole('button', { name: 'Install and restart' })).toBeNull()
    )
  } finally {
    state.installDesktopUpdateError = originalError
    state.installDesktopUpdateFailureSnapshot = originalFailure
    window.confirm = originalConfirm
  }
})
test('updates offer install again only for a fresh offer after a rejected payload', async () => {
  const originalConfirm = window.confirm
  const originalError = state.installDesktopUpdateError
  const originalFailure = state.installDesktopUpdateFailureSnapshot
  window.confirm = () => true
  state.installDesktopUpdateCalls = 0
  state.installDesktopUpdateError = new Error(signatureRejectedMessage)
  state.installDesktopUpdateFailureSnapshot = signatureRejectedUpdate
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openUpdaterFromMenu()
    await installUpdateFromDialog()
    await waitFor(() => expect(state.installDesktopUpdateCalls).toBe(1))
    await waitFor(() =>
      expect(screen.queryByRole('button', { name: 'Install and restart' })).toBeNull()
    )

    // Changing the channel runs a fresh check. Only the version that check
    // reports can be installed, not the payload the signature rejected.
    state.installDesktopUpdateError = originalError
    const channel = (await within(
      screen.getByRole('dialog', { name: /Version & updates/i })
    ).findByRole('combobox', { name: 'Update channel' })) as HTMLSelectElement
    await waitFor(() => expect(channel.disabled).toBe(false))
    const checks = state.checkDesktopUpdateCalls
    fireEvent.change(channel, { target: { value: 'pre-release' } })
    await waitFor(() => expect(state.checkDesktopUpdateCalls).toBeGreaterThan(checks))
    await installUpdateFromDialog()
    await waitFor(() => expect(state.installDesktopUpdateCalls).toBe(2))
    expect(state.lastInstallDesktopUpdate?.expectedVersion).toBe('10.0.0-daily.1')
  } finally {
    state.desktopUpdateSnapshot = null
    state.installDesktopUpdateError = originalError
    state.installDesktopUpdateFailureSnapshot = originalFailure
    window.confirm = originalConfirm
  }
})
test('updates keep a retryable offer after a transient native install failure', async () => {
  const originalConfirm = window.confirm
  const originalError = state.installDesktopUpdateError
  const originalFailure = state.installDesktopUpdateFailureSnapshot
  window.confirm = () => true
  state.installDesktopUpdateCalls = 0
  state.installDesktopUpdateError = new Error(
    'verify and install signed Cortana update: connection reset'
  )
  // A network or timeout failure leaves the release on offer for a retry.
  state.installDesktopUpdateFailureSnapshot = {
    ...desktopUpdate,
    phase: 'failed',
    error: 'verify and install signed Cortana update: connection reset',
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openUpdaterFromMenu()
    await installUpdateFromDialog()
    await waitFor(() => expect(state.installDesktopUpdateCalls).toBe(1))
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: 'Install and restart',
        })
      ).toBeTruthy()
    )
  } finally {
    state.installDesktopUpdateError = originalError
    state.installDesktopUpdateFailureSnapshot = originalFailure
    window.confirm = originalConfirm
  }
})
test('updates can cancel native installation and retain a retryable state', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.deferDesktopUpdateInstall = true
  state.cancelDesktopUpdateCalls = 0
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openUpdaterFromMenu()
    await installUpdateFromDialog()
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: 'Cancel update',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Cancel update',
      })
    )
    await waitFor(() => expect(state.cancelDesktopUpdateCalls).toBe(1))
    const resolveInstall = state.deferredDesktopUpdateInstall.shift()
    resolveInstall?.({
      ...desktopUpdate,
      phase: 'cancelled',
    })
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: 'Install and restart',
        })
      ).toBeTruthy()
    )
    expect(await screen.findByText('Update cancelled. You can retry when ready.')).toBeTruthy()
  } finally {
    state.deferDesktopUpdateInstall = false
    state.deferredDesktopUpdateInstall = []
    window.confirm = originalConfirm
  }
})
test('the footer updates shortcut opens the shared updater directly', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(
      getSystemAction({
        name: updatesButtonName,
      })
    ).toBeTruthy()
  )
  fireEvent.click(
    getSystemAction({
      name: updatesButtonName,
    })
  )
  const dialog = await screen.findByRole('dialog', { name: /Version & updates/i })
  expect(within(dialog).getByText('Installed version')).toBeTruthy()
  expect(await within(dialog).findByLabelText('Update channel')).toBeTruthy()
  expect(await within(dialog).findByText('A newer release, v9.9.9, is ready.')).toBeTruthy()
  expect(within(dialog).getByRole('button', { name: 'Install and restart' })).toBeTruthy()
})
test('the footer updates shortcut opens release notes and the full changelog', async () => {
  const originalNotes = desktopUpdate.release_notes
  const originalChangelog = desktopUpdate.changelog
  desktopUpdate.release_notes =
    '# Release Notes\n\n- Indexed local Q&A\n- Added [dashboard](https://example.com/help)\n\n`inline` code'
  desktopUpdate.changelog = '### Changelog\n\n1. Added feature\n2. Fixed bugs'
  try {
    render(() => <App />)
    fireEvent.click(
      getSystemAction({
        name: /· Updates/,
      })
    )
    const dialog = await screen.findByRole('dialog', { name: /Version & updates/i })
    expect(
      await within(dialog).findByRole('heading', { name: 'What changed in this release' })
    ).toBeTruthy()
    const releaseNotes = within(dialog).getByRole('region', {
      name: 'What changed in this release',
    })
    expect(releaseNotes.textContent).toContain('Indexed local Q&A')
    expect(releaseNotes.textContent).toContain('dashboard')
    expect(releaseNotes.textContent).toContain('inline')
    const changelog = within(dialog).getByRole('region', { name: 'Installed changelog' })
    expect(changelog.textContent).toContain('Fixed bugs')
  } finally {
    desktopUpdate.release_notes = originalNotes
    desktopUpdate.changelog = originalChangelog
  }
})
test('the footer updates shortcut respects unsaved settings changes', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => false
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
        value: 'Unsaved workspace',
      },
    })
    fireEvent.click(
      getSystemAction({
        name: updatesButtonName,
      })
    )
    expect(
      screen.getByRole('heading', {
        name: 'Workspaces',
      })
    ).toBeTruthy()
    expect(screen.queryByText('Installed version')).toBeNull()
  } finally {
    window.confirm = originalConfirm
  }
})
test('the utilities menu opens the shared updater dialog', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await openSidebarDestination('Updates')
  expect(await screen.findByRole('dialog', { name: /Version & updates/i })).toBeTruthy()
})
test('changing the update channel saves first and refreshes the shared updater offer', async () => {
  state.deferDesktopUpdateChannelSave = true
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  const dialog = await openUpdaterFromMenu()
  const channel = (await within(dialog).findByRole('combobox', {
    name: 'Update channel',
  })) as HTMLSelectElement
  await waitFor(() => expect(channel.value).toBe('stable'))
  await waitFor(() => expect(state.checkedUpdateChannels).toEqual(['stable']))
  expect(await within(dialog).findByText('A newer release, v9.9.9, is ready.')).toBeTruthy()
  await waitFor(() => expect(channel.disabled).toBe(false))

  fireEvent.change(channel, { target: { value: 'pre-release' } })
  await waitFor(() => expect(state.saveDesktopUpdateChannelCalls).toEqual(['pre-release']))
  expect(channel.disabled).toBe(true)
  expect(state.checkedUpdateChannels).toEqual(['stable'])

  const finishSave = state.deferredDesktopUpdateChannelSaves.shift()
  await act(async () => finishSave?.('pre-release'))
  await waitFor(() => expect(state.checkedUpdateChannels).toEqual(['stable', 'pre-release']))
  await waitFor(() => expect(channel.value).toBe('pre-release'))
  await waitFor(() => expect(channel.disabled).toBe(false))
  expect(within(dialog).getByText('A newer release, v10.0.0-daily.1, is ready.')).toBeTruthy()
  expect(within(dialog).queryByText('A newer release, v9.9.9, is ready.')).toBeNull()
})
test('a failed channel save rolls the controlled selection back without checking', async () => {
  state.desktopUpdateChannelSaveError = new Error('channel persistence failed')
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  const dialog = await openUpdaterFromMenu()
  const channel = (await within(dialog).findByRole('combobox', {
    name: 'Update channel',
  })) as HTMLSelectElement
  await waitFor(() => expect(channel.value).toBe('stable'))
  await waitFor(() => expect(state.checkedUpdateChannels).toEqual(['stable']))
  // The control stays disabled until that first check has answered.
  await waitFor(() => expect(channel.disabled).toBe(false))

  fireEvent.change(channel, { target: { value: 'pre-release' } })
  await waitFor(() => expect(channel.value).toBe('stable'))
  expect(state.saveDesktopUpdateChannelCalls).toEqual(['pre-release'])
  expect(state.checkedUpdateChannels).toEqual(['stable'])
  expect(state.updateChannel).toBe('stable')
})
test('a failed new-channel check keeps the channel that persisted successfully', async () => {
  state.desktopUpdateCheckError = new Error('pre-release feed unavailable')
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  const dialog = await openUpdaterFromMenu()
  const channel = (await within(dialog).findByRole('combobox', {
    name: 'Update channel',
  })) as HTMLSelectElement
  await waitFor(() => expect(channel.value).toBe('stable'))
  await waitFor(() => expect(state.checkedUpdateChannels).toEqual(['stable']))
  // The control stays disabled until that first check has answered.
  await waitFor(() => expect(channel.disabled).toBe(false))

  fireEvent.change(channel, { target: { value: 'pre-release' } })
  await waitFor(() => expect(state.checkedUpdateChannels).toEqual(['stable', 'pre-release']))
  await waitFor(() => expect(channel.value).toBe('pre-release'))
  await waitFor(() => expect(state.updateChannel).toBe('pre-release'))
  await waitFor(() =>
    expect(
      [...document.querySelectorAll('[data-slot="toast"]')].some((card) =>
        card.textContent?.includes('pre-release feed unavailable')
      )
    ).toBe(true)
  )
})
test('closing the shared updater restores focus to the utilities trigger', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  const trigger = utilitiesTrigger()
  const originalRects = Object.getOwnPropertyDescriptor(trigger, 'getClientRects')
  Object.defineProperty(trigger, 'getClientRects', {
    configurable: true,
    value: () => [{ width: 1, height: 1 }] as unknown as DOMRectList,
  })
  try {
    const dialog = await openUpdaterFromMenu()
    fireEvent.click(dialog.querySelector<HTMLButtonElement>('[data-slot="dialog-corner-close"]')!)
    await waitFor(() => expect(trigger === document.activeElement).toBe(true))
  } finally {
    if (originalRects) Object.defineProperty(trigger, 'getClientRects', originalRects)
    else Reflect.deleteProperty(trigger, 'getClientRects')
  }
})
test('opening the shared updater reads current native updater state', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await waitFor(() => expect(state.getDesktopUpdateCalls).toBe(1))
  await openSidebarDestination('Updates')
  expect(await screen.findByRole('dialog', { name: /Version & updates/i })).toBeTruthy()
  expect(state.getDesktopUpdateCalls).toBeGreaterThan(1)
})
