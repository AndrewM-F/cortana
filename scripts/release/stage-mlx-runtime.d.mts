export const mlxStagingContract: Readonly<{
  requiredBundles: string[]
  optionalPrivacyBundles: Set<string>
  maxBytes: number
  maxEntries: number
  safeBundleName: (name: string) => string
  canonicalBundleInfo: (info: unknown) => Buffer
  privacySize: number
  privacySha256: string
  manifest: string
  infoMax: number
  bundleSetMismatch: (message: string) => Error
}>
export function stageBuiltMlxRuntime(options: {
  binaryDirectory: string
  sidecarDirectory: string
}): { executable: string; resourceBundles: string[] }
