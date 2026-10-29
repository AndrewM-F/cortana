import { join } from 'node:path'

export const BRIDGE_BINARY_NAME = 'cortana-desktop-bridge'

/**
 * Locate the bridge executable: `CORTANA_DESKTOP_BRIDGE` when set (for
 * development against a cargo build), otherwise the copy that
 * scripts/stage.ts places in the app bundle next to the client.
 */
export function bridgeBinaryPath(
  appDirectory: string,
  env: Record<string, string | undefined> = Bun.env,
  platform: string = process.platform
): string {
  const override = env.CORTANA_DESKTOP_BRIDGE
  if (override !== undefined && override !== '') return override
  return join(appDirectory, 'bridge', BRIDGE_BINARY_NAME + (platform === 'win32' ? '.exe' : ''))
}
