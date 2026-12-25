import { expect, mock, test } from 'bun:test'

import { createDesktopInvoker, detectDesktopShell } from './desktopTransport'

test('detects the hosting desktop shell', () => {
  expect(detectDesktopShell({ __frameworkAcquireBootstrap: () => {} })).toBe('electrobun')
  expect(detectDesktopShell({ __frameworkAcquireBootstrap: 'x' })).toBeNull()
  expect(detectDesktopShell({})).toBeNull()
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
  const invokeDesktop = createDesktopInvoker({
    shell: 'electrobun',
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

test('a window whose shell grant ended says to reopen Cortana', async () => {
  // The shell lets a window reconnect for 12 hours; after that its bootstrap always refuses.
  let failure = new Error('Window bootstrap unavailable')
  const invokeDesktop = createDesktopInvoker({
    shell: 'electrobun',
    connectFramework: async () => ({
      invoke: async () => {
        throw failure
      },
    }),
  })
  await expect(invokeDesktop('desktop_info')).rejects.toThrow(
    'This window lost its connection to Cortana Desktop. Quit and reopen Cortana to continue.'
  )
  failure = new Error('Desktop service is busy')
  await expect(invokeDesktop('desktop_info')).rejects.toThrow('Desktop service is busy')
})

test('the browser build refuses desktop commands', async () => {
  const invokeDesktop = createDesktopInvoker({ shell: null })
  await expect(invokeDesktop('desktop_info')).rejects.toThrow(
    'Desktop commands require Cortana Desktop'
  )
})
