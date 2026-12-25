import { isActionDisabled } from './test/actionState'
import { act } from './test/act'
import { expect, spyOn, test } from 'bun:test'
import { fireEvent, render, screen, waitFor, within } from './test/render'
import { desktopSettings } from './test/fixtures'
import type { DesktopServiceReport } from './types'
import {
  App,
  ServiceHealthIndicator,
  findSystemAction,
  flushDesktopBootstrap,
  getSystemAction,
  installedServiceReport,
  openSidebarDestination,
  openSystemStatus,
  realApi,
  serviceReport,
  state,
  workSource,
} from './test/desktopAppHarness'

test('desktop shell does not present a stale service report after refresh failure', () => {
  render(() => (
    <ServiceHealthIndicator
      report={installedServiceReport}
      error="service status transport failed"
      onOpen={() => {}}
    />
  ))
  expect(screen.getByText('Services: unavailable')).toBeTruthy()
  const health = getSystemAction({
    name: 'Open service health',
  })
  expect(health.getAttribute('aria-label')).toBeTruthy()
})
test('desktop shell does not require the local embedding service for cloud embeddings', () => {
  render(() => (
    <ServiceHealthIndicator
      report={{
        ...installedServiceReport,
        services: installedServiceReport.services.map((service) =>
          service.name === 'embedding'
            ? {
                ...service,
                installed: false,
                loaded: false,
                state: null,
              }
            : service
        ),
      }}
      error=""
      embeddingRequired={false}
      onOpen={() => {}}
    />
  ))
  expect(screen.getByText('Services: core 1/1 online')).toBeTruthy()
})
test('a recovered core service no longer reports core attention', () => {
  const report = {
    ...installedServiceReport,
    services: installedServiceReport.services.map((service) =>
      service.name === 'embedding'
        ? { ...service, last_exit_status: 1, loaded: true, state: 'running' }
        : service
    ),
  }
  render(() => <ServiceHealthIndicator report={report} error="" onOpen={() => {}} />)
  // KeepAlive records the signal that stopped the previous run, so a running
  // service must not be reported as failing because of it.
  expect(screen.getByText('Services: core 2/2 online')).toBeTruthy()
})
test('a stopped core service that exited non-zero still reports core attention', () => {
  const report = {
    ...installedServiceReport,
    services: installedServiceReport.services.map((service) =>
      service.name === 'embedding'
        ? { ...service, loaded: false, state: 'not running', last_exit_status: 1 }
        : service
    ),
  }
  render(() => <ServiceHealthIndicator report={report} error="" onOpen={() => {}} />)
  expect(screen.getByText('Services: core attention')).toBeTruthy()
})
test('Services settings stay a process-health surface with no source enablement controls', async () => {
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
      name: 'Services',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Services',
      })
    ).toBeTruthy()
  )

  // Process health actions are the Services surface.
  for (const label of [/Start all/, /Stop all/, /Restart all/]) {
    expect(
      screen
        .getByRole('button', {
          name: label,
        })
        .getAttribute('type')
    ).toBe('button')
  }

  // The only switch is the desktop autostart launch preference. It controls
  // process/launch behavior rather than source enablement.
  expect(screen.getAllByRole('switch')).toHaveLength(1)
  expect(
    screen.getByRole('switch', {
      name: /Open Cortana Desktop at login/,
    })
  ).toBeTruthy()
  expect(screen.queryByRole('checkbox')).toBeNull()
  await flushDesktopBootstrap()
})
test('services settings offers an explicit safe core-service install', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.serviceInstallCalls = 0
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
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: /Install core services/,
        })
      ).toBeTruthy()
    )
    await act(async () => {
      fireEvent.click(
        screen.getByRole('button', {
          name: /Install core services/,
        })
      )
      await Promise.resolve()
    })
    await waitFor(() => expect(state.serviceInstallCalls).toBe(1))
    expect(screen.getByText('3 loaded')).toBeTruthy()
    expect(screen.getByText(/Recurring sync is opt-in/)).toBeTruthy()
    expect(
      screen.getByRole('button', {
        name: /Enable recurring sync/,
      })
    ).toBeTruthy()
  } finally {
    window.confirm = originalConfirm
  }
})
test('services settings enables recurring sync only through its explicit action', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.serviceSyncInstallCalls = 0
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
        name: 'Services',
      })
    )
    const enable = await screen.findByRole('button', {
      name: /Enable recurring sync/,
    })
    fireEvent.click(enable)
    await waitFor(() => expect(state.serviceSyncInstallCalls).toBe(1))
    expect(screen.getByText('4 loaded')).toBeTruthy()
    expect(
      screen.queryByRole('button', {
        name: /Enable recurring sync/,
      })
    ).toBeNull()
  } finally {
    window.confirm = originalConfirm
  }
})
test('services settings saves bounded recurring sync and backup intervals', async () => {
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
      name: 'Services',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Services',
      })
    ).toBeTruthy()
  )
  await waitFor(() => expect(state.scheduleGetCalls).toBe(1))
  await waitFor(() => expect(screen.getByText('Background schedule')).toBeTruthy())
  const syncInterval = await screen.findByLabelText('Sync interval (seconds)')
  fireEvent.input(syncInterval, {
    target: {
      value: '1800',
    },
  })
  fireEvent.click(
    screen.getByRole('button', {
      name: /Save schedule/,
    })
  )
  await waitFor(() => expect(state.scheduleSaveCalls).toBe(1))
  expect(state.schedule.sync_interval_seconds).toBe(1800)
  expect(state.schedule.backup_interval_seconds).toBe(86400)
})
test('services settings requires explicit apply after changing an installed schedule', async () => {
  const originalConfirm = window.confirm
  const originalServices = serviceReport.services.map((service) => ({
    ...service,
  }))
  window.confirm = () => true
  serviceReport.services = serviceReport.services.map((service) =>
    service.name === 'sync'
      ? {
          ...service,
          installed: true,
          loaded: true,
          state: 'running',
        }
      : service
  )
  state.serviceSyncInstallCalls = 0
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
        name: 'Services',
      })
    )
    const syncInterval = await screen.findByLabelText('Sync interval (seconds)')
    fireEvent.input(syncInterval, {
      target: {
        value: '1800',
      },
    })
    fireEvent.click(
      screen.getByRole('button', {
        name: /Save schedule/,
      })
    )
    const apply = await screen.findByRole('button', {
      name: /Apply recurring sync schedule/,
    })
    fireEvent.click(apply)
    await waitFor(() => expect(state.serviceSyncInstallCalls).toBe(1))
  } finally {
    window.confirm = originalConfirm
    serviceReport.services.splice(0, serviceReport.services.length, ...originalServices)
  }
})
test('services settings refuses recurring sync while settings changes are unsaved', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.serviceSyncInstallCalls = 0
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
    fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
      target: {
        value: 'Unsaved workspace',
      },
    })
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Services',
      })
    )
    const enable = await screen.findByRole('button', {
      name: /Enable recurring sync/,
    })
    fireEvent.click(enable)
    await waitFor(() =>
      expect(screen.getByText(/Save changes before enabling recurring sync/)).toBeTruthy()
    )
    expect(state.serviceSyncInstallCalls).toBe(0)
  } finally {
    window.confirm = originalConfirm
  }
})
test('service health is read only where it shows: a fresh snapshot is reused, a stale one re-read', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await waitFor(() => expect(state.getDesktopServicesCalls).toBe(1))
  openSystemStatus()
  await findSystemAction({ name: 'Open service health' })
  expect(state.getDesktopServicesCalls).toBe(1)
  fireEvent.click(screen.getByRole('button', { name: 'System status' }))
  const later = Date.now() + 16_000
  const clock = spyOn(Date, 'now').mockReturnValue(later)
  try {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 10))
    })
    expect(state.getDesktopServicesCalls).toBe(1)
    openSystemStatus()
    await waitFor(() => expect(state.getDesktopServicesCalls).toBe(2))
  } finally {
    clock.mockRestore()
  }
})
test('services settings reuses the shell service snapshot without a duplicate poll', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await waitFor(() => expect(state.getDesktopServicesCalls).toBe(1))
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
      name: 'Services',
    })
  )
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Services',
      })
    ).toBeTruthy()
  )
  expect(state.getDesktopServicesCalls).toBe(1)
})
test('services settings name the install path for services that are not installed', async () => {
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
      name: 'Services',
    })
  )
  // The shell's default report installs nothing, so every card is a
  // not-installed card: a bare "Not installed" with disabled controls left no
  // install path, so each card must name the control that changes its state.
  await waitFor(() =>
    expect(screen.getByText(/Opt-in. Use Enable recurring sync above/)).toBeTruthy()
  )
  expect(screen.getAllByText(/Use Install core services above/).length).toBeGreaterThan(0)
  expect(screen.queryByRole('button', { name: 'Start' })).toBeNull()
  expect(await screen.findByRole('button', { name: /Enable recurring sync/ })).toBeTruthy()
  expect(await screen.findByRole('button', { name: /Install core services/ })).toBeTruthy()
})
test('services settings exports a verified database backup with explicit confirmation', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.databaseBackupCalls = 0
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
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )
    const backup = screen.getByRole('button', {
      name: 'Backup database',
    })
    expect(backup.getAttribute('type')).toBe('button')
    fireEvent.click(backup)
    await waitFor(() => expect(state.databaseBackupCalls).toBe(1))
    expect(
      screen.getByText(/Verified backup exported to \/tmp\/cortana-backup\.sqlite3/)
    ).toBeTruthy()
    expect(screen.getByText(/4096 bytes/)).toBeTruthy()
  } finally {
    window.confirm = originalConfirm
  }
})
test('services settings permits restore with an installed but idle backup job and blocks running core services', async () => {
  const originalConfirm = window.confirm
  const originalServices = serviceReport.services.map((service) => ({
    ...service,
  }))
  window.confirm = () => true
  state.databaseRestoreCalls = 0
  serviceReport.services[3] = {
    ...serviceReport.services[3],
    installed: true,
    loaded: true,
    state: 'not running',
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
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )
    const restore = screen.getByRole('button', {
      name: 'Restore database',
    })
    expect(isActionDisabled(restore)).toBe(false)
    fireEvent.click(restore)
    await waitFor(() => expect(state.databaseRestoreCalls).toBe(1))
    expect(screen.getByText(/Database restored to \/tmp\/cortana-backup\.sqlite3/)).toBeTruthy()
    serviceReport.services[1] = {
      ...serviceReport.services[1],
      installed: true,
      loaded: true,
      state: 'running',
    }
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Readiness',
      })
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        isActionDisabled(
          screen.getByRole('button', {
            name: 'Restore database',
          })
        )
      ).toBe(true)
    )
    expect(state.databaseRestoreCalls).toBe(1)
  } finally {
    serviceReport.services.splice(0, serviceReport.services.length, ...originalServices)
    window.confirm = originalConfirm
  }
})
test('settings save refreshes shell service metadata immediately', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await waitFor(() => expect(state.getDesktopServicesCalls).toBe(1))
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
      value: 'Work settings',
    },
  })
  fireEvent.click(
    screen.getByRole('button', {
      name: 'Save changes',
    })
  )
  await waitFor(() => expect(state.saveSettingsCalls).toBe(1))
  await waitFor(() => expect(state.getDesktopServicesCalls).toBe(2))
})
test('successful service actions clear a stale shell service error immediately', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.serviceStatusError = null
  state.serviceRestartCalls = 0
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
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )
    state.serviceStatusError = new Error('service status transport failed')
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Refresh',
      })
    )
    await waitFor(() => expect(screen.getByText('service status transport failed')).toBeTruthy())
    await act(async () => {
      fireEvent.click(
        screen.getByRole('button', {
          name: 'Restart all',
        })
      )
      await Promise.resolve()
    })
    await waitFor(() => expect(state.serviceRestartCalls).toBe(1))
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Knowledge',
      })
    )
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    const serviceHealth = await findSystemAction({
      name: 'Open service health',
    })
    expect(serviceHealth.textContent).toContain('Services:')
    expect(serviceHealth.textContent).not.toContain('unavailable')
  } finally {
    window.confirm = originalConfirm
    state.serviceStatusError = null
  }
})
test('saving settings clears stale local service errors', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.serviceStatusError = new Error('service status transport failed')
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
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Refresh',
      })
    )
    await waitFor(() => expect(screen.getByText('service status transport failed')).toBeTruthy())
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Workspaces',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Workspaces',
        })
      ).toBeTruthy()
    )
    state.serviceStatusError = null
    fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
      target: {
        value: 'Work settings',
      },
    })
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Save changes',
      })
    )
    await waitFor(() => expect(state.saveSettingsCalls).toBe(1))
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )
    await waitFor(() => expect(screen.queryByText('service status transport failed')).toBeNull())
  } finally {
    window.confirm = originalConfirm
    state.serviceStatusError = null
  }
})
test('service activity survives leaving Settings while a native action is running', async () => {
  const originalConfirm = window.confirm
  const originalAction = state.serviceAction
  let resolveAction: ((report: DesktopServiceReport) => void) | undefined
  window.confirm = () => true
  state.serviceAction = () =>
    new Promise<DesktopServiceReport>((resolve) => {
      resolveAction = resolve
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
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: 'Restart all',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Restart all',
      })
    )
    openSystemStatus()
    await waitFor(() => expect(screen.getByText('Service: restart core services…')).toBeTruthy())
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Knowledge',
      })
    )
    openSystemStatus()
    await waitFor(() => expect(screen.getByText('Service: restart core services…')).toBeTruthy())
    resolveAction?.(installedServiceReport)
    await waitFor(() =>
      expect(screen.getByText('Service: restart core services · done')).toBeTruthy()
    )
    fireEvent.click(
      getSystemAction({
        name: 'Open service activity',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )
    expect(screen.getByText('Restart core services completed.')).toBeTruthy()
  } finally {
    state.serviceAction = originalAction
    window.confirm = originalConfirm
  }
})
test('shell restores the latest durable service activity from native status', async () => {
  const previousActivity = serviceReport.activity
  serviceReport.activity = {
    target: 'embedding',
    action: 'restart',
    status: 'failed',
    detail: 'embedding service failed to restart',
    started_at_unix_seconds: 10,
    elapsed_ms: 420,
    last_output: 'token=<redacted>',
  }
  try {
    render(() => <App />)
    openSystemStatus()
    await waitFor(() =>
      expect(screen.getByText('Service: restart embedding · failed')).toBeTruthy()
    )
    fireEvent.click(
      getSystemAction({
        name: 'Open service activity',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )
    expect(
      screen.getByText(/Restart embedding failed: embedding service failed to restart/)
    ).toBeTruthy()
  } finally {
    serviceReport.activity = previousActivity
  }
})
test('readiness activity survives leaving Settings while a scan is running', async () => {
  const originalScan = state.readinessScan
  let resolveScan:
    | ((value: Awaited<ReturnType<typeof realApi.scanDesktopReadiness>>) => void)
    | undefined
  state.readinessScan = () =>
    new Promise((resolve) => {
      resolveScan = resolve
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    openSystemStatus()
    await waitFor(() => expect(screen.getByText('Readiness: scanning…')).toBeTruthy())
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Knowledge',
      })
    )
    openSystemStatus()
    await waitFor(() => expect(screen.getByText('Readiness: scanning…')).toBeTruthy())
    await act(async () => {
      resolveScan?.({
        scanned_at_unix_seconds: 1785000000,
        platform: 'macos',
        tools_ready: true,
        core: null,
        core_error: null,
        tools: [],
      })
      await Promise.resolve()
    })
    openSystemStatus()
    await waitFor(() => expect(screen.getByText('Readiness: ready')).toBeTruthy())
    fireEvent.click(
      getSystemAction({
        name: 'Open readiness activity',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'System readiness',
        })
      ).toBeTruthy()
    )
    expect(screen.getByText(/Last checked/)).toBeTruthy()
    await flushDesktopBootstrap()
  } finally {
    state.readinessScan = originalScan
  }
})
test('failed first-launch readiness scan waits for an explicit retry', async () => {
  const originalSettings = state.settings
  const originalScan = state.readinessScan
  let calls = 0
  state.settings = {
    ...desktopSettings,
    needs_setup: true,
  }
  state.readinessScan = () => {
    calls += 1
    return Promise.reject(new Error('readiness unavailable'))
  }
  try {
    render(() => <App />)
    await waitFor(() => expect(screen.getByText('readiness unavailable')).toBeTruthy())
    await new Promise((resolve) => setTimeout(resolve, 50))
    expect(calls).toBe(1)
  } finally {
    state.settings = originalSettings
    state.readinessScan = originalScan
  }
})
test('successful first-launch readiness scan releases the scan control', async () => {
  const originalSettings = state.settings
  const originalScan = state.readinessScan
  state.settings = {
    ...desktopSettings,
    needs_setup: true,
  }
  state.readinessScan = () =>
    Promise.resolve({
      scanned_at_unix_seconds: 1785000000,
      platform: 'macos',
      tools_ready: true,
      core: null,
      core_error: null,
      tools: [],
    })
  try {
    render(() => <App />)
    await waitFor(() => expect(screen.getByText('Local tools ready')).toBeTruthy())
    const scan = await screen.findByRole('button', {
      name: 'Run again',
    })
    expect(isActionDisabled(scan)).toBe(false)
  } finally {
    state.settings = originalSettings
    state.readinessScan = originalScan
  }
})
test('embedding generation mismatch offers a confirmed desktop adoption action', async () => {
  const originalScan = state.readinessScan
  const originalConfirm = window.confirm
  let scanCalls = 0
  state.readinessScan = () => {
    scanCalls += 1
    const migrated = scanCalls > 1
    return Promise.resolve({
      scanned_at_unix_seconds: 1785000000 + scanCalls,
      platform: 'macos',
      tools_ready: true,
      core: {
        passed: migrated,
        query_mode: 'extractive',
        embedding_generation: {
          stored: migrated ? 'openai:http://127.0.0.1:6999/v1:model:256' : 'legacy:model:256',
          configured: 'openai:http://127.0.0.1:6999/v1:model:256',
        },
        checks: [
          {
            name: 'embedding-index',
            passed: migrated,
            detail: migrated ? 'index generation matches configured' : 'generation mismatch',
          },
        ],
      },
      core_error: null,
      tools: [],
    })
  }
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: 'Adopt stored generation',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Adopt stored generation',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByText('Embedding generation adopted and readiness was rescanned.')
      ).toBeTruthy()
    )
    expect(state.embeddingMigrationCalls).toEqual(['legacy:model:256'])
  } finally {
    state.readinessScan = originalScan
    window.confirm = originalConfirm
  }
})
test('embedding adoption reports a follow-up mismatch instead of claiming readiness', async () => {
  const originalScan = state.readinessScan
  const originalConfirm = window.confirm
  state.readinessScan = () =>
    Promise.resolve({
      scanned_at_unix_seconds: 1785000000,
      platform: 'macos',
      tools_ready: true,
      core: {
        passed: false,
        query_mode: 'extractive',
        embedding_generation: {
          stored: 'legacy:model:256',
          configured: 'openai:http://127.0.0.1:6999/v1:model:256',
        },
        checks: [
          {
            name: 'embedding-index',
            passed: false,
            detail: 'generation mismatch',
          },
        ],
      },
      core_error: null,
      tools: [],
    })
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: 'Adopt stored generation',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Adopt stored generation',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByText(
          'Embedding generation was adopted, but the follow-up readiness scan still reports a mismatch.'
        )
      ).toBeTruthy()
    )
  } finally {
    state.readinessScan = originalScan
    window.confirm = originalConfirm
  }
})
test('completed installers trigger one shell-owned post-install readiness scan', async () => {
  const originalConfirm = window.confirm
  state.installerJob = null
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    await waitFor(() => expect(screen.getByText('uv is not installed')).toBeTruthy())
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Install',
      })
    )
    await waitFor(() => expect(screen.getByText('Installing uv')).toBeTruthy())
    state.installerJob = {
      ...state.installerJob!,
      status: 'succeeded',
      summary: 'uv installed',
      completed_at_unix_seconds: 1785000010,
      exit_code: 0,
    }
    openSystemStatus()
    await waitFor(() => expect(screen.getByText('Readiness: ready')).toBeTruthy(), {
      timeout: 2_500,
    })
  } finally {
    state.installerJob = null
    window.confirm = originalConfirm
  }
})
const blockedReadinessScan =
  (checks: Array<{ name: string; passed: boolean; detail: string }>) =>
  (): ReturnType<typeof realApi.scanDesktopReadiness> =>
    Promise.resolve({
      scanned_at_unix_seconds: 1785000000,
      platform: 'macos',
      tools_ready: true,
      core: {
        passed: false,
        query_mode: 'extractive',
        embedding_generation: { stored: 'demo-v1', configured: 'demo-v1' },
        checks,
      },
      core_error: null,
      tools: [],
    })
test('readiness labels failed checks in sentence case and explains a block with no failed check', async () => {
  const originalScan = state.readinessScan
  try {
    state.readinessScan = blockedReadinessScan([
      {
        name: 'api-health',
        passed: false,
        detail: 'Local API did not respond.',
      },
      {
        name: 'embedding-health',
        passed: true,
        detail: 'Embedding runtime is ready.',
      },
    ])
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    await waitFor(() => expect(screen.getByText('Local API did not respond.')).toBeTruthy())
    expect(screen.getAllByText('API health').length).toBe(2)
    expect(screen.getByText('Embedding health')).toBeTruthy()
    expect(screen.queryByText('Api Health')).toBeNull()
    expect(screen.getByText(/Readiness is blocked by:/).textContent).toContain(
      'Readiness is blocked by: API health. Review the failed check details'
    )

    state.readinessScan = blockedReadinessScan([
      { name: 'api-health', passed: true, detail: 'Local API is ready.' },
    ])
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Run again',
      })
    )
    await waitFor(() => expect(screen.getByText('Local API is ready.')).toBeTruthy())
    expect(screen.getByText('Readiness blocked with no failed check. Rescan.')).toBeTruthy()
    expect(screen.queryByText(/unknown runtime check/)).toBeNull()
  } finally {
    state.readinessScan = originalScan
  }
})
test('a cancelled installer job shows the neutral chip instead of Failed', async () => {
  const originalConfirm = window.confirm
  state.installerJob = null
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    await waitFor(() => expect(screen.getByText('uv is not installed')).toBeTruthy())
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Install',
      })
    )
    await waitFor(() => expect(screen.getByText('Installing uv')).toBeTruthy())
    state.installerJob = {
      ...state.installerJob!,
      status: 'cancelled',
      completed_at_unix_seconds: 1785000010,
    }
    await waitFor(() => expect(screen.getByText('Status: cancelled')).toBeTruthy(), {
      timeout: 2_500,
    })
    const job = screen.getByText('Installing uv').closest('[role="status"]') as HTMLElement
    expect(within(job).getByRole('img', { name: 'Cancelled' })).toBeTruthy()
    expect(within(job).queryByRole('img', { name: 'Failed' })).toBeNull()
  } finally {
    state.installerJob = null
    window.confirm = originalConfirm
  }
})
test('local embedding readiness explains the approval-gated runtime installer', async () => {
  const originalConfirm = window.confirm
  const originalScan = state.readinessScan
  let confirmation = ''
  state.readinessScan = () =>
    Promise.resolve({
      scanned_at_unix_seconds: 1785000000,
      platform: 'macos',
      tools_ready: false,
      core: null,
      core_error: null,
      tools: [
        {
          id: 'embedding-runtime',
          label: 'Local embedding runtime',
          required: true,
          available: false,
          path: null,
          version: null,
          install_supported: true,
          detail: 'Install the text-embeddings-inference runtime with Homebrew.',
        },
      ],
    })
  window.confirm = (message) => {
    confirmation = message ?? ''
    return false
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    await waitFor(() => expect(screen.getByText(/text-embeddings-inference runtime/)).toBeTruthy())
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Install',
      })
    )
    expect(confirmation).toContain('text-embeddings-inference runtime with Homebrew')
    expect(state.installerJob).toBeNull()
  } finally {
    state.readinessScan = originalScan
    window.confirm = originalConfirm
  }
})
test('connector environment install requires explicit approval from readiness', async () => {
  const originalConfirm = window.confirm
  const originalScan = state.readinessScan
  let confirmation = ''
  state.readinessScan = () =>
    Promise.resolve({
      scanned_at_unix_seconds: 1785000000,
      platform: 'macos',
      tools_ready: false,
      core: null,
      core_error: null,
      tools: [
        {
          id: 'connectors',
          label: 'Connector environment',
          required: true,
          available: false,
          path: null,
          version: null,
          install_supported: true,
          detail: 'Install from System readiness to enable connectors.',
        },
      ],
    })
  state.installerJob = null
  window.confirm = (message) => {
    confirmation = message ?? ''
    return true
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    await waitFor(() => expect(screen.getByText('Connector environment')).toBeTruthy())
    // First-run connector installs are approval-gated: the Install action
    // must be offered instead of starting automatically.
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Install',
      })
    )
    expect(confirmation).toContain('per-user connector environment')
    await waitFor(() => expect(screen.getByText('Installing connectors')).toBeTruthy())
    const installerJob = state.installerJob as {
      tool: string
    } | null
    expect(installerJob?.tool).toBe('connectors')
  } finally {
    state.readinessScan = originalScan
    window.confirm = originalConfirm
    state.installerJob = null
  }
})
test('missing connector readiness exposes an approval-gated installer', async () => {
  const originalConfirm = window.confirm
  const originalScan = state.readinessScan
  let confirmation = ''
  state.readinessScan = () =>
    Promise.resolve({
      scanned_at_unix_seconds: 1785000000,
      platform: 'macos',
      tools_ready: false,
      core: null,
      core_error: null,
      tools: [
        {
          id: 'connectors',
          label: 'Connector environment',
          required: true,
          available: false,
          path: null,
          version: null,
          install_supported: true,
          detail: 'Install the bundled connector environment after explicit approval.',
        },
      ],
    })
  state.installerJob = null
  window.confirm = (message) => {
    confirmation = message ?? ''
    return false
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    await waitFor(() =>
      expect(screen.getByText(/bundled connector environment after explicit approval/)).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Install',
      })
    )
    expect(confirmation).toContain('per-user connector environment')
    expect(state.installerJob).toBeNull()
  } finally {
    state.readinessScan = originalScan
    window.confirm = originalConfirm
    state.installerJob = null
  }
})
test('installer progress survives settings section changes', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.installerJob = null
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
      screen.getByRole('button', {
        name: 'Run readiness scan',
      })
    )
    await waitFor(() => expect(screen.getByText('uv is not installed')).toBeTruthy())
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Install',
      })
    )
    await waitFor(() => expect(screen.getByText('Installing uv')).toBeTruthy())
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Readiness',
      })
    )
    await waitFor(() => expect(screen.getByText('Installing uv')).toBeTruthy())
    expect(screen.getByText('Status: running')).toBeTruthy()

    // The shell owns the installer snapshot, so leaving Settings does not
    // discard progress or stop native status polling.
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Knowledge',
      })
    )
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    openSystemStatus()
    expect(screen.getByText('Install: uv · running')).toBeTruthy()
    fireEvent.click(
      getSystemAction({
        name: 'Open installer status for uv',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    await waitFor(() => expect(screen.getByText('Installing uv')).toBeTruthy())
  } finally {
    window.confirm = originalConfirm
    state.installerJob = null
  }
})
test('saving settings with restart_required triggers a background restart and clears the notice on success', async () => {
  const originalSettings = state.settings
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.settings = {
    ...desktopSettings,
    restart_required: true,
    embedding: {
      ...desktopSettings.embedding,
      provider: 'local',
      model: 'qwen/Qwen3-Embedding-0.6B',
      base_url: 'http://127.0.0.1:6999/v1',
    },
  }
  state.serviceRestartCalls = 0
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
    fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
      target: {
        value: 'Alpha',
      },
    })
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Save changes',
      })
    )
    await waitFor(() => expect(state.saveSettingsCalls).toBe(1))
    await waitFor(() => expect(state.serviceRestartCalls).toBe(1))
    await waitFor(() =>
      expect(screen.queryByText('A service restart is still required.')).toBeNull()
    )
    await flushDesktopBootstrap()
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
    state.serviceRestartCalls = 0
  }
})
test('successful aggregate restart clears the saved-settings notice', async () => {
  const originalConfirm = window.confirm
  const originalSettings = state.settings
  window.confirm = () => true
  state.settings = {
    ...originalSettings,
    restart_required: true,
  }
  state.serviceRestartCalls = 0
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
    expect(screen.getByText('A service restart is still required.')).toBeTruthy()
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Open services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )
    await act(async () => {
      fireEvent.click(
        screen.getByRole('button', {
          name: 'Restart all',
        })
      )
      await Promise.resolve()
    })
    await waitFor(() => expect(state.serviceRestartCalls).toBe(1))
    expect(screen.queryByText('A service restart is still required.')).toBeNull()
  } finally {
    state.settings = originalSettings
    window.confirm = originalConfirm
  }
})
test('a failed background restart after saving names the failure and offers recovery', async () => {
  const originalConfirm = window.confirm
  const originalSettings = state.settings
  const originalServiceAction = state.serviceAction
  window.confirm = () => true
  state.serviceRestartCalls = 0
  state.settings = {
    ...desktopSettings,
    restart_required: true,
    embedding: {
      ...desktopSettings.embedding,
      provider: 'local',
      model: 'qwen/Qwen3-Embedding-0.6B',
      base_url: 'http://127.0.0.1:6999/v1',
    },
  }
  state.serviceAction = () => Promise.reject(new Error('embedding service failed to restart'))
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
    fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
      target: {
        value: 'Alpha',
      },
    })
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Save changes',
      })
    )

    // The failure is named instead of claiming the services are restarting.
    await waitFor(() => expect(state.serviceRestartCalls).toBe(1))
    await waitFor(() =>
      expect(
        screen.getByText(/Settings saved, but the service restart failed: embedding service failed/)
      ).toBeTruthy()
    )
    expect(
      screen.queryByText('Settings saved. Affected services are restarting in the background.')
    ).toBeNull()
    expect(screen.getByText(/the service restart failed/).closest('[role="status"]')).toBeTruthy()
    const openServices = screen.getByRole('button', {
      name: 'Open services',
    })
    expect(openServices).toBeTruthy()
    fireEvent.click(openServices)
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Services',
        })
      ).toBeTruthy()
    )

    // Retry restart recovers once the native action succeeds again.
    state.serviceAction = () => Promise.resolve(installedServiceReport)
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Retry restart',
      })
    )
    await waitFor(() => expect(state.serviceRestartCalls).toBe(2))
    await waitFor(() => expect(screen.queryByText(/service restart failed/)).toBeNull())
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
    state.serviceAction = originalServiceAction
    state.serviceRestartCalls = 0
  }
})
test('a failed source toggle restart is reported with a manual recovery path', async () => {
  const originalConfirm = window.confirm
  const originalSettings = state.settings
  const originalServiceAction = state.serviceAction
  const originalApplySettingsUpdate = state.applySettingsUpdate
  window.confirm = () => true
  state.applySettingsUpdate = true
  state.serviceRestartCalls = 0
  state.settings = {
    ...desktopSettings,
    restart_required: true,
    sources: [
      {
        ...workSource,
        enabled: false,
      },
    ],
  }
  state.serviceAction = () => Promise.reject(new Error('sync service failed to restart'))
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    const toggle = await screen.findByRole('switch', {
      name: 'Enable work-code',
    })
    fireEvent.click(toggle)

    // The toggle save reports restart_required, so the shell restarts the
    // affected services in the background and names the failure on error.
    await waitFor(() => expect(state.saveSettingsCalls).toBe(1))
    await waitFor(() => expect(state.serviceRestartCalls).toBe(1))
    await waitFor(() =>
      expect(
        screen.getByText(
          /Source setting saved, but the service restart failed \(sync service failed to restart\)/
        )
      ).toBeTruthy()
    )
    // The status bar keeps the failed activity visible and links to Services.
    expect(
      getSystemAction({
        name: 'Open service activity',
      })
    ).toBeTruthy()
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
    state.serviceAction = originalServiceAction
    state.applySettingsUpdate = originalApplySettingsUpdate
    state.serviceRestartCalls = 0
  }
})
test('services settings keeps repair available for a partial core install', async () => {
  const original = serviceReport.services.map((service) => ({
    ...service,
  }))
  serviceReport.services[0] = {
    ...serviceReport.services[0],
    installed: true,
    loaded: true,
    state: 'running',
  }
  serviceReport.services[1] = {
    ...serviceReport.services[1],
    installed: true,
    loaded: true,
    state: 'running',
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
        name: 'Services',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole('button', {
          name: /Install core services/,
        })
      ).toBeTruthy()
    )
  } finally {
    serviceReport.services.splice(0, serviceReport.services.length, ...original)
  }
})
test('services settings surfaces a non-zero last exit as a failed service', async () => {
  const original = serviceReport.services[1]
  serviceReport.services[1] = {
    ...original,
    installed: true,
    loaded: true,
    state: 'exited',
    last_exit_status: 1,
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
        name: 'Services',
      })
    )
    await waitFor(() => expect(screen.getByText(/last exit 1/)).toBeTruthy())
    expect(screen.getByText(/exited/)).toBeTruthy()
  } finally {
    serviceReport.services[1] = original
  }
})
test('services settings disables aggregate actions when the platform backend is unavailable', async () => {
  const originalSupported = serviceReport.supported
  serviceReport.supported = false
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
        name: 'Services',
      })
    )
    await waitFor(() => expect(screen.getByText(/not supported on macos/)).toBeTruthy())
    for (const label of ['Start all', 'Stop all', 'Restart all']) {
      expect(
        isActionDisabled(
          screen.getByRole('button', {
            name: label,
          })
        )
      ).toBe(true)
    }
  } finally {
    serviceReport.supported = originalSupported
  }
})
test('a save that restarts services refreshes the shell snapshots once', async () => {
  const originalSettings = state.settings
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.settings = { ...desktopSettings, restart_required: true }
  state.serviceRestartCalls = 0
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
    await openSidebarDestination('Settings')
    await waitFor(() =>
      expect(screen.getByRole('heading', { level: 1, name: 'Settings' })).toBeTruthy()
    )
    fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
    fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
      target: { value: 'Alpha' },
    })
    await flushDesktopBootstrap()
    const services = state.getDesktopServicesCalls
    const statuses = state.statusCalls
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }))
    await waitFor(() => expect(state.serviceRestartCalls).toBe(1))
    await waitFor(() =>
      expect(screen.queryByText('A service restart is still required.')).toBeNull()
    )
    await flushDesktopBootstrap()
    // The save reports onSaved once; the restart that follows only clears its flag.
    expect(state.getDesktopServicesCalls - services).toBe(1)
    expect(state.statusCalls - statuses).toBe(1)
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
    state.serviceRestartCalls = 0
  }
})
