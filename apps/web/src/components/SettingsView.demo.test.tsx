import { afterEach, expect, mock, test } from 'bun:test'
import { cleanup, fireEvent, render, screen } from '../test/render'
import { createSignal, flush } from 'solid-js'
import type { DesktopServiceReport, DesktopSettings } from '../types'
import { desktopSettings } from '../test/fixtures'
afterEach(cleanup)
const realApi = await import('../api/api')
mock.module('../api/api', () => ({
  ...realApi,
  isDesktopApp: false,
}))
const { SettingsView } = await import('./SettingsView')
test('browser settings adopt a demo fixture that arrives after the view mounts', async () => {
  const [ds, setDs] = createSignal<DesktopSettings | undefined>(undefined)
  render(() => <SettingsView onSaved={() => undefined} desktopSettings={ds()} />)
  expect(
    screen.getByRole('heading', {
      name: 'Desktop settings',
    })
  ).toBeTruthy()
  setDs(desktopSettings)
  flush()
  expect(
    await screen.findByRole('heading', {
      level: 1,
      name: 'Settings',
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('tab', {
      name: 'Services',
    })
  ).toBeTruthy()
  expect(
    screen
      .getByRole('tab', {
        name: 'Readiness',
      })
      .getAttribute('aria-selected')
  ).toBe('true')
  fireEvent.click(
    screen.getByRole('tab', {
      name: 'Sources',
    })
  )
  expect(
    screen
      .getByRole('tab', {
        name: 'Sources',
      })
      .getAttribute('aria-selected')
  ).toBe('true')
  expect(
    screen
      .getByRole('tab', {
        name: 'Readiness',
      })
      .getAttribute('aria-selected')
  ).toBe('false')
})
function serviceReportWithPid(pid: number): DesktopServiceReport {
  return {
    platform: 'macos',
    supported: true,
    services: [
      {
        name: 'server',
        label: 'Cortana server',
        installed: true,
        loaded: true,
        state: 'running',
        pid,
        last_exit_status: null,
      },
      {
        name: 'embedding',
        label: 'Embedding service',
        installed: true,
        loaded: false,
        state: null,
        pid: null,
        last_exit_status: null,
      },
    ],
  }
}
test('a services poll keeps each service card and its focused control', async () => {
  const [services, setServices] = createSignal(serviceReportWithPid(101))
  render(() => (
    <SettingsView
      onSaved={() => undefined}
      desktopSettings={desktopSettings}
      initialSection="services"
      services={services()}
    />
  ))
  const restart = (await screen.findAllByRole('button', { name: 'Restart' }))[0]!
  restart.focus()
  flush()
  expect(screen.getByText(/PID 101/)).toBeTruthy()
  // Every 15-second poll replaces the report object.
  setServices(serviceReportWithPid(202))
  flush()
  expect(screen.getByText(/PID 202/)).toBeTruthy()
  expect(screen.getAllByRole('button', { name: 'Restart' })[0]).toBe(restart)
  expect(document.activeElement).toBe(restart)
})
