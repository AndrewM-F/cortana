type ArchivePin = { name: string; url: string; size_bytes: number; sha256: string }
type DesktopStageOptions = {
  repositoryRoot: string
  packageRoot: string
  release: boolean
  importStagedMlx: boolean
  mlxWorkspace: string
  bridgeName: string
  cliName: string
  pin: () => ArchivePin
  builtExecutable: (messages: string, name: string) => string
  recentChangelog: (text: string) => string
  updateHelperSource: string
  stageVoice: (
    options: {
      mode: 'release' | 'development'
      intel: { appRoot: string; cacheDir: string } | undefined
    },
    signal: AbortSignal
  ) => Promise<{ status: string; reason?: string }>
  signal?: AbortSignal
}
export function runDesktopStageCli(
  options: Omit<DesktopStageOptions, 'signal'>
): Promise<void | undefined>
type InjectableStageOptions = Omit<
  DesktopStageOptions,
  'pin' | 'updateHelperSource' | 'mlxWorkspace'
> & {
  pin?: () => ArchivePin
  updateHelperSource?: string
  mlxWorkspace?: string
  env?: NodeJS.ProcessEnv
  stageUpdateHelper?: (directory: string) => string
  stageNativeRuntime?: (directory: string, signal: AbortSignal) => Promise<string>
  stageConnectors?: (signal: AbortSignal) => Promise<unknown>
  importMlxWorkspace?: (options: { root: string; workspace: string; sidecars: string }) => void
}
export function stageDesktop(options: InjectableStageOptions, signal?: AbortSignal): Promise<void>
