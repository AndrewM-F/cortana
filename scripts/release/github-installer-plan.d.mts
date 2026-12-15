export interface InstallerAsset {
  name: string
  size: number
  sha256: string
}
export const repository: string
export const feed: string
export function releaseIdentity(env: NodeJS.ProcessEnv): { tag: string; source: string }
export function installerPlan(input: {
  tag: string
  source: string
  requiredDownloads: unknown
  ledger: unknown
  daily: unknown
  release: unknown
}): InstallerAsset[]
