import { buildAgentContext, estimateTokens } from '../context'
import {
  desktopUpdateChannelService,
  parseDesktopUpdateStatus,
  type DesktopServiceInvoke,
  type UpdateChannel,
} from '@adea-ai/app-framework/update-adapter'
import { createDesktopInvoker, detectDesktopShell } from './desktopTransport'
import { safeSourceLink } from '../sourceLinks'
import {
  parseAnswerResponse,
  parseBrainDocument,
  parseBrainDocumentPage,
  parseBrainStatus,
  parseContextBundle,
  parseDesktopReadiness,
  parseDesktopInstallJob,
  parseDesktopSourceJob,
  parseDesktopServiceReport,
  parseDesktopSettings,
  parseReflectResponse,
} from './responseParsers'
import { requireDesktop } from './requireDesktop'
import type {
  AnswerResponse,
  BrainDocument,
  BrainDocumentPage,
  BrainGraphPage,
  BrainStatus,
  ContextBundle,
  DesktopInstallJob,
  DesktopInfo,
  DesktopReadiness,
  DesktopServiceReport,
  DesktopSettings,
  DesktopSettingsUpdate,
  DesktopSourceJob,
  DesktopUpdate,
  DesktopSetupOpen,
  ReflectResponse,
} from '../types'

const demoMode = new URLSearchParams(window.location.search).get('demo')
export const isDemoMode = demoMode !== null
const isLargeDemoMode = demoMode === 'large'
// A synthetic 10k-node paged graph for the map performance check.
const isGraphScaleDemoMode = demoMode === 'graph-scale'
/** The desktop shell hosting this renderer: Electrobun, or none (browser). */
const desktopShell = detectDesktopShell()
export const isDesktopApp = desktopShell !== null
const invokeDesktopCommand = createDesktopInvoker({ shell: desktopShell })

let tokenPromptInFlight: Promise<string | null> | null = null
let tokenPromptsAnswered = 0
let tokenPromptDismissed = false

export async function getDesktopSettings(): Promise<DesktopSettings> {
  requireDesktop(isDesktopApp, 'Settings are')
  return parseDesktopSettings(await invokeDesktop<DesktopSettings>('desktop_settings_get'))
}

export async function saveDesktopSettings(update: DesktopSettingsUpdate): Promise<DesktopSettings> {
  requireDesktop(isDesktopApp, 'Settings are')
  return parseDesktopSettings(
    await invokeDesktop<DesktopSettings>('desktop_settings_save', { update })
  )
}

export async function invokeDesktopInstallerJob(
  command: string,
  args?: Record<string, unknown>
): Promise<DesktopInstallJob> {
  return parseDesktopInstallJob(await invokeDesktop<DesktopInstallJob>(command, args))
}

export async function scanDesktopReadiness(): Promise<DesktopReadiness> {
  requireDesktop(isDesktopApp, 'Readiness is')
  return parseDesktopReadiness(await invokeDesktop<DesktopReadiness>('desktop_readiness_scan'))
}

export async function getDesktopInfo(): Promise<DesktopInfo> {
  requireDesktop(isDesktopApp, 'Desktop information is')
  return invokeDesktop<DesktopInfo>('desktop_info')
}

export async function getDesktopServices(): Promise<DesktopServiceReport> {
  requireDesktop(isDesktopApp, 'Service status is')
  return parseDesktopServiceReport(await invokeDesktop<unknown>('desktop_services_status'))
}

export async function runDesktopServicesActionAll(
  action: 'start' | 'stop' | 'restart'
): Promise<DesktopServiceReport> {
  requireDesktop(isDesktopApp, 'Service control is')
  return parseDesktopServiceReport(
    await invokeDesktop<DesktopServiceReport>('desktop_services_action_all', {
      action,
      approved: true,
    })
  )
}

/**
 * The `desktop_update_*` services, for the framework's update adapter; outside Cortana
 * Desktop every call is refused.
 */
export const invokeDesktopUpdate: DesktopServiceInvoke = async (command, args) => {
  requireDesktop(isDesktopApp, 'Updates are')
  return invokeDesktop<unknown>(command, args)
}

export async function getDesktopUpdate(): Promise<DesktopUpdate> {
  return parseDesktopUpdateStatus(await invokeDesktopUpdate('desktop_update_status'))
}

export type DesktopUpdateChannel = UpdateChannel

const desktopUpdateChannels = desktopUpdateChannelService(invokeDesktopUpdate)

export async function getDesktopUpdateChannel(): Promise<DesktopUpdateChannel> {
  if (!isDesktopApp) return 'stable'
  return desktopUpdateChannels.channel()
}

export async function saveDesktopUpdateChannel(
  channel: DesktopUpdateChannel
): Promise<DesktopUpdateChannel> {
  return desktopUpdateChannels.setChannel(channel)
}

export async function openDesktopUrl(url: string): Promise<void> {
  requireDesktop(isDesktopApp, 'Desktop URL opens are')
  const safe = safeSourceLink(url, { allowLocalFile: true })
  if (!safe) throw new Error('Unsupported or unsafe source link')
  // Web links go to the framework's system-browser service; the bridge keeps the schemes only
  // it validates (file:, mailto:, slack:, notes:, buzz:).
  if (/^https?:/i.test(safe)) {
    const { opened } = await invokeDesktop<{ opened: boolean }>('shell.open-external', {
      url: safe,
    })
    if (!opened) throw new Error('The system browser did not open the link')
    return
  }
  return invokeDesktop<void>('desktop_url_open', { url: safe })
}

export async function getDesktopInstaller(id: string): Promise<DesktopInstallJob> {
  requireDesktop(isDesktopApp, 'Installer is')
  return invokeDesktopInstallerJob('desktop_installer_status', { id })
}

export async function invokeDesktopSourceJob(
  command: string,
  args?: Record<string, unknown>
): Promise<DesktopSourceJob> {
  return parseDesktopSourceJob(await invokeDesktop<DesktopSourceJob>(command, args))
}

/** Sync a source again and remove its kept documents if it is still empty. */
export async function startDesktopEmptiedRemoval(source: string): Promise<DesktopSourceJob> {
  requireDesktop(isDesktopApp, 'Removing documents is')
  return invokeDesktopSourceJob('desktop_source_emptied_remove_start', {
    source,
    approved: true,
  })
}

export async function startDesktopSourceAuthorization(source: string): Promise<DesktopSourceJob> {
  requireDesktop(isDesktopApp, 'Source authorization is')
  return invokeDesktopSourceJob('desktop_source_authorization_start', { source })
}

export async function openDesktopSourceSetup(source: string): Promise<DesktopSetupOpen> {
  requireDesktop(isDesktopApp, 'Source setup is')
  return invokeDesktop<DesktopSetupOpen>('desktop_source_setup_open', { source })
}

export async function getDesktopSourceValidation(id: string): Promise<DesktopSourceJob> {
  requireDesktop(isDesktopApp, 'Source validation is')
  return invokeDesktopSourceJob('desktop_source_validation_status', { id })
}

export async function getDesktopSourceJobs(): Promise<DesktopSourceJob[]> {
  requireDesktop(isDesktopApp, 'Source jobs are')
  return invokeDesktop<DesktopSourceJob[]>('desktop_source_jobs_status')
}

export async function cancelDesktopSourceValidation(id: string): Promise<DesktopSourceJob> {
  requireDesktop(isDesktopApp, 'Source validation is')
  return invokeDesktopSourceJob('desktop_source_validation_cancel', { id })
}

const STATUS_WARMUP_MESSAGE = 'Cortana is warming up; live status will be available shortly'

export async function getStatus(
  signal?: AbortSignal,
  options: { background?: boolean } = {}
): Promise<BrainStatus> {
  if (isDemoMode) return (await import('../demo/demo')).demoStatus
  if (isDesktopApp)
    return parseBrainStatus(await invokeDesktop<unknown>('brain_status', undefined, signal))
  const response = await authorizedFetch('/v1/status', { signal }, options)
  if (!response.ok) {
    // A local embedding restart can temporarily block the first statistics
    // snapshot while the model warms. Preserve the server's bounded retry
    // guidance instead of labeling a healthy-but-warming index as offline.
    if (response.status === 503) {
      // The server wraps the message in its JSON error envelope; older
      // servers sent it as bare text.
      const body = (await response.text().catch(() => '')).trim()
      let detail = body
      try {
        const envelope: unknown = JSON.parse(body)
        if (envelope && typeof envelope === 'object' && 'message' in envelope) {
          detail = String(envelope.message).trim()
        }
      } catch {}
      if (detail === STATUS_WARMUP_MESSAGE) throw new Error(detail)
    }
    throw new Error(`Status request failed (${response.status})`)
  }
  return parseBrainStatus(await response.json())
}

export async function getContext(
  query: string,
  project?: string,
  source?: string,
  signal?: AbortSignal
): Promise<ContextBundle> {
  if (isDemoMode) {
    const { demoEvidence } = await import('../demo/demo')
    const evidence = demoEvidence
      .filter((item) => !source || item.source === source)
      // oxlint-disable-next-line unicorn/no-array-sort -- filter returns a fresh array
      .sort((left, right) => right.score - left.score)
    const context = buildAgentContext(query, evidence)
    return {
      query,
      context,
      evidence,
      metrics: {
        retrieved: evidence.length,
        included: evidence.length,
        omitted: 0,
        estimated_tokens: estimateTokens(context),
        max_tokens: 8000,
      },
    }
  }
  if (isDesktopApp) {
    return parseContextBundle(
      await invokeDesktop<unknown>(
        'brain_context',
        {
          request: {
            query,
            project: project || null,
            source: source || null,
          },
        },
        signal
      )
    )
  }
  const response = await authorizedFetch('/v1/context', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      query,
      project: project || null,
      source: source || null,
      limit: 20,
      max_tokens: 8000,
    }),
    signal,
  })
  if (!response.ok) throw new Error(`Context retrieval failed (${response.status})`)
  return parseContextBundle(await response.json())
}

export async function getReflection(
  objective: string,
  project?: string,
  source?: string,
  signal?: AbortSignal
): Promise<ReflectResponse> {
  const request = {
    objective,
    project: project || null,
    memory: { limit: 32 },
    include_evidence: true,
    token_budget: 2048,
    provider_policy: 'deterministic-only',
    deadline_ms: 5000,
    source: source || null,
  }
  if (isDesktopApp) {
    return parseReflectResponse(await invokeDesktop<unknown>('brain_reflect', { request }, signal))
  }
  const response = await authorizedFetch('/v1/memory/reflect', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(request),
    signal,
  })
  if (!response.ok) throw new Error(`Reflection failed (${response.status})`)
  return parseReflectResponse(await response.json())
}

export async function getDocuments(
  project?: string,
  source?: string,
  query?: string,
  cursor?: string,
  signal?: AbortSignal
): Promise<BrainDocumentPage> {
  if (isDemoMode) {
    if (isLargeDemoMode) {
      const { getLargeDemoDocuments } = await import('../demo/demoLargeApi')
      return getLargeDemoDocuments(project, source, query, cursor)
    }
    const normalizedQuery = query?.trim().toLowerCase()
    const { demoEvidence, demoDocumentId } = await import('../demo/demo')
    const documents = demoEvidence
      .filter(
        (item) =>
          (!source || item.source === source) &&
          (!normalizedQuery ||
            [item.title, item.source, item.source_id].some((value) =>
              value.toLowerCase().includes(normalizedQuery)
            ))
      )
      .map((item) => ({
        id: demoDocumentId(item),
        source: item.source,
        source_id: item.source_id,
        title: item.title,
        uri: item.uri,
        updated_at: item.updated_at,
        project: project || 'demo',
        chunk_count: 1,
        content_chars: item.content.length,
      }))
    return { documents, next_cursor: null }
  }
  if (isDesktopApp) {
    return parseBrainDocumentPage(
      await invokeDesktop<unknown>(
        'brain_documents',
        {
          request: {
            project: project || null,
            source: source || null,
            query: query || null,
            cursor: cursor || null,
            limit: 50,
          },
        },
        signal
      )
    )
  }
  const params = new URLSearchParams({ limit: '50' })
  if (project) params.set('project', project)
  if (source) params.set('source', source)
  if (query) params.set('query', query)
  if (cursor) params.set('cursor', cursor)
  const response = await authorizedFetch(`/v1/documents?${params}`, { signal })
  if (!response.ok) throw new Error(`Document list failed (${response.status})`)
  return parseBrainDocumentPage(await response.json())
}

export async function getDocument(id: string, signal?: AbortSignal): Promise<BrainDocument> {
  if (isDemoMode) {
    if (isLargeDemoMode) {
      const { getLargeDemoDocumentDetails } = await import('../demo/demoLargeApi')
      return getLargeDemoDocumentDetails(id)
    }
    const { demoEvidence, demoDocumentRelations } = await import('../demo/demo')
    const item = demoEvidence.find(
      (candidate) => candidate.chunk_id.replace(/[^a-f0-9]/gi, '').padEnd(16, '0') === id
    )
    if (!item) throw new Error('Document not found')
    const relations = demoDocumentRelations(item)
    return {
      id,
      source: item.source,
      source_id: item.source_id,
      title: item.title,
      uri: item.uri,
      updated_at: item.updated_at,
      project: 'demo',
      chunk_count: 1,
      content_chars: item.content.length,
      content: item.content,
      metadata: {},
      acl: [],
      ...relations,
      truncated: false,
    }
  }
  if (isDesktopApp) {
    return parseBrainDocument(await invokeDesktop<unknown>('brain_document', { id }, signal))
  }
  const response = await authorizedFetch(`/v1/documents/${encodeURIComponent(id)}`, { signal })
  if (!response.ok) throw new Error(`Document read failed (${response.status})`)
  return parseBrainDocument(await response.json())
}

export async function getGraph(
  project?: string,
  source?: string,
  query?: string,
  cursor?: string,
  signal?: AbortSignal,
  options: {
    focusDocumentId?: string
    edgeKind?: BrainGraphPage['edges'][number]['kind']
    origin?: NonNullable<BrainGraphPage['edges'][number]['origin']>
    minConfidence?: number
  } = {}
): Promise<BrainGraphPage> {
  if (isGraphScaleDemoMode) {
    const { graphScalePage } = await import('../demo/demoGraphScale')
    return graphScalePage(cursor)
  }
  if (isDemoMode) {
    // The demo graph builder stays out of the startup chunk with the rest of the demo data.
    const { demoGraphPage } = await import('../demo/demoGraph')
    return demoGraphPage(await getDocuments(project, source, query, cursor, signal), options)
  }
  const request = {
    project: project || null,
    source: source || null,
    query: query || null,
    cursor: cursor || null,
    focus_document_id: options.focusDocumentId || null,
    edge_kind: options.edgeKind || null,
    origin: options.origin || null,
    min_confidence: options.minConfidence ?? null,
    limit: 100,
  }
  if (isDesktopApp) {
    return parseGraphResponse(await invokeDesktop<unknown>('brain_graph', { request }, signal))
  }
  const params = new URLSearchParams({ limit: '100' })
  if (project) params.set('project', project)
  if (source) params.set('source', source)
  if (query) params.set('query', query)
  if (cursor) params.set('cursor', cursor)
  if (options.focusDocumentId) params.set('focus_document_id', options.focusDocumentId)
  if (options.edgeKind) params.set('edge_kind', options.edgeKind)
  if (options.origin) params.set('origin', options.origin)
  if (options.minConfidence != null) {
    params.set('min_confidence', String(options.minConfidence))
  }
  const response = await authorizedFetch(`/v1/graph?${params}`, { signal })
  if (!response.ok) throw new Error(`Graph data failed (${response.status})`)
  return parseGraphResponse(await response.json())
}

async function parseGraphResponse(value: unknown): Promise<BrainGraphPage> {
  const { parseBrainGraphPage } = await import('./graphResponse')
  return parseBrainGraphPage(value)
}

export async function getAnswer(
  query: string,
  project?: string,
  source?: string,
  signal?: AbortSignal
): Promise<AnswerResponse> {
  if (isDemoMode) {
    const { demoEvidence } = await import('../demo/demo')
    const evidence = demoEvidence
      .filter((item) => !source || item.source === source)
      // oxlint-disable-next-line unicorn/no-array-sort -- filter returns a fresh array
      .sort((left, right) => right.score - left.score)
    return {
      query,
      answer:
        'Merge short-lived changes into main after the full test and security suite passes, then monitor the release and roll back if health regresses [1]. Keep an explicit rollback owner in the checklist [2].',
      evidence,
      plan: {
        queries: [query, 'release promotion main checks', 'rollback owner health regression'],
        model_generated: true,
      },
      mode: 'synthesized',
      cached: false,
      latency_ms: 184,
      warnings: [],
      provenance: {
        runtime: 'Cortana demo',
        answer_model: 'Demo answer model',
        planner_model: 'Demo answer model',
        index_generation: 'demo-index-v1',
      },
    }
  }
  if (isDesktopApp) {
    return parseAnswerResponse(
      await invokeDesktop<unknown>(
        'brain_answer',
        {
          request: {
            query,
            project: project || null,
            source: source || null,
          },
        },
        signal
      )
    )
  }
  const response = await authorizedFetch('/v1/answer', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      query,
      project: project || null,
      source: source || null,
    }),
    signal,
  })
  if (!response.ok) throw new Error(`Answer request failed (${response.status})`)
  return parseAnswerResponse(await response.json())
}

export async function invokeDesktop<T>(
  command: string,
  args?: Record<string, unknown>,
  signal?: AbortSignal
): Promise<T> {
  if (signal?.aborted) throw new DOMException('Request aborted', 'AbortError')
  try {
    const result = await invokeDesktopCommand<T>(command, args)
    if (signal?.aborted) throw new DOMException('Request aborted', 'AbortError')
    return result
  } catch (caught) {
    if (caught instanceof Error) throw caught
    throw new Error(typeof caught === 'string' ? caught : 'Desktop request failed', {
      cause: caught,
    })
  }
}

/**
 * `background` marks a read nobody asked for, such as a poll tick: it does not
 * reopen the token prompt after the person dismissed it.
 */
export async function authorizedFetch(
  input: string,
  init: RequestInit,
  options: { background?: boolean } = {}
): Promise<Response> {
  const request = (token: string | null) => {
    const headers = new Headers(init.headers)
    if (token) headers.set('Authorization', `Bearer ${token}`)
    return fetch(input, { ...init, headers })
  }
  const promptsBefore = tokenPromptsAnswered
  const current = window.sessionStorage.getItem('cortana_api_token')
  let response = await request(current)
  if (response.status !== 401) return response

  // A cold web shell starts status, document, and graph requests together.
  // Reuse one prompt for that burst instead of opening several modal dialogs.
  // The browser holds the page while a prompt is open, so the rest of the burst
  // usually sees its 401 after the prompt was answered: those requests take that
  // answer (or its dismissal) too, instead of discarding it and asking again.
  if (init.signal?.aborted) return response
  let token: string | null
  if (tokenPromptsAnswered === promptsBefore) {
    if (options.background && tokenPromptDismissed) return response
    window.sessionStorage.removeItem('cortana_api_token')
    token = await requestAccessToken()
  } else {
    token = window.sessionStorage.getItem('cortana_api_token')
  }
  if (!token || init.signal?.aborted) return response

  response = await request(token)
  if (response.status === 401) window.sessionStorage.removeItem('cortana_api_token')
  return response
}

function requestAccessToken(): Promise<string | null> {
  if (!tokenPromptInFlight) {
    tokenPromptInFlight = Promise.resolve(window.prompt('Enter the Cortana access token'))
      .then((entered) => {
        const token = entered?.trim() || null
        tokenPromptsAnswered += 1
        tokenPromptDismissed = token === null
        if (token) window.sessionStorage.setItem('cortana_api_token', token)
        return token
      })
      .finally(() => {
        tokenPromptInFlight = null
      })
  }
  return tokenPromptInFlight
}
