import { expect, test } from 'bun:test'
import { createDesktopVoiceClient } from '@adea-ai/app-framework/voice'
import type { ServiceResult } from '@adea-ai/app-framework/service-registry'

import { voiceClient } from './client'
import { desktopFolderPicker, voiceTransport } from './transport'

function framework(results: Record<string, ServiceResult>) {
  const calls: [string, unknown][] = []
  return {
    calls,
    connect: async () => ({
      invoke: async (name: string, input: unknown) => {
        calls.push([name, input])
        return results[name] ?? { ok: false as const, code: 'unknown_service' as const }
      },
    }),
  }
}

test('the voice transport returns a service value and keeps a service error typed', async () => {
  const shell = framework({
    'voice.permission': { ok: true, value: { state: 'granted' } },
    'voice.speak': {
      ok: false,
      code: 'service_error',
      error: { code: 'busy', message: 'Already speaking.' },
    },
  })
  const transport = voiceTransport(shell.connect)
  expect(await transport.invoke('voice.permission', { request: false })).toEqual({
    state: 'granted',
  })
  const failure = await transport.invoke('voice.speak', { text: 'hi' }).catch((error) => error)
  expect(failure).toMatchObject({ code: 'busy', message: 'Already speaking.' })
  expect(shell.calls).toEqual([
    ['voice.permission', { request: false }],
    ['voice.speak', { text: 'hi' }],
  ])
})

for (const code of ['unknown_service', 'invalid_input', 'unauthorized', 'service_failed'] as const)
  test(`a ${code} framework failure is unavailable`, async () => {
    const shell = framework({ 'voice.locales': { ok: false, code } })
    const failure = await voiceTransport(shell.connect)
      .invoke('voice.locales', null)
      .catch((error) => error)
    expect(failure).toMatchObject({ code: 'unavailable' })
  })

test('the desktop voice client turns a shell error into a typed VoiceError', async () => {
  const shell = framework({
    'voice.permission': {
      ok: false,
      code: 'service_error',
      error: { code: 'denied', message: 'Microphone access is off.' },
    },
  })
  const client = createDesktopVoiceClient({ transport: voiceTransport(shell.connect) })
  const failure = await client.permission(true).catch((error) => error)
  // The framework client rethrows it as its VoiceError with the shell's code.
  expect(failure).toMatchObject({
    name: 'VoiceError',
    code: 'denied',
    message: 'Microphone access is off.',
  })
  client.dispose()
})

test('a browser gets one shared web voice client', () => {
  expect(voiceClient().platform).toBe('web')
  expect(voiceClient()).toBe(voiceClient())
})

test('the folder picker asks the shell for a directory', async () => {
  const picked = framework({ desktop_path_pick: { ok: true, value: '/synthetic/models' } })
  expect(await desktopFolderPicker(picked.connect)()).toBe('/synthetic/models')
  expect(picked.calls).toEqual([['desktop_path_pick', { kind: 'directory' }]])
  const cancelled = framework({ desktop_path_pick: { ok: true, value: null } })
  expect(await desktopFolderPicker(cancelled.connect)()).toBeUndefined()
})
