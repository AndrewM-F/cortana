import { dirname, join } from 'node:path'
import { packagedSidecarPath } from '@adea-ai/app-framework/app-bundle'
import { createSidecar, type Sidecar } from '@adea-ai/app-framework/sidecar'

/** The Rust bridge (apps/desktop/core), shipped at `Resources/app/sidecars/<name>[.exe]`. */
export const BRIDGE_NAME = 'cortana-desktop-bridge'

/**
 * The bundled `cortana` command-line runtime. It ships beside the bridge but is
 * a plain executable, not a sidecar service: the bridge runs it for the
 * commands that need it, as the Tauri shell does.
 */
export const CLI_NAME = 'cortana'

type Env = Record<string, string | undefined>

function bundledExecutable(
  entryDirectory: string,
  name: string,
  override: string | undefined,
  platform: string
): string {
  if (override !== undefined && override !== '') return override
  return packagedSidecarPath(entryDirectory, name, platform)
}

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
  return bundledExecutable(entryDirectory, BRIDGE_NAME, env.CORTANA_DESKTOP_BRIDGE, platform)
}

/** Locate the `cortana` runtime the same way, overridden by `CORTANA_DESKTOP_CLI`. */
export function cliExecutable(
  entryDirectory: string,
  env: Env = Bun.env,
  platform: string = process.platform
): string {
  return bundledExecutable(entryDirectory, CLI_NAME, env.CORTANA_DESKTOP_CLI, platform)
}

/**
 * The connector workspace scripts/stage.ts bundles at
 * `Resources/app/cortana-connectors`; pass the host entry's `import.meta.dir`.
 */
export function connectorWorkspace(entryDirectory: string): string {
  return join(entryDirectory, '..', 'cortana-connectors')
}

/**
 * What start at login launches: Electrobun's launcher, beside the bundled Bun
 * that runs this host (`Contents/MacOS` on macOS, `bin` elsewhere).
 */
export function appLauncher(
  execPath: string = process.execPath,
  platform: string = process.platform
): string {
  return join(dirname(execPath), platform === 'win32' ? 'launcher.exe' : 'launcher')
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
  /** This shell's start-at-login entry name, distinct from the Tauri shell's. */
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

export type Bridge = ReturnType<typeof createBridge>

/** Bridge commands the host calls itself at startup; the renderer cannot. */
export const STARTUP_BRIDGE_COMMANDS = ['desktop_connector_reconcile'] as const

/**
 * Ask core to repair a previously configured connector environment from the
 * bundled connector workspace when it has drifted (after an update), as the
 * Tauri shell's setup hook does. Core decides whether anything is needed.
 */
export async function reconcileConnectors(
  bridge: Pick<Sidecar, 'call'>,
  log: (line: string) => void
): Promise<void> {
  const reply = await bridge.call('desktop_connector_reconcile', {})
  if (!reply.ok)
    log(`automatic connector environment reconciliation could not start: ${reply.error}`)
}
