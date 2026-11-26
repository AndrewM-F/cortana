type HostedIdentityEnv = Readonly<Record<string, string | undefined>>
type Host = Readonly<{ platform: string; arch: string }>
type OptionalIdentity = Readonly<{ env?: HostedIdentityEnv; host?: Host }>

export function shouldImportMlxRelease(
  options: Readonly<{ release: boolean }> & OptionalIdentity
): boolean
export function sealMlxWorkspace(
  options: Readonly<{ root: string; workspace: string }> & OptionalIdentity
): void
export function importMlxWorkspace(
  options: Readonly<{ root: string; workspace: string; sidecars: string }> & OptionalIdentity
): void
