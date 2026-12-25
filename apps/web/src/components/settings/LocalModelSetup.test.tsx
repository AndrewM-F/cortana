import { afterEach, beforeEach, expect, mock, test } from 'bun:test'
import { flush } from 'solid-js'
import userEvent from '@testing-library/user-event'
import { cleanup, screen, waitFor } from '../../test/render'
import { renderWithToaster as render } from '../../test/toast'
import type { DesktopInstallJob } from '../../types'

const choice = (model_id: string, runtime: string) => ({
  model_id,
  quantization: 'q8',
  runtime,
  backend: 'cpu',
  license: { id: 'Apache-2.0', url: 'https://example.test/license', requires_acceptance: false },
})
const report = {
  catalog_digest: 'catalog',
  data_directory_fingerprint: 'directory',
  hardware: { cpu: { model: 'Test CPU' }, memory: { available_bytes: null } },
  stacks: [
    {
      embedding: choice('test/embedding', 'llama-cpp'),
      reranker: choice('test/reranker', 'sentence-transformers'),
      download_bytes: 1048576,
      ram_bytes: 1048576,
    },
  ],
  cpu_fallback: { stack: null },
}
const job = (status: DesktopInstallJob['status']): DesktopInstallJob => ({
  id: 'download-1',
  tool: 'model',
  status,
  summary: `Download ${status}`,
  log: '',
  started_at_unix_seconds: 1785000000,
  completed_at_unix_seconds: null,
  exit_code: null,
  retryable: false,
})
let status: DesktopInstallJob['status'] = 'running'
let activation = Promise.resolve()
const cancelled: string[] = []
/** Status reads that fail before the next one answers. */
let failedReads: string[] = []
beforeEach(() => {
  status = 'succeeded'
  activation = Promise.resolve()
  cancelled.length = 0
  failedReads = []
})
afterEach(cleanup)
const apiDouble = {
  ...(await import('../../api/settingsApi')),
  ...(await import('../../api/api')),
  invokeDesktop: async (command: string) => {
    if (command === 'desktop_model_setup_plan') return report
    if (command === 'desktop_native_runtime_status')
      return { installation: { executable_available: true } }
    if (command === 'desktop_model_activate') await activation
    return { plan_digest: 'plan' }
  },
  invokeDesktopInstallerJob: () => Promise.resolve(job(status)),
  getDesktopInstaller: () => {
    const failure = failedReads.shift()
    return failure ? Promise.reject(new Error(failure)) : Promise.resolve(job(status))
  },
  cancelDesktopInstaller: (id: string) => {
    cancelled.push(id)
    status = 'cancelled'
    return Promise.resolve(job('cancelling'))
  },
}
mock.module('../../api/api', () => apiDouble)
mock.module('../../api/settingsApi', () => apiDouble)
const { default: LocalModelSetup } = await import('./LocalModelSetup')
const { SettingsConfirmProvider } = await import('./SettingsConfirm')

function renderSetup(onActivated = () => Promise.resolve()) {
  const view = render(() => (
    <SettingsConfirmProvider>
      <LocalModelSetup dirty={false} onActivated={onActivated} onOpenServices={() => {}} />
    </SettingsConfirmProvider>
  ))
  return { user: userEvent.setup(), view }
}
type User = ReturnType<typeof userEvent.setup>
async function install(user: User) {
  await user.click(screen.getByRole('button', { name: 'Check recommended models' }))
  await user.click(await screen.findByRole('button', { name: 'Install selected pair' }))
  await user.click(await screen.findByRole('button', { name: 'Continue' }))
}

test('a failed install does not keep saying that it is still working', async () => {
  status = 'failed'
  const { user } = renderSetup()
  await install(user)
  await waitFor(() => expect(screen.getAllByText('Download failed').length).toBeGreaterThan(0))
  expect(screen.queryByText(/Preparing the Python/)).toBeNull()
})

test('declining the activation does not keep saying that it is being checked', async () => {
  const { user } = renderSetup()
  await install(user)
  await user.click(await screen.findByRole('button', { name: 'Activate local models' }))
  await user.click(await screen.findByRole('button', { name: 'Cancel' }))
  await waitFor(() => expect(screen.queryByText(/Checking the installed pair/)).toBeNull())
})

test('an activation that ends after the section closed still refreshes the settings', async () => {
  const pending = Promise.withResolvers<void>()
  activation = pending.promise
  let refreshed = 0
  const { user, view } = renderSetup(() => {
    refreshed += 1
    return Promise.resolve()
  })
  await install(user)
  await user.click(await screen.findByRole('button', { name: 'Activate local models' }))
  await user.click(await screen.findByRole('button', { name: 'Continue' }))
  await new Promise((resolve) => setTimeout(resolve, 20))
  view.unmount()
  flush()
  pending.resolve()
  await waitFor(() => expect(refreshed).toBe(1))
})

test('a download left running can be followed and cancelled when the section opens again', async () => {
  status = 'running'
  const { user, view } = renderSetup()
  await install(user)
  await screen.findByRole('button', { name: 'Cancel current job' })
  view.unmount()
  flush()
  const again = renderSetup()
  await again.user.click(await screen.findByRole('button', { name: 'Cancel current job' }))
  expect(cancelled).toEqual(['download-1'])
  await waitFor(
    () => expect(screen.queryByRole('button', { name: 'Cancel current job' })).toBeNull(),
    { timeout: 3000 }
  )
})

test('a resumed download can still be cancelled after its status could not be read once', async () => {
  status = 'running'
  const { user, view } = renderSetup()
  await install(user)
  await screen.findByRole('button', { name: 'Cancel current job' })
  view.unmount()
  flush()
  failedReads = ['Desktop command timed out']
  const again = renderSetup()
  await waitFor(() => expect(failedReads).toEqual([]), { timeout: 3000 })
  await new Promise((resolve) => setTimeout(resolve, 20))
  await again.user.click(await screen.findByRole('button', { name: 'Cancel current job' }))
  expect(cancelled).toEqual(['download-1'])
  await waitFor(
    () => expect(screen.queryByRole('button', { name: 'Cancel current job' })).toBeNull(),
    { timeout: 4000 }
  )
})

test('an installation the desktop no longer knows stops being followed', async () => {
  status = 'running'
  const { user } = renderSetup()
  await install(user)
  await screen.findByRole('button', { name: 'Cancel current job' })
  failedReads = ['installation job was not found']
  await waitFor(
    () => expect(screen.queryByRole('button', { name: 'Cancel current job' })).toBeNull(),
    { timeout: 3000 }
  )
  expect(
    screen.getByRole<HTMLButtonElement>('button', { name: 'Check recommended models' }).disabled
  ).toBe(false)
})
