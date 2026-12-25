import { join } from 'node:path'
import { packagedSidecarPath } from '@adea-ai/app-framework/app-bundle'
import { createSidecar, type Sidecar } from '@adea-ai/app-framework/sidecar'

/** The Rust bridge (apps/desktop/core), shipped at `Resources/app/sidecars/<name>[.exe]`. */
export const BRIDGE_NAME = 'cortana-desktop-bridge'

/**
 * The bundled `cortana` command-line runtime. It ships beside the bridge but is
 * a plain executable, not a sidecar service: the bridge runs it for the
 * commands that need it.
 */
export const CLI_NAME = 'cortana'

type Env = Record<string, string | undefined>

/**
 * Locate the bridge: `CORTANA_DESKTOP_BRIDGE` when set (for development
 * against a cargo build), otherwise the copy scripts/stage.ts places in the
 * bundle. Pass the host entry's `import.meta.dir`.
 */
export function bridgeExecutable(
  entryDirectory: string,
  env: Env = Bun.env,
  platform: string = process.platform
): string {
  return packagedSidecarPath(entryDirectory, BRIDGE_NAME, platform, {
    override: env.CORTANA_DESKTOP_BRIDGE,
  })
}

/** Locate the `cortana` runtime the same way, overridden by `CORTANA_DESKTOP_CLI`. */
export function cliExecutable(
  entryDirectory: string,
  env: Env = Bun.env,
  platform: string = process.platform
): string {
  return packagedSidecarPath(entryDirectory, CLI_NAME, platform, {
    override: env.CORTANA_DESKTOP_CLI,
  })
}

/**
 * The connector workspace scripts/stage.ts bundles at
 * `Resources/app/cortana-connectors`; pass the host entry's `import.meta.dir`.
 */
export function connectorWorkspace(entryDirectory: string): string {
  return join(entryDirectory, '..', 'cortana-connectors')
}

/**
 * The host-owned bridge process; it respawns at most 3 times a minute. Calls
 * wait up to 75 s because the runtime proxy commands (`brain_*`) give the
 * Cortana runtime 65 s to answer.
 */
export function createBridge(options: {
  executable: string
  cliExecutable: string
  connectorWorkspace: string
  desktopVersion: string
  /** This shell's start-at-login entry name. */
  autostartName: string
  appLauncher: string
  env?: Env
  log?: (line: string) => void
}) {
  return createSidecar({
    name: 'Cortana desktop bridge',
    executable: options.executable,
    args: [
      '--desktop-version',
      options.desktopVersion,
      '--cortana-cli',
      options.cliExecutable,
      '--connector-workspace',
      options.connectorWorkspace,
      '--autostart-name',
      options.autostartName,
      '--app-launcher',
      options.appLauncher,
    ],
    ...(options.env === undefined ? {} : { env: options.env }),
    requestTimeoutMs: 75_000,
    restart: { maxRestarts: 3, windowMs: 60_000 },
    ...(options.log === undefined ? {} : { log: options.log }),
  })
}

/** Bridge commands the host calls itself at startup; the renderer cannot. */
export const STARTUP_BRIDGE_COMMANDS = [
  'desktop_connector_reconcile',
  'desktop_services_refresh',
] as const

/**
 * Ask core to repair a previously configured connector environment from the
 * bundled connector workspace when it has drifted (after an update). Core
 * decides whether anything is needed.
 */
export async function reconcileConnectors(
  bridge: Pick<Sidecar, 'call'>,
  log: (line: string) => void
): Promise<void> {
  const reply = await bridge.call('desktop_connector_reconcile', {})
  if (!reply.ok)
    log(`automatic connector environment reconciliation could not start: ${reply.error}`)
}

/** Above the five minutes the bridge gives the runtime, so its own error arrives. */
const SERVICE_REFRESH_TIMEOUT_MS = 6 * 60_000

/**
 * Ask core to bring installed background service definitions up to date after
 * an update. The runtime decides whether anything is needed and never installs
 * or starts a service. Called once per launch, so a failure waits for the next one.
 */
export async function refreshServices(
  bridge: Pick<Sidecar, 'call'>,
  log: (line: string) => void
): Promise<void> {
  const reply = await bridge.call(
    'desktop_services_refresh',
    {},
    { timeoutMs: SERVICE_REFRESH_TIMEOUT_MS }
  )
  if (!reply.ok) {
    log(`background service definitions could not be brought up to date: ${reply.error}`)
    return
  }
  const { refreshed, postponed } = reply.value as { refreshed: string[]; postponed: string[] }
  if (refreshed.length) log(`updated background service definitions: ${refreshed.join(', ')}`)
  if (postponed.length)
    log(`background service definitions in use, left for the next launch: ${postponed.join(', ')}`)
}
