import { packagedSidecarPath } from '@adea-ai/app-framework/app-bundle'
import { createSidecar } from '@adea-ai/app-framework/sidecar'

/** The Rust bridge (apps/desktop/core), shipped at `Resources/app/sidecars/<name>[.exe]`. */
export const BRIDGE_NAME = 'cortana-desktop-bridge'

/**
 * Locate the bridge: `CORTANA_DESKTOP_BRIDGE` when set (for development
 * against a cargo build), otherwise the copy scripts/stage.ts places in the
 * bundle. Pass the host entry's `import.meta.dir`.
 */
export function bridgeExecutable(
  entryDirectory: string,
  env: Record<string, string | undefined> = Bun.env,
  platform: string = process.platform
): string {
  const override = env.CORTANA_DESKTOP_BRIDGE
  if (override !== undefined && override !== '') return override
  return packagedSidecarPath(entryDirectory, BRIDGE_NAME, platform)
}

/**
 * The host-owned bridge process; it respawns at most 3 times a minute. Calls
 * wait up to 75 s because the runtime proxy commands (`brain_*`) give the
 * Cortana runtime 65 s to answer.
 */
export function createBridge(options: {
  executable: string
  desktopVersion: string
  env?: Record<string, string | undefined>
  log?: (line: string) => void
}) {
  return createSidecar({
    name: 'Cortana desktop bridge',
    executable: options.executable,
    args: ['--desktop-version', options.desktopVersion],
    ...(options.env === undefined ? {} : { env: options.env }),
    requestTimeoutMs: 75_000,
    restart: { maxRestarts: 3, windowMs: 60_000 },
    ...(options.log === undefined ? {} : { log: options.log }),
  })
}

export type Bridge = ReturnType<typeof createBridge>
