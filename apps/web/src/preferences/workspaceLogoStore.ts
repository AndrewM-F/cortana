const STORAGE_KEY = 'cortana.workspace-logos.v1'
const LOGO_EVENT = 'cortana:workspace-logo'
export const MAX_LOGO_BYTES = 200_000
// Base64 encodes every 3 bytes as 4 characters, so the exact encoded payload
// for a MAX_LOGO_BYTES file is 4 * ceil(MAX_LOGO_BYTES / 3). The extra 64
// characters leave room for the data:image/...;base64, prefix so any file
// that passes the byte-size check in readWorkspaceLogoFile also passes
// validation here.
const MAX_LOGO_DATA_URL_LENGTH = 4 * Math.ceil(MAX_LOGO_BYTES / 3) + 64

type WorkspaceLogoMap = Record<string, string>

// The stored map holds base64 data URLs (up to 200 KB each), so parsing it
// per reader is measurable work. Every WorkspaceLogo mount and every
// LOGO_EVENT broadcast calls readLogoMap; localStorage lookups are cheap, so
// cache the parsed map keyed by the raw string, clear(), external writes,
// and same-document mutations all change the string and reparse naturally.
let lastLogoMapRaw: string | null = null
let lastLogoMap: WorkspaceLogoMap | null = null

function readLogoMap(): WorkspaceLogoMap {
  let raw: string | null
  try {
    if (typeof localStorage === 'undefined') return {}
    raw = localStorage.getItem(STORAGE_KEY)
  } catch {
    return {}
  }
  if (lastLogoMap && raw === lastLogoMapRaw) return lastLogoMap
  try {
    const parsed: unknown = JSON.parse(raw || '{}')
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      lastLogoMapRaw = raw
      lastLogoMap = {}
      return lastLogoMap
    }
    lastLogoMapRaw = raw
    lastLogoMap = Object.fromEntries(
      Object.entries(parsed).filter(
        ([key, value]) =>
          /^[a-z0-9][a-z0-9_-]*$/.test(key) &&
          typeof value === 'string' &&
          isWorkspaceLogoDataUrl(value)
      )
    )
    return lastLogoMap
  } catch {
    return {}
  }
}

export function isWorkspaceLogoDataUrl(value: string): boolean {
  return (
    value.length <= MAX_LOGO_DATA_URL_LENGTH &&
    /^data:image\/(?:png|jpeg|webp|gif);base64,[A-Za-z0-9+/=]+$/.test(value)
  )
}

export function readWorkspaceLogo(workspaceId: string): string | null {
  return readLogoMap()[workspaceId] ?? null
}

export function writeWorkspaceLogo(workspaceId: string, logo: string | null): void {
  if (!/^[a-z0-9][a-z0-9_-]*$/.test(workspaceId)) return
  const next = { ...readLogoMap() }
  if (logo && isWorkspaceLogoDataUrl(logo)) next[workspaceId] = logo
  else delete next[workspaceId]
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(next))
    if (typeof window !== 'undefined') window.dispatchEvent(new CustomEvent(LOGO_EVENT))
  } catch {
    // A presentation logo is optional; keep the current in-memory view alive
    // when storage is unavailable or full.
  }
}

export function moveWorkspaceLogo(fromId: string, toId: string): void {
  const logo = readWorkspaceLogo(fromId)
  if (!logo || fromId === toId) return
  writeWorkspaceLogo(toId, logo)
  // Keep the only copy when storage had no room for the second one.
  if (readWorkspaceLogo(toId) === logo) writeWorkspaceLogo(fromId, null)
}

export { LOGO_EVENT }
