import { expect, mock, test } from 'bun:test'

import { createDesktopInvoker, detectDesktopShell } from './desktopTransport'

test('detects the hosting desktop shell', () => {
  expect(detectDesktopShell({}, () => true)).toBe('tauri')
  // Tauri wins even if a framework preload were also present.
  expect(detectDesktopShell({ __frameworkAcquireBootstrap: () => {} }, () => true)).toBe('tauri')
  expect(detectDesktopShell({ __frameworkAcquireBootstrap: () => {} }, () => false)).toBe(
    'electrobun'
  )
  expect(detectDesktopShell({ __frameworkAcquireBootstrap: 'x' }, () => false)).toBeNull()
  expect(detectDesktopShell({}, () => false)).toBeNull()
})

test('the Tauri shell keeps calling Tauri IPC unchanged and never loads the framework client', async () => {
  const tauriInvoke = mock(async (command: string, args?: Record<string, unknown>) => ({
    command,
    args,
  }))
  const connectFramework = mock(async () => ({
    invoke: async () => ({ ok: true as const, value: null }),
  }))
  const invokeDesktop = createDesktopInvoker({
    shell: 'tauri',
    tauriInvoke: tauriInvoke as never,
    connectFramework,
  })
  expect(await invokeDesktop('desktop_settings_save', { update: { a: 1 } })).toEqual({
    command: 'desktop_settings_save',
    args: { update: { a: 1 } },
  })
  expect(tauriInvoke).toHaveBeenCalledTimes(1)
  expect(connectFramework).not.toHaveBeenCalled()
})

test('the Electrobun shell calls the framework service of the same name', async () => {
  const calls: [string, unknown][] = []
  const connectFramework = mock(async () => ({
    invoke: async (name: string, input: unknown) => {
      calls.push([name, input])
      if (name === 'desktop_settings_save')
        return {
          ok: false as const,
          code: 'service_error' as const,
          error: { code: 'command_failed', message: 'workspace name is required' },
        }
      if (name === 'desktop_update_install')
        return { ok: false as const, code: 'unknown_service' as const }
      if (name === 'desktop_audit') return { ok: false as const, code: 'service_failed' as const }
      return { ok: true as const, value: { desktop_version: '0.70.6' } }
    },
  }))
  const tauriInvoke = mock(async () => null)
  const invokeDesktop = createDesktopInvoker({
    shell: 'electrobun',
    tauriInvoke: tauriInvoke as never,
    connectFramework,
  })
  expect(await invokeDesktop('desktop_info')).toEqual({ desktop_version: '0.70.6' })
  await expect(invokeDesktop('desktop_settings_save', { update: {} })).rejects.toThrow(
    'workspace name is required'
  )
  await expect(invokeDesktop('desktop_update_install', { approved: true })).rejects.toThrow(
    'Desktop command desktop_update_install is not available in this Cortana Desktop build yet'
  )
  await expect(invokeDesktop('desktop_audit', { limit: 5 })).rejects.toThrow(
    'Desktop command desktop_audit failed'
  )
  expect(calls).toEqual([
    ['desktop_info', {}],
    ['desktop_settings_save', { update: {} }],
    ['desktop_update_install', { approved: true }],
    ['desktop_audit', { limit: 5 }],
  ])
  // One framework client per window: acquiring another would revoke the first channel.
  expect(connectFramework).toHaveBeenCalledTimes(1)
  expect(tauriInvoke).not.toHaveBeenCalled()
})

test('a failed framework connection is retried on the next call', async () => {
  let attempts = 0
  const invokeDesktop = createDesktopInvoker({
    shell: 'electrobun',
    connectFramework: async () => {
      attempts += 1
      if (attempts === 1) throw new Error('Desktop window bootstrap is unavailable')
      return { invoke: async () => ({ ok: true as const, value: 1 }) }
    },
  })
  await expect(invokeDesktop('desktop_info')).rejects.toThrow('bootstrap is unavailable')
  expect(await invokeDesktop('desktop_info')).toBe(1)
})

test('the browser build refuses desktop commands', async () => {
  const invokeDesktop = createDesktopInvoker({ shell: null })
  await expect(invokeDesktop('desktop_info')).rejects.toThrow(
    'Desktop commands require Cortana Desktop'
  )
})
