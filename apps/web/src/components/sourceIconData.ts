import {
  Bot,
  CalendarDays,
  Cloud,
  Code2,
  Database,
  Folder,
  GitBranch,
  Mail,
  MessageCircle,
  StickyNote,
} from 'lucide-solid'
import {
  siApple,
  siDiscord,
  siGithub,
  siGmail,
  siGoogledrive,
  siGooglecalendar,
} from 'simple-icons'
import type { SimpleIcon } from 'simple-icons'
import type { SourceKind } from '../types'

type BrandGlyph = Pick<SimpleIcon, 'path' | 'hex'>
type SourceKindMetadata = {
  icon: typeof Folder
  brand?: BrandGlyph
  displayName: string
}

// Slack was removed from the current Simple Icons release. Keep the official
// CC0-era path local so the connector retains its brand mark without adding a
// second icon package to the bundle.
const slackBrand: BrandGlyph = {
  hex: '4A154B',
  path: 'M5.042 15.165a2.528 2.528 0 0 1-2.52 2.523A2.528 2.528 0 0 1 0 15.165a2.527 2.527 0 0 1 2.522-2.52h2.52v2.52zM6.313 15.165a2.527 2.527 0 0 1 2.521-2.52 2.527 2.527 0 0 1 2.521 2.52v6.313A2.528 2.528 0 0 1 8.834 24a2.528 2.528 0 0 1-2.521-2.522v-6.313zM8.834 5.042a2.528 2.528 0 0 1-2.521-2.52A2.528 2.528 0 0 1 8.834 0a2.528 2.528 0 0 1 2.521 2.522v2.52H8.834zM8.834 6.313a2.528 2.528 0 0 1 2.521 2.521 2.528 2.528 0 0 1-2.521 2.521H2.522A2.528 2.528 0 0 1 0 8.834a2.528 2.528 0 0 1 2.522-2.521h6.312zM18.956 8.834a2.528 2.528 0 0 1 2.522-2.521A2.528 2.528 0 0 1 24 8.834a2.528 2.528 0 0 1-2.522 2.521h-2.522V8.834zM17.688 8.834a2.528 2.528 0 0 1-2.523 2.521 2.527 2.527 0 0 1-2.52-2.521V2.522A2.527 2.527 0 0 1 15.165 0a2.528 2.528 0 0 1 2.523 2.522v6.312zM15.165 18.956a2.528 2.528 0 0 1 2.523 2.522A2.527 2.527 0 0 1 15.165 24a2.527 2.527 0 0 1-2.52-2.522v-2.522h2.52zM15.165 17.688a2.527 2.527 0 0 1-2.52-2.523 2.526 2.526 0 0 1 2.52-2.52h6.313A2.527 2.527 0 0 1 24 15.165a2.528 2.528 0 0 1-2.522 2.523h-6.313z',
}

export const sourceKindMetadata: Readonly<Record<SourceKind, SourceKindMetadata>> = {
  filesystem: { icon: Code2, displayName: 'Files & code' },
  'apple-notes': { icon: StickyNote, brand: siApple, displayName: 'Apple Notes' },
  buzz: { icon: Bot, displayName: 'Buzz' },
  'google-drive': { icon: Cloud, brand: siGoogledrive, displayName: 'Google Drive' },
  gmail: { icon: Mail, brand: siGmail, displayName: 'Gmail' },
  'google-calendar': {
    icon: CalendarDays,
    brand: siGooglecalendar,
    displayName: 'Google Calendar',
  },
  github: { icon: GitBranch, brand: siGithub, displayName: 'GitHub code' },
  slack: { icon: MessageCircle, brand: slackBrand, displayName: 'Slack' },
  discord: { icon: MessageCircle, brand: siDiscord, displayName: 'Discord' },
  external: { icon: Database, displayName: 'External source' },
}

function metadataForKind(kind: string): SourceKindMetadata | undefined {
  return Object.hasOwn(sourceKindMetadata, kind)
    ? sourceKindMetadata[kind as SourceKind]
    : undefined
}

export function sourceIconForKind(kind: string) {
  return metadataForKind(kind)?.icon ?? Database
}

export function sourceBrandForKind(kind: string): BrandGlyph | undefined {
  return metadataForKind(kind)?.brand
}

/** Stable human-facing labels; raw source IDs remain available in Advanced settings. */
export function sourceDisplayName(kind: string, fallback: string): string {
  if (kind === 'indexed') return fallback
  return metadataForKind(kind)?.displayName ?? 'External source'
}
