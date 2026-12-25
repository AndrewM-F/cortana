import { isActionDisabled } from './test/actionState'
import { act } from './test/act'
import { expect, test } from 'bun:test'
import { fireEvent, render, screen, waitFor, within } from './test/render'
import userEvent from '@testing-library/user-event'
import { shortcutLabel } from './shortcuts'
import {
  clearWorkspaceThemePreference,
  resolveWorkspaceTheme,
} from './preferences/workspaceThemePreference'
import { desktopAuditEvents, desktopSettings, runtimeAuditEvents } from './test/fixtures'
import type { AuditEvent, DesktopSettings, DesktopSettingsUpdate, SourceSettings } from './types'
import {
  App,
  SettingsView,
  buildImportedSettings,
  continueConfirmation,
  findSystemAction,
  flushDesktopBootstrap,
  getSystemAction,
  openSidebarDestination,
  saveSettingsBehindConfirmation,
  state,
  updatesButtonName,
  workSource,
} from './test/desktopAppHarness'

test('shadcn settings compose generated source controls', async () => {
  const sourceSettings = {
    ...desktopSettings,
    sources: [workSource],
  }
  render(() => (
    <SettingsView
      desktopSettings={sourceSettings}
      initialSection="sources"
      onSaved={() => undefined}
    />
  ))
  fireEvent.click(
    await screen.findByRole('button', {
      name: /Advanced source settings/,
    })
  )
  expect(document.querySelector('[data-slot="input"]')).toBeTruthy()
  expect(screen.getAllByRole('combobox').length).toBeGreaterThan(0)
  expect(document.querySelector('[role="switch"]')).toBeTruthy()
  expect(document.querySelectorAll('button').length).toBeGreaterThan(0)
  expect(
    screen.getByRole('button', {
      name: `Remove ${workSource.name}`,
    })
  ).toBeTruthy()
})
test('shadcn settings keep configured secrets write-only', async () => {
  const tokenEnv = 'CORTANA_AGENT_TOKEN'
  const accessSettings: DesktopSettings = {
    ...desktopSettings,
    auth_principals: [
      {
        principal: 'desktop-agent',
        token_env: tokenEnv,
        scopes: ['query'],
        acl: ['work'],
      },
    ],
    secrets: [
      {
        name: tokenEnv,
        configured: true,
        source: 'secret-file',
      },
    ],
  }
  render(() => (
    <SettingsView
      desktopSettings={accessSettings}
      initialSection="access"
      onSaved={() => undefined}
    />
  ))
  // The access section is a lazy chunk; wait for it before querying.
  await screen.findByLabelText('Principal name')
  const secretInputs = Array.from(
    document.querySelectorAll<HTMLInputElement>('input[type="password"]')
  )
  expect(secretInputs.length).toBeGreaterThan(0)
  expect(secretInputs.every((input) => input.value === '')).toBe(true)
  expect(
    secretInputs.every((input) => input.getAttribute('data-slot') === 'input-group-input')
  ).toBe(true)
})
test('source token clear lives inside the field and goes with it when disabled', async () => {
  const slackSource: SourceSettings = {
    ...workSource,
    name: 'team-slack',
    kind: 'slack',
    token_env: 'CORTANA_SLACK_TOKEN',
  }
  const bare: SourceSettings = { ...slackSource, name: 'bare-slack', token_env: null }
  render(() => (
    <SettingsView
      desktopSettings={{
        ...desktopSettings,
        sources: [slackSource, bare],
        secrets: [{ name: 'CORTANA_SLACK_TOKEN', configured: true, source: 'secret-file' }],
      }}
      initialSection="sources"
      onSaved={() => undefined}
    />
  ))
  for (const button of await screen.findAllByRole('button', { name: /Advanced source settings/ })) {
    fireEvent.click(button)
  }
  const inputs = (await screen.findAllByLabelText('New token')) as HTMLInputElement[]
  expect(inputs).toHaveLength(2)
  const [configured, unset] = inputs
  expect(configured!.closest('[data-slot="input-group"]')).toBe(
    screen.getByRole('button', { name: 'Clear stored token' }).closest('[data-slot="input-group"]')
  )
  expect(configured!.disabled).toBe(false)
  expect(unset!.disabled).toBe(true)
  expect(screen.getAllByRole('button', { name: 'Clear stored token' })).toHaveLength(1)
})
test('lazy provider controls keep generated field labels and help associated', async () => {
  const providerSettings: DesktopSettings = {
    ...desktopSettings,
    embedding: {
      ...desktopSettings.embedding,
      provider: 'local',
      model: 'Qwen/Qwen3-Embedding-0.6B',
      api_key_env: 'CORTANA_PROVIDER_API_KEY',
    },
  }
  render(() => (
    <SettingsView
      desktopSettings={providerSettings}
      initialSection="embedding"
      onSaved={() => undefined}
    />
  ))
  const model = await screen.findByRole('combobox', {
    name: /Model catalog/,
  })
  const modelLabel = screen.getByText('Model', {
    selector: 'label',
  }) as HTMLLabelElement
  expect(modelLabel.htmlFor).toBe(model.id)
  const secret = await screen.findByLabelText('New API key')
  const secretLabel = screen.getByText('New API key', {
    selector: 'label',
  }) as HTMLLabelElement
  const secretHint = screen.getByText('write-only; leave blank to keep existing')
  expect(secretLabel.htmlFor).toBe(secret.id)
  expect(secret.getAttribute('aria-describedby')?.split(' ')).toContain(secretHint.id)
}, 20_000)
test('shadcn disabled source switch keeps its assignment explanation', async () => {
  const unassignedSource = {
    ...workSource,
    name: 'legacy-source',
    project: 'legacy',
    enabled: false,
  }
  render(() => (
    <SettingsView
      desktopSettings={{
        ...desktopSettings,
        sources: [unassignedSource],
      }}
      initialSection="sources"
      onSaved={() => undefined}
    />
  ))
  expect(
    (
      await screen.findByRole('switch', {
        name: /^Enable legacy-source/,
      })
    ).getAttribute('title')
  ).toBe('Assign this source to a workspace before enabling it')
})
test('a source without a workspace requires an explicit assignment instead of selecting the first workspace', async () => {
  render(() => (
    <SettingsView
      desktopSettings={{
        ...desktopSettings,
        sources: [{ ...workSource, name: 'unscoped-source', project: '', enabled: false }],
      }}
      initialSection="sources"
      onSaved={() => undefined}
    />
  ))
  fireEvent.click(await screen.findByRole('tab', { name: /Needs assignment/ }))
  const workspace = (await screen.findByRole('combobox', {
    name: 'Workspace for unscoped-source',
  })) as HTMLSelectElement
  await waitFor(() => expect(workspace.value).toBe(''))
  expect(workspace.selectedOptions[0]?.textContent).toBe('Choose a workspace')
  expect(workspace.selectedOptions[0]?.disabled).toBe(true)
})
test('secret replacement after a confirmed clear submits the replacement instead of a clear', async () => {
  const originalConfirm = window.confirm
  const tokenEnv = 'CORTANA_AGENT_TOKEN'
  window.confirm = () => true
  state.lastSettingsUpdate = null
  try {
    render(() => (
      <SettingsView
        desktopSettings={{
          ...desktopSettings,
          auth_principals: [
            {
              principal: 'desktop-agent',
              token_env: tokenEnv,
              scopes: ['query'],
              acl: ['work'],
            },
          ],
          secrets: [
            {
              name: tokenEnv,
              configured: true,
              source: 'secret-file',
            },
          ],
        }}
        initialSection="access"
        onSaved={() => undefined}
      />
    ))
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Clear stored token',
      })
    )
    fireEvent.input(screen.getByLabelText('New bearer token'), {
      target: {
        value: 'replacement-token',
      },
    })
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Save changes',
      })
    )
    await waitFor(() => expect(state.lastSettingsUpdate).not.toBeNull())
    const savedUpdate = state.lastSettingsUpdate as DesktopSettingsUpdate | null
    expect(savedUpdate?.secrets).toEqual([
      {
        name: tokenEnv,
        value: 'replacement-token',
      },
    ])
  } finally {
    window.confirm = originalConfirm
  }
})
test('cancelling principal removal leaves the access draft unchanged', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => false
  try {
    render(() => (
      <SettingsView
        desktopSettings={{
          ...desktopSettings,
          auth_principals: [
            {
              principal: 'desktop-agent',
              token_env: 'CORTANA_AGENT_TOKEN',
              scopes: ['query'],
              acl: ['work'],
            },
          ],
        }}
        initialSection="access"
        onSaved={() => undefined}
      />
    ))
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Remove desktop-agent',
      })
    )
    expect(screen.getByDisplayValue('desktop-agent')).toBeTruthy()
    expect(
      isActionDisabled(
        screen.getByRole('button', {
          name: 'Save changes',
        }) as HTMLButtonElement
      )
    ).toBe(true)
  } finally {
    window.confirm = originalConfirm
  }
})
test('desktop settings navigation opens the audit trail and renders both event sources', async () => {
  render(() => <App />)

  // Desktop chrome: version and updates shortcut live in the footer.
  await waitFor(() =>
    expect(
      getSystemAction({
        name: updatesButtonName,
      })
    ).toBeTruthy()
  )

  // Rail navigation into the settings view.
  await openSidebarDestination('Settings')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Settings',
      })
    ).toBeTruthy()
  )
  expect(screen.getByText('Control plane')).toBeTruthy()
  const save = screen.getByRole('button', {
    name: 'Save changes',
  })
  expect(save).toBeTruthy()
  expect(isActionDisabled(save)).toBe(true)
  fireEvent.submit(document.getElementById('settings-form')!)
  expect(state.saveSettingsCalls).toBe(0)

  // Section navigation into the audit trail.
  fireEvent.click(
    screen.getByRole('tab', {
      name: 'Audit',
    })
  )
  await waitFor(() => expect(screen.getByText('2 runtime · 1 Desktop events')).toBeTruthy())
  expect(state.saveSettingsCalls).toBe(0)
  expect(screen.getByText('Runtime retrieval')).toBeTruthy()
  expect(screen.getByText('Desktop actions')).toBeTruthy()
  // The outcome is stated in words by the shared status chip, not by colour alone.
  expect(screen.getByText('memory.export').closest('[data-slot="card"]')?.textContent).toContain(
    'Succeeded'
  )
  expect(screen.getByText('brain_documents').closest('[data-slot="card"]')?.textContent).toContain(
    'Failed'
  )
  expect(screen.getByText('settings_saved')).toBeTruthy()

  // Refreshing keeps the audit list stable.
  fireEvent.click(
    screen.getByRole('button', {
      name: /Refresh/,
    })
  )
  await waitFor(() => expect(screen.getByText('2 runtime · 1 Desktop events')).toBeTruthy())
})
test('audit trail reports a failure shared by both event sources once', async () => {
  state.auditError = new Error('Audit is available in Cortana Desktop')
  render(() => <App />)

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
      name: 'Audit',
    })
  )
  const alert = await waitFor(() =>
    screen.getByText((_, element) =>
      Boolean(
        element?.matches('[role="alert"]') &&
        element.textContent?.includes('Audit is available in Cortana Desktop')
      )
    )
  )
  expect(alert.textContent?.match(/Audit is available in Cortana Desktop/g)).toHaveLength(1)
})
test('audit trail export downloads exactly the loaded redacted events as JSON', async () => {
  // Capture the browser download plumbing instead of letting happy-dom resolve
  // blob URLs, so the payload, filename, and cleanup are all observable.
  const originalCreateObjectURL = URL.createObjectURL
  const originalRevokeObjectURL = URL.revokeObjectURL
  const originalCreateElement = document.createElement.bind(document)
  const downloads: Array<{
    blob: Blob
    url: string
  }> = []
  const revoked: string[] = []
  const anchors: HTMLAnchorElement[] = []
  URL.createObjectURL = (blob: Blob) => {
    const url = `blob:test:${downloads.length}`
    downloads.push({
      blob,
      url,
    })
    return url
  }
  URL.revokeObjectURL = (url: string) => {
    revoked.push(url)
  }
  document.createElement = (tag: string, options?: ElementCreationOptions) => {
    const element = originalCreateElement(tag, options)
    if (tag === 'a') anchors.push(element as HTMLAnchorElement)
    return element
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(
        getSystemAction({
          name: updatesButtonName,
        })
      ).toBeTruthy()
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
        name: 'Audit',
      })
    )
    await waitFor(() => expect(screen.getByText('2 runtime · 1 Desktop events')).toBeTruthy())
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Export',
      })
    )

    // One JSON blob is offered with the exact events already on screen, no
    // additional fields, no secret material beyond the redacted snapshots.
    expect(downloads).toHaveLength(1)
    const { blob, url } = downloads[0]
    expect(blob.type).toBe('application/json')
    const payload = JSON.parse(await blob.text()) as {
      exported_at: string
      runtime: AuditEvent[]
      desktop: AuditEvent[]
    }
    expect(payload.runtime).toEqual(runtimeAuditEvents)
    expect(payload.desktop).toEqual(desktopAuditEvents)
    // oxlint-disable-next-line unicorn/no-array-sort -- test assertion uses a copied key list
    expect(Object.keys(payload).sort()).toEqual(['desktop', 'exported_at', 'runtime'])
    expect(Number.isNaN(Date.parse(payload.exported_at))).toBe(false)

    // Deterministic, date-stamped filename on the triggered download anchor.
    // The shell also contains a keyboard skip link, so assert specifically on
    // download anchors rather than assuming the audit action creates the only
    // anchor in the document.
    const downloadAnchors = anchors.filter((candidate) => candidate.download)
    expect(downloadAnchors).toHaveLength(1)
    expect(downloadAnchors[0].download).toMatch(/^cortana-audit-\d{4}-\d{2}-\d{2}\.json$/)
    expect(downloadAnchors[0].href).toBe(url)

    // The object URL is released after the download click is processed.
    await act(() => new Promise((resolve) => setTimeout(resolve, 0)))
    expect(revoked).toEqual([url])
  } finally {
    URL.createObjectURL = originalCreateObjectURL
    URL.revokeObjectURL = originalRevokeObjectURL
    document.createElement = originalCreateElement
  }
})
test('advanced settings export is blocked while draft is dirty', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(
      getSystemAction({
        name: updatesButtonName,
      })
    ).toBeTruthy()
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
      name: 'Advanced',
    })
  )
  const dataDir = (await screen.findByLabelText('Data directory')) as HTMLInputElement
  fireEvent.input(dataDir, {
    target: {
      value: '/tmp/dirty-runtime-directory',
    },
  })
  expect(dataDir.value).toBe('/tmp/dirty-runtime-directory')
  const exportButton = await screen.findByRole('button', {
    name: 'Export',
  })
  expect(isActionDisabled(exportButton)).toBe(true)
  fireEvent.click(exportButton)
  expect(state.exportDesktopSettingsCalls).toBe(0)
  const saveChanges = screen.getByRole('button', {
    name: 'Save changes',
  })
  expect(isActionDisabled(saveChanges)).toBe(false)
  expect(state.saveSettingsCalls).toBe(0)
})
test('advanced settings export shows redacted notice and calls the export bridge when clean', async () => {
  state.exportDesktopSettingsResult = {
    path: '/tmp/cortana-settings.toml',
    format_version: 2,
    secrets_included: false,
    omitted_external_sources: ['s3-uploader'],
  }
  render(() => <App />)
  await waitFor(() =>
    expect(
      getSystemAction({
        name: updatesButtonName,
      })
    ).toBeTruthy()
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
      name: 'Advanced',
    })
  )
  const exportButton = await screen.findByRole('button', {
    name: 'Export',
  })
  expect(isActionDisabled(exportButton)).toBe(false)
  fireEvent.click(exportButton)
  await waitFor(() => {
    const status = screen.getByRole('status') as HTMLElement
    expect(status.textContent).toContain(
      'Redacted settings exported to /tmp/cortana-settings.toml.'
    )
    expect(status.textContent).toContain('Executable connectors omitted: s3-uploader.')
  })
  expect(state.exportDesktopSettingsCalls).toBe(1)
})
test('advanced settings exports an explicit workspace set as a derived vault', async () => {
  const originalConfirm = window.confirm
  const user = userEvent.setup()
  window.confirm = () => true
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(
        getSystemAction({
          name: updatesButtonName,
        })
      ).toBeTruthy()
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
        name: 'Advanced',
      })
    )
    const work = await screen.findByRole('checkbox', {
      name: 'Work',
    })
    const personal = screen.getByRole('checkbox', {
      name: 'Personal',
    })
    // The shared checkbox marks selection with data-checked, not aria-checked.
    expect(work.getAttribute('data-checked')).toBe('')
    expect(personal.getAttribute('data-checked')).toBe('')
    await user.click(personal)
    // Selection shows as data-checked; an unchecked box has neither.
    expect(personal.getAttribute('aria-checked')).toBe(null)
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Export vault',
      })
    )
    await waitFor(() =>
      expect(document.querySelector('[data-vault-export-progress]')?.textContent).toContain(
        'Exported 2 documents; 2 content rewrites and 0 unchanged.'
      )
    )
    expect(state.vaultExportStartCalls).toEqual([
      {
        workspaces: ['work'],
        dryRun: false,
      },
    ])
  } finally {
    window.confirm = originalConfirm
  }
})
test('advanced settings singularises vault counts and shows a failed export error', async () => {
  const originalConfirm = window.confirm
  const originalResult = state.vaultExportResult
  const user = userEvent.setup()
  window.confirm = () => true
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(
        getSystemAction({
          name: updatesButtonName,
        })
      ).toBeTruthy()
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
        name: 'Advanced',
      })
    )
    state.vaultExportResult = {
      ...originalResult,
      report: { ...originalResult.report!, documents: 1, content_rewrites: 1 },
    }
    await user.click(
      await screen.findByRole('button', {
        name: 'Export vault',
      })
    )
    const succeeded = await screen.findByText(/Exported 1 document;/)
    expect(succeeded.textContent).toBe('Exported 1 document; 1 content rewrite and 0 unchanged.')
    // The shared section body owns the spacing; the notice carries no margin class.
    expect(succeeded.closest('[data-vault-export-progress]')?.className).not.toContain(
      'safety-note'
    )

    state.vaultExportResult = {
      ...originalResult,
      status: 'failed',
      phase: 'failed',
      documents_completed: 1,
      files_written: 1,
      report: null,
      error: 'output directory is not writable',
    }
    await user.click(screen.getByRole('button', { name: 'Export vault' }))
    const failed = await screen.findByText(/Vault export failed:/)
    expect(failed.textContent).toBe(
      'Vault export failed: 1 document scanned, 1 file staged. Error: output directory is not writable'
    )
    expect(failed.closest('[data-vault-export-progress]')?.getAttribute('role')).toBe('status')
  } finally {
    state.vaultExportResult = originalResult
    window.confirm = originalConfirm
  }
})
// The strings apps/desktop/core/src/vault_exports.rs can leave in `error`: the
// sidecar's last stderr line kept as written (anyhow's "Error: " lead, an indented
// "Caused by" cause, the trailing newline), its own fixed fallbacks, and raw spawn
// errors that can span lines.
const realVaultErrors: Array<[string, string, string]> = [
  [
    'anyhow bail with its Error: lead and newline',
    'Error: refusing to replace an unmanaged directory without .cortana-vault.json: /Users/andrew/Documents/Obsidian Vault\n',
    'refusing to replace an unmanaged directory without .cortana-vault.json: /Users/andrew/Documents/Obsidian Vault',
  ],
  [
    'indented innermost cause',
    '    Permission denied (os error 13)\n',
    'Permission denied (os error 13)',
  ],
  ['empty stderr fallback', 'vault export failed', 'vault export failed'],
  [
    'process ended without a result',
    'vault export process ended without a result',
    'vault export process ended without a result',
  ],
  [
    'multi-line spawn error',
    'failed to wait for process: No child processes\nsecond line\n\tthird line',
    'failed to wait for process: No child processes second line third line',
  ],
]
test('advanced settings shows the real vault failure shapes as one clean line', async () => {
  const originalResult = state.vaultExportResult
  const user = userEvent.setup()
  const originalConfirm = window.confirm
  window.confirm = () => true
  try {
    render(() => <App />)
    await waitFor(() => expect(getSystemAction({ name: updatesButtonName })).toBeTruthy())
    await openSidebarDestination('Settings')
    fireEvent.click(await screen.findByRole('tab', { name: 'Advanced' }))
    const failedJob = {
      ...originalResult,
      status: 'failed' as const,
      phase: 'failed',
      documents_completed: 3,
      files_written: 0,
      report: null,
    }
    for (const [shape, raw, shown] of realVaultErrors) {
      state.vaultExportResult = { ...failedJob, error: raw }
      await user.click(await screen.findByRole('button', { name: 'Export vault' }))
      await waitFor(() =>
        expect(document.querySelector('[data-vault-export-progress]')?.textContent, shape).toBe(
          `Vault export failed: 3 documents scanned, 0 files staged. Error: ${shown}`
        )
      )
    }

    // An empty or blank error leaves the counts sentence without a dangling label.
    for (const blank of ['', ' \n']) {
      state.vaultExportResult = { ...failedJob, error: blank }
      await user.click(screen.getByRole('button', { name: 'Export vault' }))
      await waitFor(() =>
        expect(document.querySelector('[data-vault-export-progress]')?.textContent).toBe(
          'Vault export failed: 3 documents scanned, 0 files staged.'
        )
      )
    }

    // A long unbroken path must wrap inside the alert instead of widening the page.
    const path = `/Users/andrew/${'nested-folder-name/'.repeat(40)}document.md`
    state.vaultExportResult = {
      ...failedJob,
      error: `Error: failed to create vault file ${path}\n`,
    }
    await user.click(screen.getByRole('button', { name: 'Export vault' }))
    const long = await screen.findByText(new RegExp('failed to create vault file'))
    expect(long.textContent).toContain(path)
    expect(long.className).toContain('wrap-anywhere')

    // Only a failed job reports an error: the echo a cancelled run leaves on stderr, or a
    // log line on a run that succeeded, is not a failure.
    state.vaultExportResult = {
      ...originalResult,
      status: 'cancelled' as const,
      phase: 'cancelled',
      report: null,
      error: 'Error: vault export cancelled while reading canonical documents\n',
    }
    await user.click(screen.getByRole('button', { name: 'Export vault' }))
    await waitFor(() =>
      expect(document.querySelector('[data-vault-export-progress]')?.textContent).toBe(
        'Vault export cancelled: 2 documents scanned, 2 files staged.'
      )
    )
    state.vaultExportResult = { ...originalResult, error: 'slow query' }
    await user.click(screen.getByRole('button', { name: 'Export vault' }))
    await waitFor(() =>
      expect(document.querySelector('[data-vault-export-progress]')?.textContent).toBe(
        'Exported 2 documents; 2 content rewrites and 0 unchanged.'
      )
    )
  } finally {
    state.vaultExportResult = originalResult
    window.confirm = originalConfirm
  }
})
test('advanced import preview cancellation keeps draft values unchanged', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => false
  state.importDesktopSettingsResult = {
    path: '/tmp/imported-cortana-settings.toml',
    format_version: 2,
    secrets_included: false,
    preserved_external_sources: ['s3-uploader'],
    settings: buildImportedSettings('/tmp/imported-runtime-dir'),
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(
        getSystemAction({
          name: updatesButtonName,
        })
      ).toBeTruthy()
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
        name: 'Advanced',
      })
    )
    const dataDir = (await screen.findByLabelText('Data directory')) as HTMLInputElement
    fireEvent.input(dataDir, {
      target: {
        value: '/tmp/dirty-draft',
      },
    })
    expect(dataDir.value).toBe('/tmp/dirty-draft')
    await act(async () => {
      fireEvent.click(
        screen.getByRole('button', {
          name: 'Import preview',
        })
      )
      await Promise.resolve()
    })
    await waitFor(() => expect(state.importDesktopSettingsCalls).toBe(1))
    expect(dataDir.value).toBe('/tmp/dirty-draft')
    expect(
      isActionDisabled(
        screen.getByRole('button', {
          name: 'Save changes',
        })
      )
    ).toBe(false)
    await flushDesktopBootstrap()
  } finally {
    window.confirm = originalConfirm
  }
})
test('advanced settings import preview applies as unsaved draft and requires explicit save', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  state.importDesktopSettingsResult = {
    path: '/tmp/imported-cortana-settings.toml',
    format_version: 2,
    secrets_included: false,
    preserved_external_sources: ['s3-uploader'],
    settings: buildImportedSettings('/tmp/imported-runtime-dir'),
  }
  try {
    render(() => <App />)
    await waitFor(() =>
      expect(
        getSystemAction({
          name: updatesButtonName,
        })
      ).toBeTruthy()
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
        name: 'Advanced',
      })
    )
    fireEvent.click(
      await screen.findByRole('button', {
        name: 'Import preview',
      })
    )
    await waitFor(() =>
      expect(
        screen.getByText(
          'Imported settings are ready for review. Preserved executable connectors: s3-uploader.'
        )
      ).toBeTruthy()
    )
    expect(state.importDesktopSettingsCalls).toBe(1)
    expect(state.saveSettingsCalls).toBe(0)
    const dataDir = screen.getByLabelText('Data directory') as HTMLInputElement
    expect(dataDir.value).toBe('/tmp/imported-runtime-dir')
    const saveChanges = screen.getByRole('button', {
      name: 'Save changes',
    })
    expect(isActionDisabled(saveChanges)).toBe(false)
    fireEvent.click(saveChanges)
    await waitFor(() => expect(state.saveSettingsCalls).toBe(1))
    expect(state.lastSettingsUpdate?.runtime.data_dir).toBe('/tmp/imported-runtime-dir')
  } finally {
    window.confirm = originalConfirm
  }
})
test('query number fields expose deterministic errors and recover to the saved bounds', async () => {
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
      name: 'Query',
    })
  )
  const retrieval = (await screen.findByLabelText('Retrieval candidates')) as HTMLInputElement
  fireEvent.input(retrieval, {
    target: {
      value: '999',
    },
  })
  expect(retrieval.value).toBe('999')
  expect(retrieval.getAttribute('aria-invalid')).toBe('true')
  expect(screen.getByText('Retrieval candidates must be between 1 and 100.')).toBeTruthy()
  fireEvent.input(retrieval, {
    target: {
      value: '1.5',
    },
  })
  expect(retrieval.value).toBe('1.5')
  expect(screen.getByText('Retrieval candidates must be a whole number.')).toBeTruthy()
  fireEvent.blur(retrieval)
  expect(retrieval.value).toBe('10')
  expect(screen.queryByText('Retrieval candidates must be a whole number.')).toBeNull()
  const cacheEntries = screen.getByLabelText(/Cache entries/) as HTMLInputElement
  fireEvent.input(cacheEntries, {
    target: {
      value: '0',
    },
  })
  expect(cacheEntries.value).toBe('0')
  const cacheLifetime = screen.getByLabelText(/^Cache lifetime \(seconds\)/) as HTMLInputElement
  fireEvent.input(cacheLifetime, {
    target: {
      value: '0',
    },
  })
  expect(cacheLifetime.value).toBe('0')
})
test('embedding settings explain local service command ownership', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    embedding_service_program: '/opt/text-embeddings-router',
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
        name: 'Embedding',
      })
    )
    expect(
      await screen.findByText(/\/opt\/text-embeddings-router \(managed in config\.toml\)/)
    ).toBeTruthy()
    expect(screen.getByText(/does not edit shell command arrays/i)).toBeTruthy()
  } finally {
    state.settings = originalSettings
  }
})
test('embedding model field supports preset catalog with custom fallback', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    embedding: {
      ...desktopSettings.embedding,
      provider: 'local',
      model: 'Qwen/Qwen3-Embedding-0.6B',
      base_url: 'http://127.0.0.1:6999/v1',
    },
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
        name: 'Embedding',
      })
    )
    const catalog = await screen.findByRole('combobox', {
      name: /Model catalog/,
    })
    expect(catalog.textContent).toContain('Qwen/Qwen3-Embedding-0.6B')
    expect(catalog.tagName).toBe('SELECT')
  } finally {
    state.settings = originalSettings
  }
})
test('query model field remains a dropdown and preserves the current model until discovery', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    query: {
      ...desktopSettings.query,
      provider: 'cloud',
      model: 'provider-custom-embedding',
      base_url: 'https://api.openai.com/v1',
    },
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
        name: 'Query',
      })
    )
    const model = await screen.findByRole('combobox', {
      name: /Model catalog/,
    })
    expect(model.textContent).toContain('provider-custom-embedding')
    expect(
      screen.queryByRole('textbox', {
        name: 'Model',
      })
    ).toBeNull()
  } finally {
    state.settings = originalSettings
  }
})
test('workspace cards show display name and advanced details', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    workspaces: [
      {
        id: 'work',
        name: 'Work',
        account_label: 'team@example.com',
        color: '#5A9BD5',
      },
    ],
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
        name: 'Workspaces',
      })
    )
    fireEvent.click(await screen.findByText('Advanced workspace details'))
    expect(screen.getByText('ID is internal; account labels are optional metadata.')).toBeTruthy()
    expect(screen.getByLabelText(/Scope ID/i)).toBeTruthy()
    const accountLabel = screen.getByLabelText(/Account label/i)
    expect(accountLabel).toBeTruthy()
    expect(accountLabel.getAttribute('placeholder')).toBe('e.g. Nifty League')
    expect(screen.getByDisplayValue('Work')).toBeTruthy()
    expect((screen.getByLabelText(/Scope ID/i) as HTMLInputElement).readOnly).toBe(true)
    const upload = screen.getByLabelText('Upload logo for Work')
    const picker = screen.getByLabelText('Upload logo file for Work') as HTMLInputElement
    expect(picker.accept).toBe('image/*')
    // The visible control is the shared button; it forwards to the hidden
    // picker, which is the only way a file dialog opens for this card.
    let pickerClicks = 0
    picker.addEventListener('click', () => {
      pickerClicks += 1
    })
    fireEvent.click(upload)
    expect(pickerClicks).toBe(1)
  } finally {
    state.settings = originalSettings
  }
})
test('new workspace display names keep focus while typing', async () => {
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
  fireEvent.click(
    await screen.findByRole('button', {
      name: 'Add workspace',
    })
  )
  const displayName = (await screen.findAllByLabelText('Display name')).at(-1) as HTMLInputElement
  displayName.focus()
  fireEvent.input(displayName, {
    target: {
      value: 'N',
    },
  })
  expect(document.activeElement).toBe(displayName)
  fireEvent.input(displayName, {
    target: {
      value: 'New workspace',
    },
  })
  expect(document.activeElement).toBe(displayName)
})
test('workspace settings keep 25 workspaces searchable and keyboard-operable', async () => {
  const originalSettings = state.settings
  state.settings = {
    ...desktopSettings,
    sources: [],
    workspaces: Array.from(
      {
        length: 25,
      },
      (_, index) => ({
        id: `workspace-${String(index + 1).padStart(2, '0')}`,
        name: `Workspace ${index + 1}`,
        account_label: index === 24 ? 'needle@example.test' : null,
        color: null,
      })
    ),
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
        name: 'Workspaces',
      })
    )
    const add = await screen.findByRole('button', {
      name: 'Add workspace',
    })
    expect(isActionDisabled(add)).toBe(false)
    const search = screen.getByLabelText('Find workspace') as HTMLInputElement
    fireEvent.input(search, {
      target: {
        value: 'needle@example.test',
      },
    })
    expect(await screen.findAllByLabelText('Display name')).toHaveLength(1)
    expect(((await screen.findByLabelText('Display name')) as HTMLInputElement).value).toBe(
      'Workspace 25'
    )
    const moveUp = screen.getByRole('button', {
      name: 'Move Workspace 25 up',
    })
    await act(async () => {
      moveUp.focus()
      await Promise.resolve()
    })
    expect(document.activeElement).toBe(moveUp)
    fireEvent.click(moveUp)
    fireEvent.input(search, {
      target: {
        value: '',
      },
    })
    const names = (await screen.findAllByLabelText('Display name')) as HTMLInputElement[]
    expect(names).toHaveLength(25)
    expect(names[23]?.value).toBe('Workspace 25')
    expect(names[24]?.value).toBe('Workspace 24')
  } finally {
    state.settings = originalSettings
  }
})
test('settings warns before discarding dirty changes', async () => {
  const originalConfirm = window.confirm
  const responses = [false, true]
  window.confirm = () => responses.shift() ?? true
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
        value: 'Draft work',
      },
    })
    expect(
      isActionDisabled(
        screen.getByRole('button', {
          name: 'Save changes',
        })
      )
    ).toBe(false)
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Knowledge',
      })
    )
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Settings',
      })
    ).toBeTruthy()
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Knowledge',
      })
    )
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
    )
  } finally {
    window.confirm = originalConfirm
  }
})
test('leaving settings with edits asks in the shared dialog and cancel keeps the draft', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await openSidebarDestination('Settings')
  await screen.findByRole('heading', { level: 1, name: 'Settings' })
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
  fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
    target: { value: 'Draft work' },
  })
  fireEvent.click(screen.getByRole('button', { name: 'Knowledge' }))
  const confirmation = await screen.findByRole('alertdialog')
  expect(within(confirmation).getByText('Discard unsaved Cortana settings changes?')).toBeTruthy()
  fireEvent.click(within(confirmation).getByRole('button', { name: 'Cancel' }))
  await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
  expect(screen.getByRole('heading', { level: 1, name: 'Settings' })).toBeTruthy()
  expect((await screen.findAllByLabelText('Display name'))[0]).toHaveProperty('value', 'Draft work')
  fireEvent.click(screen.getByRole('button', { name: 'Knowledge' }))
  const second = await screen.findByRole('alertdialog')
  fireEvent.click(within(second).getByRole('button', { name: 'Continue' }))
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  // The answer resolves a promise; the navigation it allows lands on the next flush.
  await waitFor(() =>
    expect(screen.queryByRole('heading', { level: 1, name: 'Settings' })).toBeNull()
  )
})
const pressSettingsShortcut = () => {
  const mac = shortcutLabel('MOD') === '⌘'
  window.dispatchEvent(
    new KeyboardEvent('keydown', {
      key: ',',
      metaKey: mac,
      ctrlKey: !mac,
      bubbles: true,
      cancelable: true,
    })
  )
}
const sourcesSelected = () =>
  screen.getByRole('tab', { name: 'Sources' }).getAttribute('aria-selected')
test('opening settings from settings keeps the draft and still guards it', async () => {
  render(() => <App />)
  await screen.findByRole('button', { name: 'Search and reflect' })
  await openSidebarDestination('Settings')
  await screen.findByRole('heading', { level: 1, name: 'Settings' })
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
  fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
    target: { value: 'Draft work' },
  })
  await act(pressSettingsShortcut)
  expect(screen.queryByRole('alertdialog')).toBeNull()
  fireEvent.click(getSystemAction({ name: 'Configure sources' }))
  expect(screen.queryByRole('alertdialog')).toBeNull()
  await waitFor(() => expect(sourcesSelected()).toBe('true'))
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
  expect((await screen.findAllByLabelText('Display name'))[0]).toHaveProperty('value', 'Draft work')
  fireEvent.click(screen.getByRole('button', { name: 'Knowledge' }))
  const confirmation = await screen.findByRole('alertdialog')
  expect(within(confirmation).getByText('Discard unsaved Cortana settings changes?')).toBeTruthy()
})
test('a settings link works again after moving to another section', async () => {
  render(() => <App />)
  await screen.findByRole('button', { name: 'Search and reflect' })
  fireEvent.click(await findSystemAction({ name: 'Configure sources' }))
  await waitFor(() => expect(sourcesSelected()).toBe('true'))
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
  await waitFor(() => expect(sourcesSelected()).toBe('false'))
  fireEvent.click(await findSystemAction({ name: 'Configure sources' }))
  await waitFor(() => expect(sourcesSelected()).toBe('true'))
})
const pressSearchShortcut = () => {
  const modifier = shortcutLabel('MOD')
  const event = new KeyboardEvent('keydown', {
    key: 'k',
    metaKey: modifier === '⌘',
    ctrlKey: modifier === 'Ctrl',
    bubbles: true,
    cancelable: true,
  })
  window.dispatchEvent(event)
  return event
}

test('search shortcut keeps dirty Settings on decline and focuses search on approval', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await openSidebarDestination('Settings')
  await screen.findByRole('heading', { level: 1, name: 'Settings' })
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
  fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
    target: { value: 'Draft work' },
  })

  const declinedShortcut = pressSearchShortcut()
  expect(declinedShortcut.defaultPrevented).toBe(true)
  const decline = await screen.findByRole('alertdialog')
  expect(within(decline).getByText('Discard unsaved Cortana settings changes?')).toBeTruthy()
  fireEvent.click(within(decline).getByRole('button', { name: 'Cancel' }))
  await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
  expect(screen.getByRole('heading', { level: 1, name: 'Settings' })).toBeTruthy()
  expect((await screen.findAllByLabelText('Display name'))[0]).toHaveProperty('value', 'Draft work')
  expect(screen.queryByLabelText('Search your knowledge')).toBeNull()

  const approvedShortcut = pressSearchShortcut()
  expect(approvedShortcut.defaultPrevented).toBe(true)
  const approval = await screen.findByRole('alertdialog')
  fireEvent.click(within(approval).getByRole('button', { name: 'Continue' }))
  await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())

  const search = await screen.findByLabelText('Search your knowledge')
  await waitFor(() => expect(document.activeElement).toBe(search))
  expect(screen.queryByRole('heading', { level: 1, name: 'Settings' })).toBeNull()
  const knowledgeButton = screen.getByRole('button', { name: 'Knowledge', hidden: true })
  expect(knowledgeButton.hasAttribute('data-active')).toBe(true)
})
test('leaving settings proceeds when the draft was saved while the confirmation was open', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await openSidebarDestination('Settings')
  await screen.findByRole('heading', { level: 1, name: 'Settings' })
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
  fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
    target: { value: 'Draft work' },
  })
  fireEvent.click(screen.getByRole('button', { name: 'Knowledge' }))
  await screen.findByRole('alertdialog')
  await saveSettingsBehindConfirmation(state.settings)
  await continueConfirmation()
  // Nothing was left to discard, and the operator still asked to leave.
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  expect(screen.queryByRole('heading', { level: 1, name: 'Settings' })).toBeNull()
  expect(state.saveSettingsCalls).toBe(1)
})
test('a second leave request replaces the open discard confirmation', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await openSidebarDestination('Settings')
  await screen.findByRole('heading', { level: 1, name: 'Settings' })
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
  fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
    target: { value: 'Draft work' },
  })
  fireEvent.click(screen.getByRole('button', { name: 'Knowledge' }))
  await screen.findByRole('alertdialog')
  fireEvent.click(screen.getByRole('button', { name: 'Knowledge', hidden: true }))
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20))
  })
  // One question at a time; the replaced one counted as a decline.
  expect(screen.getAllByRole('alertdialog')).toHaveLength(1)
  expect(screen.getByRole('heading', { level: 1, name: 'Settings', hidden: true })).toBeTruthy()
  await continueConfirmation()
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  expect(screen.queryByRole('heading', { level: 1, name: 'Settings' })).toBeNull()
})
test('settings can discard a draft without leaving the control plane', async () => {
  const originalConfirm = window.confirm
  const originalSettings = state.settings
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
      screen.getByRole('tab', {
        name: 'Workspaces',
      })
    )
    const displayName = (await screen.findAllByLabelText('Display name'))[0] as HTMLInputElement
    fireEvent.input(displayName, {
      target: {
        value: 'Draft work',
      },
    })
    expect(
      screen.getByRole('button', {
        name: 'Discard',
      })
    ).toBeTruthy()

    // Make the native reload differ from the shell snapshot. Discard must
    // reconcile both so remounting Settings cannot resurrect the old draft.
    state.settings = {
      ...originalSettings,
      workspaces: originalSettings.workspaces.map((workspace, index) =>
        index === 0
          ? {
              ...workspace,
              name: 'Reloaded work',
            }
          : workspace
      ),
    }
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Discard',
      })
    )
    await waitFor(() =>
      expect((screen.getAllByLabelText('Display name')[0] as HTMLInputElement).value).toBe(
        'Reloaded work'
      )
    )
    expect(
      screen.queryByRole('button', {
        name: 'Discard',
      })
    ).toBeNull()
    expect(
      isActionDisabled(
        screen.getByRole('button', {
          name: 'Save changes',
        })
      )
    ).toBe(true)
    fireEvent.click(
      screen.getByRole('button', {
        name: 'Knowledge',
      })
    )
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
    await waitFor(() =>
      expect((screen.getAllByLabelText('Display name')[0] as HTMLInputElement).value).toBe(
        'Reloaded work'
      )
    )
  } finally {
    window.confirm = originalConfirm
    state.settings = originalSettings
  }
})
test('late desktop bootstrap settings cannot overwrite a shell-reconciled snapshot', async () => {
  const originalSettings = state.settings
  const reloadedSettings = {
    ...originalSettings,
    workspaces: originalSettings.workspaces.map((workspace, index) =>
      index === 0
        ? {
            ...workspace,
            name: 'Reloaded work',
          }
        : workspace
    ),
  }
  state.deferDesktopSettings = true
  try {
    render(() => <App />)
    await waitFor(() => expect(state.deferredDesktopSettings.length).toBe(1))
    await openSidebarDestination('Settings')
    await waitFor(() => expect(state.deferredDesktopSettings.length).toBe(2))

    // Settings completes its own read first; the App bootstrap request then
    // resolves with the stale snapshot it started with.
    state.deferredDesktopSettings[1]!(reloadedSettings)
    await waitFor(() =>
      expect(
        screen.getByRole('heading', {
          name: 'Settings',
        })
      ).toBeTruthy()
    )
    state.deferredDesktopSettings[0]!(originalSettings)
    fireEvent.click(
      screen.getByRole('tab', {
        name: 'Workspaces',
      })
    )
    await waitFor(() =>
      expect((screen.getAllByLabelText('Display name')[0] as HTMLInputElement).value).toBe(
        'Reloaded work'
      )
    )
  } finally {
    state.deferDesktopSettings = false
    state.deferredDesktopSettings = []
    state.settings = originalSettings
  }
})
test('settings navigation opens workspace and services first and exposes native memory', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(
      screen.getByRole('button', {
        name: 'User settings',
      })
    ).toBeTruthy()
  )
  await openSidebarDestination('Settings')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Settings',
      })
    ).toBeTruthy()
  )
  const navigation = screen.getByRole('tablist', {
    name: 'Settings sections',
  })
  const tabs = within(navigation).getAllByRole('tab')
  const labels = tabs.map((tab) => tab.textContent)
  expect(labels[0]).toBe('Services')
  expect(labels[1]).toBe('Workspaces')
  expect(labels[2]).toBe('Sources')
  expect(labels[3]).toBe('Readiness')
  fireEvent.click(
    screen.getByRole('tab', {
      name: 'Memory',
    })
  )
  expect(
    screen
      .getByRole('tab', {
        name: 'Memory',
      })
      .getAttribute('aria-selected')
  ).toBe('true')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Native agentic memory',
      })
    ).toBeTruthy()
  )
  expect(
    screen.getByRole('heading', {
      name: 'Memory control center',
    })
  ).toBeTruthy()
  expect(
    screen.getByRole('list', {
      name: 'Memory candidate queue',
    })
  ).toBeTruthy()
})
test('settings uses the shared catalogue default and exposes theme controls per workspace', async () => {
  const user = userEvent.setup()
  render(() => <App />)
  await waitFor(() =>
    expect(
      screen.getByRole('button', {
        name: 'User settings',
      })
    ).toBeTruthy()
  )
  await openSidebarDestination('Settings')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Settings',
      })
    ).toBeTruthy()
  )
  expect(
    screen.queryByRole('combobox', {
      name: 'Default theme',
    })
  ).toBeNull()
  expect(document.documentElement.getAttribute('data-theme')).toBe('adea-dark')
  fireEvent.click(
    screen.getByRole('tab', {
      name: 'Workspaces',
    })
  )
  const workspaceTheme = await themeSelect(/Theme for Work/)
  await user.click(workspaceTheme)
  expect(
    within(workspaceTheme).getByRole('option', {
      name: 'Aardvark Ink',
    })
  ).toBeTruthy()
  expect(
    within(workspaceTheme).getByRole('option', {
      name: 'Dracula',
    })
  ).toBeTruthy()
  expect(
    within(workspaceTheme).getByRole('option', {
      name: 'Everforest',
    })
  ).toBeTruthy()
  expect(
    within(workspaceTheme).getByRole('option', {
      name: 'Gruvbox',
    })
  ).toBeTruthy()
})
/** A theme selector, once the theme catalogue it offers has loaded. */
const themeSelect = async (name: string | RegExp) => {
  const select = (await screen.findByRole('combobox', { name })) as HTMLSelectElement
  await waitFor(() => expect(select.disabled).toBe(false))
  return select
}
test('workspace theme controls persist and apply per workspace', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(
      screen.getByRole('button', {
        name: 'User settings',
      })
    ).toBeTruthy()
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
  fireEvent.change(await themeSelect(/Theme for Work/), {
    target: { value: 'catppuccin-macchiato' },
  })
  fireEvent.change(await themeSelect(/Theme for Personal/), {
    target: { value: 'rosepine-moon' },
  })
  expect(JSON.parse(window.localStorage.getItem('cortana.workspace-themes.v1') || '{}')).toEqual({
    work: 'catppuccin-macchiato',
    personal: 'rosepine-moon',
  })
  // The provider applies the selection from the workspace-theme event, one
  // effect hop later than the old direct attribute write.
  await waitFor(() =>
    expect(document.documentElement.getAttribute('data-theme')).toBe('catppuccin-macchiato')
  )
  // Menus open on pointerdown; an item selects on click.
  fireEvent.pointerDown(
    screen.getByRole('button', {
      name: /^Switch workspace/,
    })
  )
  const personalWorkspace = await screen.findByRole('menuitemradio', {
    name: 'Personal',
  })
  fireEvent.click(personalWorkspace)
  await waitFor(() =>
    expect(document.documentElement.getAttribute('data-theme')).toBe('rosepine-moon')
  )
})
test('device default theme applies to workspaces without an override and clears overrides', async () => {
  window.localStorage.setItem(
    'cortana.workspace-themes.v1',
    JSON.stringify({ personal: 'adea-dark' })
  )
  render(() => <App />)
  await waitFor(() =>
    expect(
      screen.getByRole('button', {
        name: 'User settings',
      })
    ).toBeTruthy()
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
  const deviceTheme = await themeSelect('Device default theme')
  const workTheme = await themeSelect(/Theme for Work/)
  const personalTheme = await themeSelect(/Theme for Personal/)
  expect((workTheme as HTMLSelectElement).value).toBe('')
  expect(within(workTheme).getByRole('option', { name: 'Device default · Adea' })).toBeTruthy()
  expect(screen.getAllByText('Following the device default.')).toHaveLength(1)
  expect(screen.getByText('Overrides the device default (Adea).')).toBeTruthy()
  expect(screen.getByText('Workspaces without their own theme use Adea.')).toBeTruthy()
  // Work has no override, so changing the device default applies immediately.
  fireEvent.change(deviceTheme, { target: { value: 'nord' } })
  expect(window.localStorage.getItem('cortana.device-theme.v1')).toBe('nord')
  await waitFor(() => expect(document.documentElement.getAttribute('data-theme')).toBe('nord'))
  expect(screen.getByText('Workspaces without their own theme use Nord.')).toBeTruthy()
  expect(within(workTheme).getByRole('option', { name: 'Device default · Nord' })).toBeTruthy()
  // The per-workspace map is not rewritten by the default.
  expect(window.localStorage.getItem('cortana.workspace-themes.v1')).toBe(
    JSON.stringify({ personal: 'adea-dark' })
  )
  // Switching workspace applies its override, else the device default.
  fireEvent.pointerDown(screen.getByRole('button', { name: /^Switch workspace/ }))
  const personalWorkspace = await screen.findByRole('menuitemradio', { name: 'Personal' })
  fireEvent.click(personalWorkspace)
  await waitFor(() => expect(document.documentElement.getAttribute('data-theme')).toBe('adea-dark'))
  fireEvent.pointerDown(screen.getByRole('button', { name: /^Switch workspace/ }))
  const workWorkspace = await screen.findByRole('menuitemradio', { name: 'Work' })
  fireEvent.click(workWorkspace)
  await waitFor(() => expect(document.documentElement.getAttribute('data-theme')).toBe('nord'))
  fireEvent.change(workTheme, { target: { value: 'dracula' } })
  await waitFor(() => expect(document.documentElement.getAttribute('data-theme')).toBe('dracula'))
  // Choosing Device default clears the override again.
  fireEvent.change(workTheme, { target: { value: '' } })
  expect(JSON.parse(window.localStorage.getItem('cortana.workspace-themes.v1') || '{}')).toEqual({
    personal: 'adea-dark',
  })
  await waitFor(() => expect(document.documentElement.getAttribute('data-theme')).toBe('nord'))
  fireEvent.change(personalTheme, { target: { value: '' } })
  expect(window.localStorage.getItem('cortana.workspace-themes.v1')).toBe('{}')
})
test('a workspace named after an inherited object member shows the device default, not a phantom override', async () => {
  const originalSettings = state.settings
  try {
    state.settings = {
      ...originalSettings,
      workspaces: originalSettings.workspaces.map((workspace) =>
        workspace.id === 'personal'
          ? { ...workspace, id: 'constructor', name: 'Constructor' }
          : workspace
      ),
    }
    window.localStorage.setItem('cortana.device-theme.v1', 'nord')
    render(() => <App />)
    await waitFor(() => expect(screen.getByRole('button', { name: 'User settings' })).toBeTruthy())
    await openSidebarDestination('Settings')
    await waitFor(() => expect(screen.getByRole('heading', { name: 'Settings' })).toBeTruthy())
    fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
    const constructorTheme = await themeSelect(/Theme for Constructor/)
    expect(constructorTheme.value).toBe('')
    expect(screen.getAllByText('Following the device default.')).toHaveLength(2)
    fireEvent.change(constructorTheme, { target: { value: 'dracula' } })
    expect(JSON.parse(window.localStorage.getItem('cortana.workspace-themes.v1') || '{}')).toEqual({
      constructor: 'dracula',
    })
    expect(constructorTheme.value).toBe('dracula')
    fireEvent.change(constructorTheme, { target: { value: '' } })
    expect(window.localStorage.getItem('cortana.workspace-themes.v1')).toBe('{}')
    expect(constructorTheme.value).toBe('')
  } finally {
    state.settings = originalSettings
  }
})
// happy-dom's Storage ignores prototype patches once it holds items, so a stand-in that
// delegates to the real storage except for writes replaces it until the returned restore runs.
function failStorageWrites(): () => void {
  const real = window.localStorage
  const stand: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> = {
    getItem: (key) => real.getItem(key),
    removeItem: (key) => real.removeItem(key),
    setItem: () => {
      throw new DOMException('The quota has been exceeded.', 'QuotaExceededError')
    },
  }
  Object.defineProperty(window, 'localStorage', { value: stand, configurable: true })
  return () => Object.defineProperty(window, 'localStorage', { value: real, configurable: true })
}
test('device default theme still applies when storage rejects the write, and recovers once it works', async () => {
  window.localStorage.setItem(
    'cortana.workspace-themes.v1',
    JSON.stringify({ personal: 'dracula' })
  )
  render(() => <App />)
  await waitFor(() => expect(screen.getByRole('button', { name: 'User settings' })).toBeTruthy())
  await openSidebarDestination('Settings')
  await waitFor(() => expect(screen.getByRole('heading', { name: 'Settings' })).toBeTruthy())
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
  const deviceTheme = await themeSelect('Device default theme')
  const workTheme = await themeSelect(/Theme for Work/)
  expect(document.documentElement.getAttribute('data-theme')).toBe('adea-dark')
  const restoreStorage = failStorageWrites()
  try {
    // Work has no override: the selector, the resolved theme and the applied theme agree.
    fireEvent.change(deviceTheme, { target: { value: 'nord' } })
    await waitFor(() => expect(document.documentElement.getAttribute('data-theme')).toBe('nord'))
    expect(deviceTheme.value).toBe('nord')
    expect(resolveWorkspaceTheme('work')).toBe('nord')
    expect(screen.getByText('Workspaces without their own theme use Nord.')).toBeTruthy()
    expect(window.localStorage.getItem('cortana.device-theme.v1')).toBeNull()
    // Personal keeps its stored override, which the failed device write never touched.
    fireEvent.pointerDown(screen.getByRole('button', { name: /^Switch workspace/ }))
    const personalWorkspace = await screen.findByRole('menuitemradio', { name: 'Personal' })
    fireEvent.click(personalWorkspace)
    await waitFor(() => expect(document.documentElement.getAttribute('data-theme')).toBe('dracula'))
    fireEvent.pointerDown(screen.getByRole('button', { name: /^Switch workspace/ }))
    const workWorkspace = await screen.findByRole('menuitemradio', { name: 'Work' })
    fireEvent.click(workWorkspace)
    await waitFor(() => expect(document.documentElement.getAttribute('data-theme')).toBe('nord'))
    // An override whose write fails is applied for the session as well, and clearing it
    // returns Work to the (session-local) device default.
    fireEvent.change(workTheme, { target: { value: 'rosepine-moon' } })
    await waitFor(() =>
      expect(document.documentElement.getAttribute('data-theme')).toBe('rosepine-moon')
    )
    expect(resolveWorkspaceTheme('work')).toBe('rosepine-moon')
    fireEvent.change(workTheme, { target: { value: '' } })
    await waitFor(() => expect(document.documentElement.getAttribute('data-theme')).toBe('nord'))
    expect(window.localStorage.getItem('cortana.workspace-themes.v1')).toBe(
      JSON.stringify({ personal: 'dracula' })
    )
  } finally {
    restoreStorage()
    // A successful write ends the session copy of the overrides, or later tests would read it.
    clearWorkspaceThemePreference('personal')
  }
  // Storage works again: the next change persists and the session copy no longer matters.
  fireEvent.change(deviceTheme, { target: { value: 'tokyonight-night' } })
  expect(window.localStorage.getItem('cortana.device-theme.v1')).toBe('tokyonight-night')
  await waitFor(() =>
    expect(document.documentElement.getAttribute('data-theme')).toBe('tokyonight-night')
  )
  expect(resolveWorkspaceTheme('work')).toBe('tokyonight-night')
})
test('settings view reuses the shell settings snapshot without a duplicate read', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await waitFor(() => expect(state.getDesktopSettingsCalls).toBe(1))
  await openSidebarDestination('Settings')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        name: 'Settings',
      })
    ).toBeTruthy()
  )
  expect(state.getDesktopSettingsCalls).toBe(1)
})
test('local runtime section opens active secret file path in desktop', async () => {
  render(() => <App />)
  await findSystemAction({
    name: updatesButtonName,
  })
  await openSidebarDestination('Settings')
  await screen.findByRole('heading', {
    level: 1,
    name: 'Settings',
  })
  fireEvent.click(
    await screen.findByRole('tab', {
      name: 'Advanced',
    })
  )
  await screen.findByText('Local runtime')
  fireEvent.click(
    await screen.findByRole('button', {
      name: 'Open secret file',
    })
  )
  await waitFor(() => expect(state.openSecretFileCalls).toBe(1))
  expect(
    await screen.findByText('Opened the active secret file in your default application.')
  ).toBeTruthy()
})
test('a renamed workspace still opens its own logo picker', async () => {
  render(() => <App />)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
  )
  await openSidebarDestination('Settings')
  await waitFor(() => expect(screen.getByRole('heading', { name: 'Settings' })).toBeTruthy())
  fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
  fireEvent.click(await screen.findByRole('button', { name: 'Add workspace' }))
  const displayName = (await screen.findAllByLabelText('Display name')).at(-1) as HTMLInputElement
  // A new workspace without sources derives its id from its name, so this
  // rename changes the id the card was created with.
  fireEvent.input(displayName, { target: { value: 'Research' } })
  const picker = screen.getByLabelText('Upload logo file for Research') as HTMLInputElement
  let pickerClicks = 0
  picker.addEventListener('click', () => {
    pickerClicks += 1
  })
  fireEvent.click(screen.getByLabelText('Upload logo for Research'))
  expect(pickerClicks).toBe(1)
})
test('discarding settings edits keeps the remembered Knowledge snapshot', async () => {
  const originalConfirm = window.confirm
  window.confirm = () => true
  try {
    render(() => <App />)
    await flushDesktopBootstrap()
    await waitFor(() => expect(state.getDocumentsCalls.length).toBeGreaterThan(0))
    await waitFor(() => expect(screen.queryByText('Loading documents…')).toBeNull())
    await openSidebarDestination('Settings')
    await waitFor(() => expect(screen.getByRole('heading', { name: 'Settings' })).toBeTruthy())
    fireEvent.click(screen.getByRole('tab', { name: 'Workspaces' }))
    fireEvent.input((await screen.findAllByLabelText('Display name'))[0], {
      target: { value: 'Unsaved name' },
    })
    fireEvent.click(screen.getByRole('button', { name: /Discard/ }))
    await waitFor(() =>
      expect(isActionDisabled(screen.getByRole('button', { name: /Discard/ }))).toBe(true)
    )
    await flushDesktopBootstrap()
    fireEvent.click(screen.getByRole('button', { name: 'Knowledge' }))
    // A reload that changed nothing keeps the cached list: it paints at once.
    expect(screen.queryByText('Loading documents…')).toBeNull()
  } finally {
    window.confirm = originalConfirm
  }
})
