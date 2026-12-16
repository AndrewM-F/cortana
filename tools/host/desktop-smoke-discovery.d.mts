type Options = {
  packageRoot: string
  buildDirectory: string
  environment: 'dev' | 'stable'
  timeoutMs: number
  signal?: AbortSignal
  findLauncher: (paths: string[]) => string
  run: (
    launcher: string,
    timeoutMs: number,
    reportToFile: boolean,
    signal: AbortSignal
  ) => Promise<void>
}
export function runSmokeDiscovery(options: Options): Promise<void>
