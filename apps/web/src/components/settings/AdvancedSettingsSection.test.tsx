import { afterEach, beforeEach, expect, mock, test } from 'bun:test'
import userEvent from '@testing-library/user-event'
import { cleanup, screen, waitFor } from '../../test/render'
import { renderWithToaster as render } from '../../test/toast'
import { desktopSettings } from '../../test/fixtures'
import type { DesktopVaultExport } from '../../types'

afterEach(cleanup)

const running: DesktopVaultExport = {
  id: 'vault-1',
  status: 'running',
  phase: 'documents',
  workspaces: ['work', 'personal'],
  output: '/Users/you/Documents/vault',
  dry_run: true,
  documents_completed: 0,
  files_written: 0,
  started_at_unix_seconds: 1785000000,
  completed_at_unix_seconds: null,
  report: null,
  error: null,
}
const reads: Array<() => Promise<DesktopVaultExport>> = []
beforeEach(() => {
  reads.length = 0
})
const apiDouble = {
  ...(await import('../../api/settingsApi')),
  startDesktopVaultExport: () => Promise.resolve(running),
  getDesktopVaultExport: () => reads.shift()!(),
  cancelDesktopVaultExport: () => Promise.reject(new Error('Cancellation was refused')),
}
mock.module('../../api/settingsApi', () => apiDouble)
const { AdvancedSettingsSection } = await import('./AdvancedSettingsSection')
const { SettingsConfirmProvider } = await import('./SettingsConfirm')

function renderAdvanced() {
  render(() => (
    <SettingsConfirmProvider>
      <AdvancedSettingsSection settings={desktopSettings} update={() => {}} dirty={false} />
    </SettingsConfirmProvider>
  ))
  return userEvent.setup()
}

test('a vault export is followed to its end after one status read fails', async () => {
  reads.push(
    () => Promise.reject(new Error('Vault status unavailable')),
    () => Promise.resolve({ ...running, status: 'cancelled' })
  )
  const user = renderAdvanced()
  await user.click(screen.getByRole('button', { name: /Preview/ }))
  await waitFor(() => expect(reads).toHaveLength(0), { timeout: 3000 })
  await waitFor(() => expect(screen.queryByRole('button', { name: /Cancel/ })).toBeNull())
})

test('a vault export the desktop no longer knows stops counting as running', async () => {
  reads.push(() => Promise.reject(new Error('vault export job was not found')))
  const user = renderAdvanced()
  await user.click(screen.getByRole('button', { name: /Preview/ }))
  await waitFor(() => expect(reads).toHaveLength(0), { timeout: 3000 })
  await waitFor(() => expect(screen.queryByRole('button', { name: /Cancel/ })).toBeNull())
})

test('a vault export whose status keeps failing is asked less and less often', async () => {
  const asked: number[] = []
  const failing = () => {
    asked.push(performance.now())
    return Promise.reject(new Error('Vault status unavailable'))
  }
  reads.push(failing, failing, failing, () =>
    Promise.resolve({ ...running, status: 'cancelled' as const })
  )
  const user = renderAdvanced()
  await user.click(screen.getByRole('button', { name: /Preview/ }))
  await waitFor(() => expect(asked).toHaveLength(3), { timeout: 4000 })
  expect(asked[1] - asked[0]).toBeGreaterThan(450)
  expect(asked[2] - asked[1]).toBeGreaterThan(900)
  await waitFor(() => expect(screen.queryByRole('button', { name: /Cancel/ })).toBeNull(), {
    timeout: 3000,
  })
})

test('a refused cancellation stays on screen while the export goes on', async () => {
  const read = Promise.withResolvers<DesktopVaultExport>()
  let nextRead = false
  reads.push(
    () => read.promise,
    () => {
      nextRead = true
      return new Promise(() => {})
    }
  )
  const user = renderAdvanced()
  await user.click(screen.getByRole('button', { name: /Preview/ }))
  await waitFor(() => expect(reads).toHaveLength(1), { timeout: 3000 })
  await user.click(screen.getByRole('button', { name: /Cancel/ }))
  await screen.findAllByText('Cancellation was refused')
  read.resolve({ ...running, documents_completed: 1 })
  await waitFor(() => expect(nextRead).toBe(true), { timeout: 3000 })
  expect(screen.queryAllByText('Cancellation was refused')).not.toHaveLength(0)
})
