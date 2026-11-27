import type { ConfiguredSourceSummary, DesktopSourceJob } from './types'

/**
 * The built-in connector manifests the catalog lists. Kept in step with the
 * runtime's `SUPPORTED_SOURCE_KINDS` (crates/core/src/config.rs) by
 * connectorCatalog.test.ts; `external` is the bring-your-own connector and is
 * not a built-in.
 */
export const BUILTIN_CONNECTORS = [
  { kind: 'filesystem', name: 'Files & code', category: 'Files', detail: 'Local folders' },
  { kind: 'apple-notes', name: 'Apple Notes', category: 'Notes', detail: 'macOS notes' },
  { kind: 'google-drive', name: 'Google Drive', category: 'Files', detail: 'Docs and files' },
  { kind: 'gmail', name: 'Gmail', category: 'Mail & calendar', detail: 'Mail threads' },
  {
    kind: 'google-calendar',
    name: 'Google Calendar',
    category: 'Mail & calendar',
    detail: 'Events',
  },
  { kind: 'github', name: 'GitHub code', category: 'Code', detail: 'Repositories' },
  { kind: 'gitlab', name: 'GitLab code', category: 'Code', detail: 'Repositories' },
  {
    kind: 'gitlab-activity',
    name: 'GitLab activity',
    category: 'Code',
    detail: 'Issues and merge requests',
  },
  { kind: 'slack', name: 'Slack', category: 'Chat', detail: 'Channels' },
  { kind: 'discord', name: 'Discord', category: 'Chat', detail: 'Servers and channels' },
  { kind: 'buzz', name: 'Buzz', category: 'Chat', detail: 'Communities' },
  { kind: 'website', name: 'Website', category: 'Web', detail: 'Sitemaps and pages' },
] as const

type ConnectorManifest = (typeof BUILTIN_CONNECTORS)[number]
export type ConnectorState = 'failing' | 'installed' | 'available'
export type ConnectorSourceState = 'failing' | 'needs-sign-in' | 'ok' | 'paused'

type ConnectorSource = {
  name: string
  project: string
  state: ConnectorSourceState
  error: string | null
}

export type ConnectorStatus = {
  manifest: ConnectorManifest
  state: ConnectorState
  sources: ConnectorSource[]
}

type ConfiguredSource = { name: string; kind: string; project: string; enabled: boolean }

function latestJob(
  jobs: readonly DesktopSourceJob[],
  source: ConfiguredSource,
  summary: ConfiguredSourceSummary | undefined
): DesktopSourceJob | undefined {
  let latest: DesktopSourceJob | undefined
  for (const job of jobs) {
    if (job.project !== source.project) continue
    if (job.source !== source.name && job.source !== summary?.source) continue
    if (!latest || job.started_at_unix_seconds > latest.started_at_unix_seconds) latest = job
  }
  return latest
}

function sourceState(
  source: ConfiguredSource,
  summary: ConfiguredSourceSummary | undefined,
  job: DesktopSourceJob | undefined
): Pick<ConnectorSource, 'state' | 'error'> {
  if (job?.status === 'failed') return { state: 'failing', error: job.summary || null }
  // A newer successful job supersedes an older failed validation.
  const validation = summary?.validation
  const jobIsNewer =
    job?.status === 'succeeded' &&
    validation != null &&
    job.started_at_unix_seconds * 1000 >= Date.parse(validation.validated_at)
  if (validation?.status === 'failed' && !jobIsNewer) {
    return { state: 'failing', error: validation.error }
  }
  const authorization = summary?.authorization
  if (
    authorization &&
    (authorization.setup_required || (authorization.method !== 'none' && !authorization.authorized))
  ) {
    return { state: 'needs-sign-in', error: null }
  }
  return { state: source.enabled ? 'ok' : 'paused', error: null }
}

/** Every built-in connector with the state of its configured sources. */
export function connectorStatuses(
  sources: readonly ConfiguredSource[],
  summaries: readonly ConfiguredSourceSummary[] = [],
  jobs: readonly DesktopSourceJob[] = []
): ConnectorStatus[] {
  return BUILTIN_CONNECTORS.map((manifest) => {
    const configured = sources
      .filter((source) => source.kind === manifest.kind)
      .map((source) => {
        const summary = summaries.find(
          (item) => item.name === source.name && item.project === source.project
        )
        const { state, error } = sourceState(source, summary, latestJob(jobs, source, summary))
        return { name: source.name, project: source.project, state, error }
      })
    const state: ConnectorState =
      configured.length === 0
        ? 'available'
        : configured.some(
              (source) => source.state === 'failing' || source.state === 'needs-sign-in'
            )
          ? 'failing'
          : 'installed'
    return { manifest, state, sources: configured }
  })
}
