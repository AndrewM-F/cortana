export function verifyVoiceArchive(options: {
  script: string
  cwd: string
  appRoot: string
  archive: string
  appName: string
  target: 'macos-arm64' | 'macos-x64'
  signal?: AbortSignal
}): Promise<void>
