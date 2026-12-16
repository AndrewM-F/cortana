type HostedIdentityEnv = Readonly<Record<string, string | undefined>>
type Host = Readonly<{ platform: string; arch: string }>
type OptionalIdentity = Readonly<{ env?: HostedIdentityEnv; host?: Host }>

export const mlxHandoffContract: Readonly<{
  receiptName: string
  schema: string
  lock: string
  lockPath: string
  positive: RegExp
  maxBytes: number
  maxManifest: number
  maxEntries: number
  safeFilename: RegExp
  identity: (env: HostedIdentityEnv, host: Host) => Record<string, string | undefined>
  stagingContract: typeof import('./stage-mlx-runtime.mjs').mlxStagingContract
}>

export function shouldImportMlxRelease(
  options: Readonly<{ release: boolean }> & OptionalIdentity
): boolean
export function sealMlxWorkspace(
  options: Readonly<{ root: string; workspace: string }> & OptionalIdentity
): void
export function importMlxWorkspace(
  options: Readonly<{ root: string; workspace: string; sidecars: string }> & OptionalIdentity
): void
