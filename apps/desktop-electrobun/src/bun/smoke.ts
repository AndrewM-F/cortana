/**
 * Launch smoke hook for CI. With `CORTANA_DESKTOP_SMOKE=1` the host starts as
 * usual (window, loopback host, bridge), asks the bridge for `desktop_info`,
 * prints one `CORTANA_DESKTOP_SMOKE_RESULT=` line and exits: 0 when the bridge
 * answered with a well-formed reply, 1 otherwise, 2 when the watchdog fires.
 * scripts/smoke.ts launches the built app and waits for that line.
 */
import type { Sidecar } from '@adea-ai/app-framework/sidecar'

export const SMOKE_ENV = 'CORTANA_DESKTOP_SMOKE'
export const SMOKE_RESULT_FILE_ENV = 'CORTANA_DESKTOP_SMOKE_RESULT_FILE'
export const SMOKE_RESULT_PREFIX = 'CORTANA_DESKTOP_SMOKE_RESULT='
export const SMOKE_STAGE_PREFIX = 'CORTANA_DESKTOP_SMOKE_STAGE='
export const SMOKE_RENDERER_PREFIX = 'CORTANA_DESKTOP_SMOKE_RENDERER='

export function smokeRequested(env: Record<string, string | undefined> = Bun.env): boolean {
  return env[SMOKE_ENV] === '1'
}

type DesktopInfo = { desktop_version: string; backend_origin: string; platform: string }

function isDesktopInfo(value: unknown): value is DesktopInfo {
  if (typeof value !== 'object' || value === null) return false
  const record = value as Record<string, unknown>
  return (
    typeof record.desktop_version === 'string' &&
    record.desktop_version !== '' &&
    typeof record.backend_origin === 'string' &&
    typeof record.platform === 'string'
  )
}

/** Ask the bridge for `desktop_info` and report it; resolves true on success. */
export async function runDesktopSmoke(options: {
  bridge: Pick<Sidecar, 'call'>
  expectedVersion: string
  write(line: string): void
}): Promise<boolean> {
  options.write(`${SMOKE_STAGE_PREFIX}desktop-info`)
  const reply = await options.bridge.call('desktop_info')
  if (!reply.ok) {
    options.write(
      `${SMOKE_RESULT_PREFIX}fail ${JSON.stringify({ reason: reply.reason, error: reply.error })}`
    )
    return false
  }
  if (!isDesktopInfo(reply.value) || reply.value.desktop_version !== options.expectedVersion) {
    options.write(`${SMOKE_RESULT_PREFIX}fail ${JSON.stringify({ unexpected: reply.value })}`)
    return false
  }
  options.write(`${SMOKE_RESULT_PREFIX}pass ${JSON.stringify(reply.value)}`)
  return true
}

/**
 * Track whether the window's renderer fetched the client from the host. It is
 * reported, not required: the bridge reply is the smoke contract.
 */
export function createRendererWatch() {
  let seen = false
  let notify: (() => void) | undefined
  return {
    observe(kind: string): void {
      if (kind !== 'client' || seen) return
      seen = true
      notify?.()
    },
    /** Resolve true once the renderer requested the client, false after `timeoutMs`. */
    wait(timeoutMs: number): Promise<boolean> {
      if (seen) return Promise.resolve(true)
      return new Promise((resolve) => {
        const timer = setTimeout(() => resolve(seen), timeoutMs)
        notify = () => {
          clearTimeout(timer)
          resolve(true)
        }
      })
    },
  }
}
