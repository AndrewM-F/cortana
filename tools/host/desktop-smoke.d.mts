type Options = {
  launcher: string
  timeoutMs: number
  reportToFile: boolean
  expectedVersion?: string
  hostedMacBundle?: string
  signal?: AbortSignal
  smokeEnv: string
  resultFileEnv: string
  resultPrefix: string
  rendererPrefix: string
  verdict: (output: string) => string | undefined
}
export function runDesktopSmoke(options: Options): Promise<void>
export function runDesktopSmokeCli(
  operation: (signal: AbortSignal) => Promise<void>
): Promise<void | undefined>
