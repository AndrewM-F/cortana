export type HostedDesktopPlatform =
  | 'linux-x64'
  | 'linux-arm64'
  | 'macos-arm64'
  | 'macos-x64'
  | 'windows-x64'

export const platforms: Record<HostedDesktopPlatform, readonly string[]>

export function hostedDesktopIdentity(
  env: NodeJS.ProcessEnv,
  host?: { platform: string; arch: string }
): {
  app: 'cortana'
  tag: string
  sourceSha: string
  platform: HostedDesktopPlatform
  gitlabPipelineId: string
  githubRunId: string
  githubRunAttempt: string
}

export function assetNames(tag: string, platform: HostedDesktopPlatform): string[]
