export function stageVoice(options: {
  script: string
  appRoot: string
  outDir: string
  cacheDir: string
  mode: 'release' | 'development'
  signal?: AbortSignal
  rename?: typeof import('node:fs/promises').rename
}): Promise<{ status: string; reason?: string }>

export function writeVoiceReceipt(path: string, result: unknown): Promise<void>
