type Options = {
  mode?: string
  launcher?: string
  launchVersion?: string
  launch: (launcher: string, version: string, signal: AbortSignal) => Promise<void>
  launchMac: (bundle: string, version: string, signal: AbortSignal) => Promise<void>
}
export function runHostedPreviewCli(options: Options): Promise<void | undefined>
