type Asset = { name: string; size: number; sha256: string }
type Store = {
  read(key: string): Promise<string | null>
  write(key: string, text: string): Promise<void>
}
type PublicReader = (
  path: string,
  headers?: Record<string, string>
) => Promise<{ status: number; headers: Headers; bytes: Uint8Array }>

export const FEED: string
export function releaseDocument(options: {
  tag: string
  publishedAt: string
  assets: Asset[]
}): string
export function ledgerDocument(
  current: string | null,
  options: { app: string; tag: string; sourceSha: string; publishedAt: string }
): string | null
export function r2Store(env: NodeJS.ProcessEnv): Store
export function publicFeed(fetchImpl?: typeof fetch, feed?: string): PublicReader
export function advanceGithubDaily(options: {
  app: 'adea' | 'cortana'
  tag: string
  sourceSha: string
  publishedAt: string
  assets: Asset[]
  store: Store
  readPublic: PublicReader
  log?: (message: string) => void
  attempts?: number
  wait?: (attempt: number) => Promise<void>
}): Promise<{ advanced: boolean; daily: string }>
