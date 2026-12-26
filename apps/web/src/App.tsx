import { errorMessage } from './lib/errorMessage'
import { desktopUpdateAdapter } from '@adea-ai/app-framework/update-adapter'
import { LoadingBar } from '@adea-ai/ui/components/ui/progress'
import { Spinner } from '@adea-ai/ui/components/ui/spinner'
import { createToastNotice } from '@adea-ai/ui/lib/toast-notice'
import { createClock } from './lib/clock'
import { FileText } from '@lucide/solid'
import {
  lazy,
  Loading,
  Show,
  Switch,
  Match,
  createEffect,
  createMemo,
  createSignal,
  flush,
  onCleanup,
  onSettled,
  merge,
  untrack,
  createStore,
  reconcile,
  snapshot,
} from 'solid-js'
import {
  getAnswer,
  getDesktopInfo,
  getDesktopInstaller,
  getDesktopServices,
  getDesktopSettings,
  getDesktopUpdate,
  invokeDesktopUpdate,
  getDocument,
  getDocuments,
  getContext,
  getGraph,
  getReflection,
  getStatus,
  openDesktopSourceSetup,
  runDesktopServicesActionAll,
  saveDesktopSettings,
  cancelDesktopSourceValidation,
  scanDesktopReadiness,
  isDemoMode,
  isDesktopApp,
  openDesktopUrl,
  startDesktopEmptiedRemoval,
  startDesktopSourceAuthorization,
} from './api/api'
import { isGraphEdgeKind, isGraphEdgeKindList, isGraphEdgeOrigin } from './graphEdgeKinds'
import { pollIntervals } from './pollIntervals'
import { isOutdatedSave, settingsUpdate } from './components/settings/SettingsWorkflowUtils'

function edgeKindFilter(
  value: BrainGraphPage['edges'][number]['kind'] | 'all'
): BrainGraphPage['edges'][number]['kind'] | undefined {
  return isGraphEdgeKind(value) ? value : undefined
}

function edgeOriginFilter(
  value: NonNullable<BrainGraphPage['edges'][number]['origin']> | 'all'
): NonNullable<BrainGraphPage['edges'][number]['origin']> | undefined {
  return isGraphEdgeOrigin(value) ? value : undefined
}

type GraphRequestOptions = {
  focusDocumentId?: string
  edgeKind?: BrainGraphPage['edges'][number]['kind']
  origin?: NonNullable<BrainGraphPage['edges'][number]['origin']>
  minConfidence?: number
}

type GraphCacheEntry = {
  page: BrainGraphPage
  pageCount: number
}

type DocumentListCacheEntry = {
  documents: BrainDocumentSummary[]
  cursor: string | null
  /** How many API pages the snapshot holds, so a revalidation refreshes all of them. */
  pageCount: number
}

/** The settings that decide what the index holds; any other field leaves cached reads valid. */
function settingsDataFingerprint(settings: DesktopSettings) {
  return JSON.stringify([
    settings.workspaces,
    settings.sources,
    settings.auth_principals,
    settings.embedding,
    settings.query,
    settings.memory,
    settings.ingestion,
    settings.runtime.data_dir,
  ])
}

const missingSource = (name: string, project: string) =>
  `${name} in ${project} is not in the saved source configuration.`
const changedWhileConfirming = (name: string, project: string) =>
  `${name} in ${project} changed while waiting for confirmation. Review it and try again.`

function utilityKindOf(value: AppView): UtilityKind {
  return isUtilityKind(value) ? value : 'index'
}
import { sourceProvider } from './components/sourceIconData'
import { ContextPanel } from './components/ContextPanel'
import { AppErrorBoundary } from './components/AppErrorBoundary'
import {
  ApplicationShell,
  type AppView,
  PanelBoundary,
  ShellProvider,
  StatusBar,
} from './components/shell/ApplicationShell'
import { SettingsConfirmProvider, useSettingsConfirm } from './components/settings/SettingsConfirm'
import { SourcePanel } from './components/SourcePanel'
import { isUtilityKind, type UtilityKind } from './utilityKinds'
import { preloadWorkspaceViews, Workspace, type WorkspaceTab } from './components/Workspace'
import { ActionButton as Button } from '@adea-ai/ui/components/composites/action-button'
import { StatusChip } from '@adea-ai/ui/components/ui/status-chip'
import { StatusBarItem } from '@adea-ai/ui/components/layout/status-bar'
import type { UpdateAdapter } from '@adea-ai/ui/components/composites/update-dialog'
import { buildAgentContext, estimateTokens } from './context'
import { createEmptiedSourceNotice } from './emptiedSources'
import { configuredSources, embeddingLabel } from './operations'
import {
  readSourceSelectionPreference,
  readWorkspacePreference,
  writeSourceSelectionPreference,
  writeWorkspacePreference,
} from './preferences/workspacePreference'
import {
  activeJobs,
  describeSourceJobAttention,
  describeSourceJobProgress,
  sourceJobAttention,
  useSourceJobs,
} from './sourceJobs'
// Subpath imports, not the package root: the eager graph pays only for the
// theme module, not the whole component barrel.
import { ThemeProvider, useTheme } from '@adea-ai/ui/components/theme/lazy'
import { APPEARANCE_STORAGE_KEY } from './theme'
import { PixelPane } from '@adea-ai/ui/components/layout/pixel-pane'
import { PixelResizeHandle } from '@adea-ai/ui/components/layout/pixel-resize-handle'
import { createMediaQuery } from '@adea-ai/app-framework/app-utilities'
import {
  resolveWorkspaceTheme,
  WORKSPACE_THEME_EVENT,
} from './preferences/workspaceThemePreference'
import type {
  AnswerResponse,
  BrainDocument,
  BrainDocumentSummary,
  BrainGraphNode,
  BrainGraphPage,
  BrainStatus,
  ContextBundle,
  DesktopSettings,
  DesktopInfo,
  DesktopInstallJob,
  DesktopReadiness,
  DesktopReadinessActivity,
  DesktopServiceActivity,
  DesktopServiceReport,
  DesktopSourceJob,
  DesktopUpdate,
  Evidence,
  ReflectResponse,
} from './types'
import { useDesktopForeground } from './lib/foreground'
import { createBoundedCache } from './lib/boundedCache'
import { NEW_ISSUE_URL, PROJECT_URL, PUBLIC_RELEASES_URL } from './lib/project'
import './shadcn.css'
const loadSettingsView = () => import('./components/SettingsView')
// Only the graph view merges graph pages, so the merge code loads with it.
type GraphPages = typeof import('./graphPages')
let graphPages: GraphPages | undefined
let graphPagesLoad: Promise<GraphPages> | undefined
const loadGraphPages = () =>
  (graphPagesLoad ??= import('./graphPages').then(
    (module) => (graphPages = module),
    (error: unknown) => {
      graphPagesLoad = undefined
      throw error
    }
  ))
const loadActivityInbox = () => import('./components/shell/ActivityInbox')
const ActivityInbox = lazy(() =>
  loadActivityInbox().then((module) => ({
    default: module.ActivityInbox,
  }))
)
const loadUtilityView = () => import('./components/UtilityView')
const UtilityView = lazy(() =>
  loadUtilityView().then((module) => ({
    default: module.UtilityView,
  }))
)

const SettingsView = lazy(() =>
  loadSettingsView().then((module) => ({
    default: module.SettingsView,
  }))
)
const loadAboutDialog = () => import('@adea-ai/app-framework/app-about')
const AboutDialog = lazy(() =>
  loadAboutDialog().then((module) => ({ default: module.ApplicationAbout }))
)
// The update composite (and its markdown changelog renderer) only renders on
// demand; keeping the import lazy keeps the composite out of the boot graph.
const loadUpdateDialog = () => import('@adea-ai/ui/components/composites/update-dialog')
const UpdateDialog = lazy(() =>
  loadUpdateDialog().then((module) => ({ default: module.UpdateDialog }))
)
const loadUpdateChannelControl = () => import('./components/UpdateChannelControl')
const UpdateChannelControl = lazy(() =>
  loadUpdateChannelControl().then((module) => ({
    default: module.UpdateChannelControl,
  }))
)
const loadHelpCenterDialog = () => import('./components/HelpCenterDialog')
const HelpCenterDialog = lazy(() =>
  loadHelpCenterDialog().then((module) => ({
    default: module.HelpCenterDialog,
  }))
)
const loadCommandPalette = () => import('./components/shell/CommandPalette')
const CommandPalette = lazy(() =>
  loadCommandPalette().then((module) => ({
    default: module.CommandPalette,
  }))
)
// Settings, the command palette and results are reached on essentially every session,
// so warm their chunks once the browser is idle instead of paying the fetch
// when the operator first opens them. The other views follow, because a view whose
// chunk cannot be fetched (the runtime stopped or was updated) takes the page down.
const prefetchDeferredSurfaces = () => {
  const idle = window.requestIdleCallback ?? ((work: () => void) => window.setTimeout(work, 1200))
  idle(() => {
    void loadSettingsView()
    void loadCommandPalette()
    void preloadWorkspaceViews()
    void loadActivityInbox()
    void loadUtilityView()
    void loadHelpCenterDialog()
    void loadAboutDialog()
  })
}
const STATUS_REFRESH_MS = 15_000
const MAX_DOCUMENT_QUERY_BYTES = 256
const textEncoder = new TextEncoder()
const documentQueryBuffer = new Uint8Array(MAX_DOCUMENT_QUERY_BYTES)

function boundDocumentQuery(boundedQuery: string) {
  const { read } = textEncoder.encodeInto(boundedQuery, documentQueryBuffer)
  return read === boundedQuery.length ? boundedQuery : boundedQuery.slice(0, read)
}
function sameSummary(current: BrainDocumentSummary, next: BrainDocumentSummary) {
  if (current === next) return true
  const keys = Object.keys(next) as (keyof BrainDocumentSummary)[]
  return (
    keys.length === Object.keys(current).length && keys.every((key) => current[key] === next[key])
  )
}

// Polls answer with a fresh object every time. An unchanged snapshot keeps the
// previous one, so the status bar, source tree and panels do not re-render on
// every tick.
function sameSnapshot<T>(current: T | null, next: T | null) {
  return (
    current === next ||
    (current !== null && next !== null && JSON.stringify(current) === JSON.stringify(next))
  )
}

function isAbort(caught: unknown) {
  return caught instanceof DOMException
    ? caught.name === 'AbortError'
    : (
        caught as {
          name?: string
        } | null
      )?.name === 'AbortError'
}
function searchScope(nextSource: string, nextWorkspace: string, query: string) {
  return `${nextWorkspace}\u0000${nextSource}\u0000${query}`
}
function contextScope(nextQuery: string, nextWorkspace: string, nextSource: string) {
  return `${nextWorkspace}\u0000${nextSource}\u0000${nextQuery}`
}
function openExternal(url: string): Promise<void> {
  if (isDesktopApp) return openDesktopUrl(url)
  window.open(url, '_blank', 'noopener,noreferrer')
  return Promise.resolve()
}
function cortanaFeedbackUrl(version: string | undefined, platform: 'desktop' | 'web') {
  // GitLab ignores issuable_template when a description is given, so the
  // description carries the Feedback template with the context filled in.
  const params = new URLSearchParams({
    'issue[description]': [
      '## Context',
      '',
      'App: Cortana',
      `Version: ${version || 'unavailable'}`,
      `Platform: ${platform}`,
      '',
      '## Feedback',
      '',
      '',
    ].join('\n'),
  })
  return `${NEW_ISSUE_URL}?${params.toString()}`
}
const paneWidthsStorageKey = 'cortana.pane-widths'
const sidebarOpenStorageKey = 'cortana.sidebar'

/** The Sources sidebar starts open; only an explicit collapse is remembered. */
function readSidebarOpen() {
  try {
    return window.localStorage.getItem(sidebarOpenStorageKey) !== 'closed'
  } catch {
    return true
  }
}

function readPaneWidths() {
  try {
    const stored = JSON.parse(window.localStorage.getItem(paneWidthsStorageKey) ?? 'null') as {
      source?: unknown
      context?: unknown
    } | null
    return {
      source:
        typeof stored?.source === 'number' && Number.isFinite(stored.source)
          ? Math.max(220, Math.min(520, stored.source))
          : 270,
      context:
        typeof stored?.context === 'number' && Number.isFinite(stored.context)
          ? Math.max(280, Math.min(520, stored.context))
          : 350,
    }
  } catch {
    return { source: 270, context: 350 }
  }
}

// The app-level renderer is deferred, but component notices can queue before it mounts.
const CortanaToaster = lazy(() =>
  import('@adea-ai/ui/components/ui/toast').then((module) => ({ default: module.Toaster }))
)

export function App() {
  return (
    <ThemeProvider
      // The one writer of theme state: it applies the catalogue variant's tokens
      // to <html> and persists the selection. Cortana pins the axes it does not
      // expose yet — dark chrome, the theme's own accent, the Geist interface
      // face — while the workspace theme stays per-workspace in
      // cortana.workspace-themes.v1 (synced by WorkspaceThemeSync below).
      storageKey={APPEARANCE_STORAGE_KEY}
      // The boot script loads only the stored theme sheet before first paint.
      // After mount the provider owns the palette, including workspace switches.
      palette="inline"
      initial={{ appearance: 'dark', accent: 'theme', font: 'geist' }}
    >
      <AppErrorBoundary>
        <SettingsConfirmProvider>
          <CortanaApplication />
        </SettingsConfirmProvider>
      </AppErrorBoundary>
      <Loading>
        <CortanaToaster />
      </Loading>
    </ThemeProvider>
  )
}
// A Solid component: its signal captures are per-instance, not module state.
// oxlint-disable-next-line unicorn/consistent-function-scoping
function CortanaApplication() {
  const initialQuery = 'How do releases work?'
  const [query, setQuery] = createSignal(initialQuery)
  // Context reads belong in the component body: effects run outside the render's
  // context stack, where useTheme() would find no provider.
  const { setSelection: setThemeSelection } = useTheme()
  const confirm = useSettingsConfirm()
  const [activeQuery, setActiveQuery] = createSignal(initialQuery)
  const [status, setStatus] = createSignal<BrainStatus | null>(null, { equals: sameSnapshot })
  // Evidence rows are keyed by chunk_id so repeated queries keep stable row
  // identity instead of rebuilding the result list.
  const [evidence, setEvidenceStore] = createStore<Evidence[]>([])
  const setEvidence = (next: Evidence[]) => setEvidenceStore(reconcile(next, 'chunk_id'))
  const [answer, setAnswer] = createSignal<AnswerResponse | null>(null)
  const [lastAnswerServing, setLastAnswerServing] = createSignal<Pick<
    AnswerResponse,
    'provenance' | 'cached'
  > | null>(null)
  const [reflection, setReflection] = createSignal<ReflectResponse | null>(null)
  const [selected, setSelected] = createSignal(0)
  const [source, setSource] = createSignal(
    (() => (isDesktopApp ? readSourceSelectionPreference() : ''))()
  )
  const [loading, setLoading] = createSignal(true)
  const [error, setError] = createSignal('')
  const [statusError, setStatusError] = createSignal('')
  const [leftOpen, setLeftOpen] = createSignal(false)
  const [rightOpen, setRightOpen] = createSignal(false)
  const [view, setView] = createSignal<AppView>('knowledge')
  // The hidden Knowledge view stays mounted; its narrow-window drawers must
  // not stay open over the view that replaced it.
  const knowledgeVisible = createMemo(() => view() === 'knowledge')
  createEffect(knowledgeVisible, (visible) => {
    if (visible) return
    setLeftOpen(false)
    setRightOpen(false)
  })
  const [workspace, setWorkspace] = createSignal(
    (() => (isDesktopApp ? readWorkspacePreference() : ''))()
  )
  const [workspaceTab, setWorkspaceTab] = createSignal<WorkspaceTab>('document')
  let pendingFocus: { scope: string; cancel: () => void } | undefined
  const focusScope = () => JSON.stringify([view(), workspace(), workspaceTab()])
  createEffect(focusScope, (scope) => {
    if (pendingFocus && pendingFocus.scope !== scope) pendingFocus.cancel()
  })
  onCleanup(() => pendingFocus?.cancel())

  // Overlay dismissal may restore trigger focus after navigation. Retry across
  // that handoff and lazy mounting, but yield to a newer navigation or user input.
  function focusWhenReady(
    focus: () => (HTMLElement & { select?: () => void }) | null | undefined,
    select = false
  ) {
    pendingFocus?.cancel()
    // Callers navigate first. Reads lag writes until a flush, so apply that
    // navigation now: the scope captured below is the one being focused into,
    // not the one being left.
    flush()
    let active = true
    let attempts = 400
    let settled = 0
    let timer: number | undefined
    const scope = focusScope()
    const cancel = () => {
      active = false
      window.clearTimeout(timer)
      document.removeEventListener('pointerdown', cancel, true)
      document.removeEventListener('keydown', cancel, true)
      if (pendingFocus?.cancel === cancel) pendingFocus = undefined
    }
    pendingFocus = { scope, cancel }
    document.addEventListener('pointerdown', cancel, true)
    document.addEventListener('keydown', cancel, true)
    const tryFocus = () => {
      if (!active || attempts <= 0 || scope !== focusScope()) {
        cancel()
        return
      }
      attempts -= 1
      const target = focus()
      if (target?.isConnected) {
        if (document.activeElement !== target) {
          settled = 0
          target.focus()
          if (select) target.select?.()
        } else if (++settled >= 4) {
          cancel()
          return
        }
      }
      timer = window.setTimeout(tryFocus, 5)
    }
    timer = window.setTimeout(tryFocus, 5)
  }
  const [desktopSettings, setDesktopSettings] = createSignal<DesktopSettings | null>(null)
  const [desktopInfo, setDesktopInfo] = createSignal<DesktopInfo | null>(null)
  const [desktopServices, setDesktopServices] = createSignal<DesktopServiceReport | null>(null, {
    equals: sameSnapshot,
  })
  const [desktopServicesError, setDesktopServicesError] = createSignal('')
  const [systemStatusOpen, setSystemStatusOpen] = createSignal(false)
  const [settingsSection, setSettingsSection] = createSignal<
    'readiness' | 'services' | 'sources' | 'memory' | 'workspaces'
  >('readiness', { equals: false }) // The same section again is a new request to show it.
  const [aboutOpen, setAboutOpen] = createSignal(false)
  const [aboutDialogMounted, setAboutDialogMounted] = createSignal(false)
  const [helpOpen, setHelpOpen] = createSignal(false)
  const [helpDialogMounted, setHelpDialogMounted] = createSignal(false)
  const [updateDialogOpen, setUpdateDialogOpen] = createSignal(false)
  const [updateDialogMounted, setUpdateDialogMounted] = createSignal(false)
  const [feedbackError, setFeedbackError] = createSignal('')
  createToastNotice(feedbackError, { persistent: true })
  const aboutOpenerRef: { current: HTMLElement | undefined } = {
    current: undefined,
  }
  // Where the Help dialog returns focus when it closes; undefined lets it
  // return to its opener.
  let helpReturnFocus: (() => HTMLElement | undefined) | undefined
  const helpOpenerRef: { current: HTMLElement | undefined } = {
    current: undefined,
  }
  const updateDialogOpenerRef: { current: HTMLElement | undefined } = {
    current: undefined,
  }
  const [settingsDirty, setSettingsDirty] = createSignal(false)
  const [installerJob, setInstallerJob] = createSignal<DesktopInstallJob | null>(null)
  const [desktopUpdate, setDesktopUpdate] = createSignal<DesktopUpdate | null>(null)
  // The framework adapter installs only a version the updater still offers once the
  // confirmation is answered, since the dialog keeps polling while it is open. Every
  // snapshot it reads also updates the footer's update badge.
  const updateAdapter: UpdateAdapter = desktopUpdateAdapter(invokeDesktopUpdate, {
    confirmInstall: (expectedVersion) =>
      confirm(
        `Install signed Cortana ${expectedVersion} and restart? The signature is verified first.`
      ),
    // Browse public releases without changing the updater's trust identity.
    openExternal: () => openExternal(PUBLIC_RELEASES_URL),
    onStatus: setDesktopUpdate,
    isDesktopRuntime: () => isDesktopApp,
    pollIntervalMs: pollIntervals.updateDialogMs,
  })
  const [desktopReadiness, setDesktopReadiness] = createSignal<DesktopReadiness | null>(null)
  const [readinessActivity, setReadinessActivity] = createSignal<DesktopReadinessActivity | null>(
    null
  )
  const [serviceActivity, setServiceActivity] = createSignal<DesktopServiceActivity | null>(null)
  const [sourceJobError, setSourceJobError] = createSignal('')
  const [sourceToggleBusy, setSourceToggleBusy] = createSignal<string | null>(null)
  const [sourceToggleError, setSourceToggleError] = createSignal('')
  const [sourceToggleNotice, setSourceToggleNotice] = createSignal('')
  // Documents are reconciled by id so unchanged rows keep their DOM nodes
  // across refetches, and so scope caches can restore a snapshot without a
  // list rebuild.
  const [documents, setDocumentsStore] = createStore<BrainDocumentSummary[]>([])
  // A list with the same ids in the same order (a restored snapshot, or a
  // revalidation that found nothing new) only patches the summaries that
  // changed; a different list is reconciled by id. Store reads lag writes
  // until the next flush, so the last list written is kept in a plain mirror
  // that a second write in the same tick compares against.
  let currentDocuments: BrainDocumentSummary[] = []
  const setDocuments = (next: BrainDocumentSummary[]) => {
    const previous = currentDocuments
    const plain = next.map((item) => snapshot(item))
    currentDocuments = plain
    if (
      previous.length !== plain.length ||
      plain.some((item, index) => item.id !== previous[index].id)
    ) {
      setDocumentsStore((draft) => {
        reconcile(plain, 'id')(draft)
      })
      return
    }
    const changed = plain.flatMap((item, index) =>
      sameSummary(previous[index], item) ? [] : [index]
    )
    if (changed.length === 0) return
    setDocumentsStore((draft) => {
      for (const index of changed) reconcile(plain[index], 'id')(draft[index])
    })
  }
  const snapshotDocuments = () => currentDocuments.slice()
  const [documentCursor, setDocumentCursor] = createSignal<string | null>(null)
  // The app opens on the Knowledge view, which loads documents at once.
  const [documentsLoading, setDocumentsLoading] = createSignal(true)
  const [documentsError, setDocumentsError] = createSignal('')
  const [documentRetryNonce, setDocumentRetryNonce] = createSignal(0)
  const [activeDocument, setActiveDocument] = createSignal<BrainDocument | null>(null)
  const [documentLoading, setDocumentLoading] = createSignal(false)
  // The document that could not be opened. Kept apart from the list's error: it
  // shows where the document would have, and the list stays usable.
  const [failedDocument, setFailedDocument] = createSignal<{ id: string; message: string } | null>(
    null
  )
  const [documentQuery, setDocumentQuery] = createSignal('')
  const [debouncedDocumentQuery, setDebouncedDocumentQuery] = createSignal('')
  const [commandPaletteOpen, setCommandPaletteOpen] = createSignal(false)
  // The palette chunk is lazy; keep it mounted after the first open so close
  // transitions and focus restoration keep their normal dialog lifecycle.
  const [commandPaletteMounted, setCommandPaletteMounted] = createSignal(false)
  const initialPaneWidths = readPaneWidths()
  const [sourceWidth, setSourceWidth] = createSignal(initialPaneWidths.source)
  const [contextWidth, setContextWidth] = createSignal(initialPaneWidths.context)
  const sourcePaneVisible = createMediaQuery('(min-width: 800px)')
  // The top bar's toggle opens and closes the Sources sidebar at wide widths;
  // the rail is always the icon column. Narrow windows keep the drawer.
  const [sidebarOpen, setSidebarOpenState] = createSignal(readSidebarOpen())
  const setSidebarOpen = (open: boolean) => {
    setSidebarOpenState(open)
    try {
      window.localStorage.setItem(sidebarOpenStorageKey, open ? 'open' : 'closed')
    } catch {
      // The sidebar still toggles when browser storage is disabled.
    }
  }
  const contextPaneVisible = createMediaQuery('(min-width: 1281px)')
  const [paneGroupElement, setPaneGroupElement] = createSignal<HTMLDivElement>()
  const [paneGroupWidth, setPaneGroupWidth] = createSignal(0)
  createEffect(paneGroupElement, (element) => {
    if (!element || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(([entry]) => {
      if (entry?.contentRect.width) setPaneGroupWidth(entry.contentRect.width)
    })
    observer.observe(element)
    return () => observer.disconnect()
  })
  const [contextBundle, setContextBundle] = createSignal<ContextBundle | null>(null)
  const [contextLoading, setContextLoading] = createSignal(false)
  const [graph, setGraph] = createSignal<BrainGraphPage | null>(null)
  const [graphLoading, setGraphLoading] = createSignal(false)
  const [graphAppendLoading, setGraphAppendLoading] = createSignal(false)
  const [graphPaginationReady, setGraphPaginationReady] = createSignal(false)
  const [graphError, setGraphError] = createSignal('')
  const [graphRetryNonce, setGraphRetryNonce] = createSignal(0)
  const [graphFocusDocumentId, setGraphFocusDocumentId] = createSignal<string | null>(null)
  const [graphEdgeKind, setGraphEdgeKind] = createSignal<
    BrainGraphPage['edges'][number]['kind'] | 'all'
  >('all')
  const [graphOrigin, setGraphOrigin] = createSignal<
    NonNullable<BrainGraphPage['edges'][number]['origin']> | 'all'
  >('all')
  const [graphMinConfidence, setGraphMinConfidence] = createSignal<number | null>(null)
  const [graphFocusHistory, setGraphFocusHistory] = createSignal<Array<string | null>>([null])
  const [graphFocusHistoryIndex, setGraphFocusHistoryIndex] = createSignal(0)
  const pageVisible = useDesktopForeground()
  let searchRequestId = 0
  let lastSearchRequest: { kind: 'answer' | 'reflection'; query: string } | undefined
  const [contextError, setContextError] = createSignal('')
  const [queryHistory, setQueryHistory] = createSignal<string[]>([])
  const [queryHistoryIndex, setQueryHistoryIndex] = createSignal(-1)
  const searchRef = {
    current: null as HTMLInputElement | null,
  }
  // The search box lives in the top bar's search menu, so it only exists while
  // the menu is open; the trigger stands in as the focus origin otherwise.
  const searchTriggerRef = {
    current: null as HTMLElement | null,
  }
  const [searchOpen, setSearchOpen] = createSignal(false)
  const commandPaletteOriginRef = {
    current: null as HTMLElement | null,
  }
  const sourcePanelOriginRef = {
    current: null as HTMLElement | null,
  }
  const contextPanelOriginRef = {
    current: null as HTMLElement | null,
  }
  const sourceJobs = useSourceJobs()
  createEmptiedSourceNotice(status, isDesktopApp)
  const sourceCancelInFlight = new Set<string>()
  const sourceJobsError = () => sourceJobError() || sourceJobs.error()
  const sourceJobsRetry = () =>
    sourceJobError() ? undefined : sourceJobs.error() ? sourceJobs.retry : undefined
  const workspaces = createMemo(() =>
    desktopSettings()?.workspaces.length
      ? desktopSettings()!.workspaces
      : status()?.workspaces.length
        ? status()!.workspaces
        : Array.from(new Set(status()?.sources.map((item) => item.project) ?? [])).map((id) => ({
            id,
            name: id[0]?.toUpperCase() + id.slice(1),
            account_label: null,
            color: null,
          }))
  )
  const effectiveWorkspace = createMemo(() => workspace() || workspaces()[0]?.id || '')
  let previousInstallerStatus: DesktopInstallJob['status'] | null = null
  const installerJobId = () => installerJob()?.id ?? null
  const installerStatus = () => installerJob()?.status ?? null
  const installerActive = () =>
    installerStatus() === 'running' || installerStatus() === 'cancelling'
  const desktopUpdatePhase = () => desktopUpdate()?.phase ?? null
  let desktopSettingsRequestId = 0
  let desktopInfoRequestId = 0
  let desktopUpdateRequestId = 0
  let desktopServicesRequestId = 0
  const refreshedSourceJobs = new Set<string>()
  const documentScope = () =>
    `${effectiveWorkspace()}\u0000${source()}\u0000${debouncedDocumentQuery()}`
  // Memoized so a settings snapshot that keeps the gate where it was does not
  // rerun the document and graph effects that read it.
  const documentFetchReady = createMemo(
    () => !isDesktopApp || desktopSettings()?.needs_setup === false
  )
  const settingsPending = createMemo(() => isDesktopApp && desktopSettings() === null)
  // Bounded stale-while-revalidate snapshots keyed by document scope: a
  // workspace/source/filter round-trip paints the remembered list instantly
  // while the fresh read revalidates it. A settings change that can alter what
  // is ingested clears all three caches (applyDesktopSettings).
  const documentListCache = createBoundedCache<string, DocumentListCacheEntry>(24)
  const documentDetailCache = createBoundedCache<string, BrainDocument>(64)
  const documentDetailRequests = new Map<string, Promise<BrainDocument>>()
  const graphCache = createBoundedCache<string, GraphCacheEntry>(12)
  let searchAbort: AbortController | null = null
  let searchScopeToken = ''
  let contextAbort: AbortController | null = null
  let contextScopeToken = ''
  let documentListAbort: AbortController | null = null
  let graphAbort: AbortController | null = null
  let contextRequestId = 0
  let documentListRequestId = 0
  let documentSelectRequestId = 0
  let graphRequestId = 0
  let graphAppendRequestId = 0
  let statusRequestId = 0
  // The status and services polls own their requests; every other caller
  // (a finished source job, a source toggle, a settings save, Retry) asks the
  // poll for an immediate read so one request-id guard orders all results.
  let statusRefresh: (() => void) | null = null
  let servicesRefresh: (() => void) | null = null
  let documentPageLoading = false
  let lastDocumentListScope: string | null = null
  const applyDesktopSettings = (next: DesktopSettings) => {
    // Invalidate the one-shot bootstrap read when Settings completes a
    // reload/save. Otherwise a slower initial request can restore an older
    // snapshot after the operator has already reconciled a newer one.
    desktopSettingsRequestId += 1
    const previous = untrack(desktopSettings)
    const dataChanged =
      previous !== null && settingsDataFingerprint(previous) !== settingsDataFingerprint(next)
    setDesktopSettings(next)
    if (!dataChanged) return
    // Sources, workspaces or ingestion changed, so remembered scoped
    // snapshots may no longer be valid: drop them and re-read what is on
    // screen. A reload, a discard or a restart flag keeps every cache.
    documentListCache.clear()
    documentDetailCache.clear()
    graphCache.clear()
    setDocumentRetryNonce((current) => current + 1)
    setGraphRetryNonce((current) => current + 1)
  }
  onSettled(() => prefetchDeferredSurfaces())
  // A workspace switch re-applies that workspace's theme (its override, else
  // the device default). The provider write happens in the effect's apply
  // phase, which does not track, so it cannot feed back into the compute.
  createEffect(effectiveWorkspace, (workspaceId) => {
    setThemeSelection({ darkThemeId: resolveWorkspaceTheme(workspaceId) })
    const syncTheme = () => {
      setThemeSelection({ darkThemeId: resolveWorkspaceTheme(workspaceId) })
    }
    window.addEventListener(WORKSPACE_THEME_EVENT, syncTheme)
    return () => {
      window.removeEventListener(WORKSPACE_THEME_EVENT, syncTheme)
    }
  })
  onSettled(() => {
    if (!isDemoMode) return
    let active = true
    void import('./demo/demoDesktop').then(
      ({ demoDesktopInfo, demoDesktopServices, demoDesktopState }) => {
        if (!active) return
        const requested = new URLSearchParams(window.location.search).get('demo-state')
        const state = demoDesktopState(
          requested &&
            [
              'setup',
              'busy',
              'success',
              'warning',
              'failure',
              'cancelled',
              'retry',
              'recovery',
            ].includes(requested)
            ? (requested as Parameters<typeof demoDesktopState>[0])
            : 'configured'
        )
        setDesktopSettings(state.settings)
        setDesktopInfo(demoDesktopInfo)
        setDesktopServices(demoDesktopServices)
        setDesktopUpdate(state.update)
        setDesktopReadiness(state.readiness)
        setReadinessActivity(state.readinessActivity)
        setServiceActivity(state.serviceActivity)
        setInstallerJob(state.installerJob)
        return null
      }
    )
    return () => {
      active = false
    }
  })
  const runReadinessScan = async (): Promise<DesktopReadiness> => {
    setReadinessActivity({
      status: 'running',
      detail: null,
    })
    try {
      const next = await scanDesktopReadiness()
      setDesktopReadiness(next)
      setReadinessActivity({
        status: 'succeeded',
        detail: null,
      })
      return next
    } catch (caught) {
      const detail = errorMessage(caught, 'Readiness scan failed')
      setReadinessActivity({
        status: 'failed',
        detail,
      })
      throw caught
    }
  }
  createEffect(
    () => boundDocumentQuery(documentQuery()).trim(),
    (next) => {
      const timeout = window.setTimeout(() => {
        setDebouncedDocumentQuery(next)
      }, 250)
      return () => window.clearTimeout(timeout)
    }
  )
  createEffect(pageVisible, (visible) => {
    if (!visible) return
    let disposed = false
    let initialRequest = true
    let controller: AbortController | null = null
    const read = (background: boolean) => {
      controller?.abort()
      const nextController = new AbortController()
      controller = nextController
      const requestId = ++statusRequestId
      void getStatus(nextController.signal, { background })
        .then((result) => {
          if (disposed || nextController.signal.aborted || statusRequestId !== requestId)
            return null
          setStatus(result)
          setStatusError('')
          return null
        })
        .catch((caught: unknown) => {
          if (disposed || nextController.signal.aborted || statusRequestId !== requestId) return
          setStatusError(errorMessage(caught, 'Status unavailable'))
        })
        .finally(() => {
          if (disposed || nextController.signal.aborted) return
          // Status is independent from an in-flight query. If a user submits
          // a search before the first health request finishes, the status
          // response must not hide the query's loading state. The first read
          // to finish ends the boot state, including a read that replaced the
          // first poll (the refresh after a recovered source job completes);
          // otherwise the spinner never clears.
          if (initialRequest && searchRequestId === 0) setLoading(false)
          initialRequest = false
        })
    }
    const refresh = () => read(false)
    const poll = () => read(true)
    statusRefresh = refresh
    poll()
    const timer = window.setInterval(poll, STATUS_REFRESH_MS)
    return () => {
      disposed = true
      window.clearInterval(timer)
      controller?.abort()
      statusRequestId += 1
      if (statusRefresh === refresh) statusRefresh = null
    }
  })
  // Desktop settings are the control-plane gate for the document index. On
  // first launch the settings request can redirect the shell to setup; do
  // not query a half-configured backend (or surface a noisy error) before
  // the user has finished that flow. The Knowledge view is the only surface
  // that consumes this list, so avoid background reads while managing the
  // local runtime in Settings as well.
  createEffect(
    () => {
      const ready = documentFetchReady()
      return {
        scope: documentScope(),
        inKnowledge: view() === 'knowledge',
        ready,
        // Only the not-ready state shows it, so a ready scope does not
        // refetch when it changes.
        pending: ready ? false : settingsPending(),
        nonce: documentRetryNonce(),
        project: effectiveWorkspace() || undefined,
        selectedSource: source() || undefined,
        filter: debouncedDocumentQuery() || undefined,
      }
    },
    ({ scope, inKnowledge, ready, pending, project, selectedSource, filter }) => {
      const requestId = ++documentListRequestId
      documentListAbort?.abort()
      documentPageLoading = false

      if (!inKnowledge) {
        // Settings and utility views do not consume the document list. Keep the
        // last Knowledge snapshot so returning to it feels continuous, while the
        // next Knowledge render still revalidates every page it holds.
        setDocumentsLoading(false)
        return
      }
      if (!ready) {
        setDocuments([])
        setDocumentCursor(null)
        setDocumentsError('')
        setActiveDocument(null)
        setFailedDocument(null)
        // Keep the Knowledge pane honest during the one transient state where
        // Desktop settings have not arrived yet. Once setup is known to be
        // required there is no document request to wait for and the empty
        // state should be calm instead of spinning.
        setDocumentsLoading(pending)
        lastDocumentListScope = null
        return
      }
      // Only a new scope invalidates the open document. Returning from another
      // view (or a settings snapshot with the same scope) keeps it open.
      const scopeChanged = scope !== lastDocumentListScope
      lastDocumentListScope = scope
      const cached = documentListCache.get(scope)
      setDocumentsError('')
      if (scopeChanged) {
        // A debounced filter changes scope without going through clearScopedResults.
        // Let the shared read finish, but it no longer owns the document pane.
        documentSelectRequestId += 1
        setDocumentLoading(false)
        setActiveDocument(null)
        setFailedDocument(null)
      }
      if (cached) {
        // Restore the remembered snapshot for this scope instantly; the
        // requests below still revalidate it without a loading state.
        setDocuments(cached.documents)
        setDocumentCursor(cached.cursor)
      }
      setDocumentsLoading(!cached)
      documentPageLoading = true
      const controller = new AbortController()
      documentListAbort = controller
      // Refresh every page already in the list, like the graph: revalidating
      // only the first page would drop the pages the operator scrolled to. The
      // API cursor is revision-bound, so later pages follow the fresh chain.
      const pagesToRefresh = cached?.pageCount ?? 1
      const stale = () => documentListRequestId !== requestId || documentScope() !== scope
      void (async () => {
        const refreshed: BrainDocumentSummary[] = []
        const seen = new Set<string>()
        let cursor: string | null = null
        let pageCount = 0
        while (pageCount < pagesToRefresh) {
          const page = await getDocuments(
            project,
            selectedSource,
            filter,
            cursor ?? undefined,
            controller.signal
          )
          if (stale()) return
          pageCount += 1
          for (const item of page.documents) {
            if (seen.has(item.id)) continue
            seen.add(item.id)
            refreshed.push(item)
          }
          cursor = page.next_cursor
          if (!cursor) break
        }
        // A fresh list page is the cheapest invalidation signal the API
        // offers: if a summary's updated_at moved, its cached detail is stale.
        for (const item of refreshed) {
          const cachedDetail = documentDetailCache.get(item.id)
          if (cachedDetail && cachedDetail.updated_at !== item.updated_at) {
            documentDetailCache.delete(item.id)
          }
        }
        setDocuments(refreshed)
        setDocumentCursor(cursor)
        // Restoring the snapshot later only patches the summaries that changed.
        documentListCache.set(scope, { documents: snapshotDocuments(), cursor, pageCount })
        // The open document survives a revalidation; refresh it when the index
        // reports a newer revision than the one on screen.
        const open = activeDocument()
        const openSummary = open && refreshed.find((item) => item.id === open.id)
        if (open && openSummary && openSummary.updated_at !== open.updated_at) {
          void fetchDocumentDetail(open.id)
            .then((latest) => {
              if (activeDocument()?.id === latest.id) setActiveDocument(latest)
              return null
            })
            .catch(() => {})
        }
      })()
        .catch((caught: unknown) => {
          if (isAbort(caught) || controller.signal.aborted || stale()) return
          setDocuments([])
          setDocumentCursor(null)
          setDocumentsError(errorMessage(caught, 'Documents unavailable'))
        })
        .finally(() => {
          if (!controller.signal.aborted && !stale()) {
            documentPageLoading = false
            setDocumentsLoading(false)
          }
        })
      return () => controller.abort()
    }
  )
  const graphRequestQuery = () => (graphFocusDocumentId() === null ? debouncedDocumentQuery() : '')
  const graphScope = (edgeKind = graphEdgeKind()) =>
    JSON.stringify([
      source(),
      effectiveWorkspace(),
      graphRequestQuery(),
      graphFocusDocumentId(),
      edgeKind,
      graphOrigin(),
      graphMinConfidence(),
    ])
  const graphRequestOptions = (): GraphRequestOptions => ({
    focusDocumentId: graphFocusDocumentId() || undefined,
    edgeKind: edgeKindFilter(graphEdgeKind()),
    origin: edgeOriginFilter(graphOrigin()),
    minConfidence: graphMinConfidence() ?? undefined,
  })
  createEffect(
    () => ({
      scope: graphScope(),
      active: view() === 'knowledge' && workspaceTab() === 'graph' && documentFetchReady(),
      nonce: graphRetryNonce(),
      requestOptions: graphRequestOptions(),
      project: effectiveWorkspace() || undefined,
      selectedSource: source() || undefined,
      graphQuery: graphRequestQuery() || undefined,
      requestedEdgeKind: graphEdgeKind(),
    }),
    ({ scope, active, requestOptions, project, selectedSource, graphQuery, requestedEdgeKind }) => {
      const requestId = ++graphRequestId
      graphAbort?.abort()
      graphAppendRequestId += 1

      if (!active) {
        setGraphLoading(false)
        setGraphAppendLoading(false)
        setGraphPaginationReady(false)
        return
      }
      setGraphError('')
      setGraphAppendLoading(false)
      setGraphPaginationReady(false)
      const cached = graphCache.get(scope)
      setGraph(cached?.page ?? null)
      // A remembered snapshot paints instantly and revalidates silently; a cold
      // scope keeps the loading surface.
      setGraphLoading(!cached)
      const controller = new AbortController()
      graphAbort = controller
      const appendRequestId = graphAppendRequestId
      // Refresh only the pages already in the user's window. The API cursor is
      // revision-bound, so later pages must follow the fresh cursor chain; do
      // not chase pages beyond the previously loaded count.
      const pagesToRefresh = cached?.pageCount ?? 1
      const graphPagesLoaded = loadGraphPages()
      // A superseded refresh may return before awaiting it.
      graphPagesLoaded.catch(() => {})
      void (async () => {
        const pages: BrainGraphPage[] = []
        let cursor: string | undefined
        for (let pageIndex = 0; pageIndex < pagesToRefresh; pageIndex += 1) {
          const page = await getGraph(
            project,
            selectedSource,
            graphQuery,
            cursor,
            controller.signal,
            requestOptions
          )
          if (
            graphRequestId !== requestId ||
            controller.signal.aborted ||
            graphAppendRequestId !== appendRequestId
          ) {
            return
          }
          pages.push(page)
          cursor = page.next_cursor ?? undefined
          if (!cursor) break
        }
        const { mergeGraphPages } = graphPages ?? (await graphPagesLoaded)
        if (
          graphRequestId !== requestId ||
          controller.signal.aborted ||
          graphAppendRequestId !== appendRequestId
        ) {
          return
        }
        const refreshed = mergeGraphPages(pages)
        graphCache.set(scope, { page: refreshed, pageCount: pages.length })
        const enabledEdgeKinds = refreshed.derivation?.enabled_edge_kinds
        const shouldClearDisabledFilter =
          requestedEdgeKind !== 'all' &&
          graphScope() === scope &&
          graphEdgeKind() === requestedEdgeKind &&
          isGraphEdgeKindList(enabledEdgeKinds) &&
          !enabledEdgeKinds.includes(requestedEdgeKind)
        setGraph(refreshed)
        setGraphPaginationReady(true)
        if (shouldClearDisabledFilter) {
          graphCache.delete(graphScope('all'))
          setGraphEdgeKind('all')
        }
      })()
        .catch((caught: unknown) => {
          if (isAbort(caught) || controller.signal.aborted) return
          if (graphRequestId !== requestId) return
          setGraphError(errorMessage(caught, 'Graph data unavailable'))
        })
        .finally(() => {
          if (graphRequestId === requestId && !controller.signal.aborted) {
            setGraphLoading(false)
          }
        })
      return () => controller.abort()
    }
  )
  function loadMoreGraph() {
    const current = graph()
    const cursor = current?.next_cursor
    if (!cursor || graphLoading() || graphAppendLoading() || !graphPaginationReady()) return
    const scope = graphScope()
    const cachedPageCount = graphCache.get(scope)?.pageCount ?? 1
    const requestId = ++graphAppendRequestId
    setGraphAppendLoading(true)
    void Promise.all([
      getGraph(
        effectiveWorkspace() || undefined,
        source() || undefined,
        graphRequestQuery() || undefined,
        cursor,
        undefined,
        graphRequestOptions()
      ),
      loadGraphPages(),
    ])
      .then(([result, { appendGraphPage, mergeGraphPages }]) => {
        if (graphAppendRequestId !== requestId) return null
        setGraph((previous) => {
          const merged = previous ? appendGraphPage(previous, result) : mergeGraphPages([result])
          // Keep the accumulated page in the scope cache so leaving and
          // reopening the graph restores the full loaded window.
          graphCache.set(scope, {
            page: merged,
            pageCount: previous ? cachedPageCount + 1 : 1,
          })
          return merged
        })
        return null
      })
      .catch((caught: unknown) => {
        if (graphAppendRequestId === requestId) {
          // Revision-bound cursors can expire after a successful refresh but
          // before this request reaches the server. Keep the cached pages
          // visible, block reuse of the stale cursor, and let Retry graph
          // rebuild the loaded window from a fresh first-page cursor.
          setGraphPaginationReady(false)
          setGraphError(errorMessage(caught, 'Graph data unavailable'))
        }
      })
      .finally(() => {
        if (graphAppendRequestId === requestId) setGraphAppendLoading(false)
      })
  }
  onSettled(() => {
    // Captures the component's command-palette and pane signals.
    // oxlint-disable-next-line unicorn/consistent-function-scoping
    function handleKeyDown(event: KeyboardEvent) {
      const modifier = event.metaKey || event.ctrlKey
      const target = event.target as HTMLElement | null
      const editing =
        target?.isContentEditable === true ||
        (target?.tagName === 'INPUT' &&
          !['checkbox', 'radio', 'range'].includes((target as HTMLInputElement).type)) ||
        target?.tagName === 'TEXTAREA' ||
        target?.tagName === 'SELECT'
      const key = event.key.toLowerCase()
      if (event.key === 'Escape') {
        // A popover, menu or dialog inside a drawer that handled this Escape
        // closes only itself; the drawer stays open.
        if (event.defaultPrevented) return
        setCommandPaletteOpen(false)
        setLeftOpen(false)
        setRightOpen(false)
        return
      }
      // The shared shell owns the global search shortcut; these app-specific
      // command and filter shortcuts stay out of text fields.
      if (editing) return
      if (modifier && key === 'p') {
        event.preventDefault()
        if (commandPaletteOpen()) {
          setCommandPaletteOpen(false)
        } else {
          openCommandPalette()
        }
      } else if (modifier && event.shiftKey && key === 'f') {
        event.preventDefault()
        focusDocumentFilter()
      } else if (modifier && key === ',') {
        // The rail's utilities menu advertises this chord on its Settings entry.
        event.preventDefault()
        setView('settings')
      }
    }
    window.addEventListener('keydown', handleKeyDown)
    return () => window.removeEventListener('keydown', handleKeyDown)
  })
  onSettled(() => {
    if (!isDesktopApp) return
    const requestId = ++desktopSettingsRequestId
    const infoRequestId = ++desktopInfoRequestId
    const updateRequestId = ++desktopUpdateRequestId
    let active = true
    void getDesktopSettings()
      .then((result) => {
        if (!active || desktopSettingsRequestId !== requestId) return null
        setDesktopSettings(result)
        if (result.needs_setup) setView('settings')
        return null
      })
      .catch(() => {
        if (active && desktopSettingsRequestId === requestId) setView('settings')
      })
    void getDesktopInfo()
      .then((result) => {
        if (active && desktopInfoRequestId === infoRequestId) {
          setDesktopInfo(result)
          return null
        }
        return null
      })
      .catch(() => {
        // The settings view will surface the local configuration error.
      })
    void getDesktopUpdate()
      .then((result) => {
        if (active && desktopUpdateRequestId === updateRequestId) {
          setDesktopUpdate(result)
          return null
        }
        return null
      })
      .catch(() => {
        // The Updates section will surface a more specific updater error.
      })
    return () => {
      active = false
      desktopInfoRequestId += 1
      desktopUpdateRequestId += 1
      if (desktopSettingsRequestId === requestId) {
        desktopSettingsRequestId += 1
      }
    }
  })
  // Each service read runs the bundled runtime's `service status`, and only the
  // system status popover and Settings show the report. The shell reads it on
  // every return to the foreground; it keeps polling only while one of those
  // is open, and opening one re-reads a snapshot older than the poll interval.
  let desktopServicesInFlight = false
  let desktopServicesReadAt = Number.NEGATIVE_INFINITY
  // A timer tick skips while a read is in flight; a forced refresh (after a
  // settings save) supersedes it so the result reflects the saved state.
  const refreshDesktopServices = (force = false) => {
    if (desktopServicesInFlight && !force) return
    desktopServicesInFlight = true
    desktopServicesReadAt = Date.now()
    const requestId = ++desktopServicesRequestId
    void getDesktopServices()
      .then((result) => {
        if (desktopServicesRequestId !== requestId) return null
        setDesktopServices(result)
        if (result.activity) setServiceActivity(result.activity)
        setDesktopServicesError('')
        return null
      })
      .catch((caught: unknown) => {
        if (desktopServicesRequestId !== requestId) return
        setDesktopServicesError(errorMessage(caught, 'Service status is unavailable'))
      })
      .finally(() => {
        if (desktopServicesRequestId === requestId) desktopServicesInFlight = false
      })
  }
  const forceDesktopServicesRefresh = () => refreshDesktopServices(true)
  const desktopForeground = createMemo(() => isDesktopApp && pageVisible())
  createEffect(desktopForeground, (foreground) => {
    if (!foreground) return
    refreshDesktopServices()
    servicesRefresh = forceDesktopServicesRefresh
    // A read that finishes after the window left the foreground is dropped,
    // and no longer blocks the next one.
    return () => {
      desktopServicesRequestId += 1
      desktopServicesInFlight = false
      servicesRefresh = null
    }
  })
  const desktopServicesWatched = () => systemStatusOpen() || view() === 'settings'
  const desktopServicesPolled = createMemo(() => desktopForeground() && desktopServicesWatched())
  createEffect(desktopServicesPolled, (polled) => {
    if (!polled) return
    if (Date.now() - desktopServicesReadAt >= STATUS_REFRESH_MS) refreshDesktopServices()
    const timer = window.setInterval(() => refreshDesktopServices(), STATUS_REFRESH_MS)
    return () => window.clearInterval(timer)
  })
  createEffect(
    () =>
      isDesktopApp
        ? sourceJobs.jobs
            .filter(
              (job) =>
                job.completed_at_unix_seconds !== null &&
                !['running', 'cancelling'].includes(job.status)
            )
            .map((job) => job.id)
        : null,
    (completed) => {
      if (!completed) return
      const completedIds = new Set(completed)
      for (const id of refreshedSourceJobs) {
        if (!completedIds.has(id)) refreshedSourceJobs.delete(id)
      }
      const unseen = completed.filter((id) => !refreshedSourceJobs.has(id))
      if (unseen.length === 0) return
      unseen.forEach((id) => refreshedSourceJobs.add(id))
      // A finished job changes document and sync counts; while the window is
      // hidden the poll re-reads status as soon as it is visible again.
      statusRefresh?.()
    }
  )
  // The job being polled, or null: a memo, so each polled snapshot of the same
  // running job does not restart the poll.
  const polledInstallerJobId = createMemo(() =>
    isDesktopApp && installerActive() && pageVisible() ? installerJobId() : null
  )
  createEffect(polledInstallerJobId, (jobId) => {
    if (!jobId) return
    let disposed = false
    let requestInFlight = false
    const poll = () => {
      if (disposed || requestInFlight) return
      requestInFlight = true
      void getDesktopInstaller(jobId)
        .then((result) => {
          if (!disposed) setInstallerJob(result)
          return null
        })
        .catch((caught: unknown) => {
          // Installer jobs are held in native memory. If a Desktop restart
          // discarded the job, clear the stale shell snapshot instead of
          // showing an install that can no longer be inspected.
          if (!disposed && isMissingInstallerJobError(caught)) setInstallerJob(null)
        })
        .finally(() => {
          requestInFlight = false
        })
    }
    poll()
    const timer = window.setInterval(poll, pollIntervals.installerMs)
    return () => {
      disposed = true
      window.clearInterval(timer)
    }
  })
  createEffect(installerStatus, (current) => {
    const previous = previousInstallerStatus
    previousInstallerStatus = current
    if (
      !isDesktopApp ||
      !current ||
      current !== 'succeeded' ||
      previous === 'succeeded' ||
      !previous ||
      !['running', 'cancelling'].includes(previous)
    ) {
      return
    }
    // The shell owns installer polling, so it also owns the post-install
    // readiness scan. This keeps the result when Settings is unmounted.
    void runReadinessScan().catch(() => {})
  })
  // A memo, so each progress snapshot polled below does not restart the poll.
  const desktopUpdateBusy = createMemo(() => {
    const phase = desktopUpdatePhase()
    return (
      isDesktopApp &&
      phase !== null &&
      ['downloading', 'installing', 'cancelling'].includes(phase) &&
      pageVisible()
    )
  })
  createEffect(desktopUpdateBusy, (busy) => {
    if (!busy) return
    let disposed = false
    let requestInFlight = false
    const poll = () => {
      if (disposed || requestInFlight) return
      requestInFlight = true
      void getDesktopUpdate()
        .then((result) => {
          if (!disposed) setDesktopUpdate(result)
          return null
        })
        .catch(() => {
          // Keep the last progress snapshot while the native updater is busy.
        })
        .finally(() => {
          requestInFlight = false
        })
    }
    poll()
    const timer = window.setInterval(poll, pollIntervals.updateProgressMs)
    return () => {
      disposed = true
      window.clearInterval(timer)
    }
  })
  const agentContext = createMemo(() => buildAgentContext(activeQuery(), evidence))
  const agentContextTokens = createMemo(() => estimateTokens(agentContext()))
  const abortSearchRequest = (): void => {
    // A connector or test double may resolve after AbortController fires. The
    // generation check keeps that stale result from returning to the shell.
    searchRequestId += 1
    searchAbort?.abort()
    setLoading(false)
    setError('')
  }
  const abortContextRequest = (): void => {
    contextRequestId += 1
    contextAbort?.abort()
    setContextBundle(null)
    setContextLoading(false)
    setContextError('')
  }
  // A scope switch paints the next scope's remembered list straight away: an
  // empty list in between would unmount every row only for the revalidating
  // effect to rebuild them from the same snapshot.
  const clearScopedResults = (nextWorkspace: string, nextSource: string): void => {
    const cached = documentListCache.get(
      `${nextWorkspace}\u0000${nextSource}\u0000${debouncedDocumentQuery()}`
    )
    documentListRequestId += 1
    documentListAbort?.abort()
    documentSelectRequestId += 1
    graphRequestId += 1
    graphAbort?.abort()
    documentPageLoading = false
    setDocuments(cached?.documents ?? [])
    setDocumentCursor(cached?.cursor ?? null)
    setDocumentsLoading(!cached)
    setDocumentsError('')
    setDocumentLoading(false)
    setAnswer(null)
    setReflection(null)
    setEvidence([])
    setSelected(0)
    setActiveDocument(null)
    setFailedDocument(null)
    setWorkspaceTab('document')
    setGraph(null)
    setGraphError('')
    setGraphLoading(false)
    setGraphPaginationReady(false)
    setGraphFocusDocumentId(null)
    setGraphFocusHistory([null])
    setGraphFocusHistoryIndex(0)
  }
  const scopeSources = (nextWorkspace: string, nextSource = source()) => {
    const nextScope = searchScope(nextSource, nextWorkspace, query())
    searchScopeToken = nextScope
    contextScopeToken = contextScope(activeQuery(), nextWorkspace, nextSource)
  }
  async function runSearch(
    value: string,
    nextSource = source(),
    nextWorkspace = effectiveWorkspace(),
    recordHistory = true
  ) {
    if (recordHistory) {
      const sliced = queryHistory().slice(0, queryHistoryIndex() + 1)
      const nextHistory = sliced.at(-1) === value ? sliced : [...sliced, value]
      setQueryHistory(nextHistory)
      setQueryHistoryIndex(nextHistory.length - 1)
    }
    lastSearchRequest = { kind: 'answer', query: value }
    const requestId = ++searchRequestId
    const requestedScope = searchScope(nextSource, nextWorkspace, value)
    setLoading(true)
    setError('')
    // Keep the active result surface visible while retrieval is in flight.
    // Otherwise a search started from the document tab looks idle until the
    // answer arrives.
    setWorkspaceTab('answer')
    searchScopeToken = requestedScope
    const controller = new AbortController()
    searchAbort?.abort()
    searchAbort = controller
    try {
      const next = await getAnswer(
        value,
        nextWorkspace || undefined,
        nextSource || undefined,
        controller.signal
      )
      if (searchRequestId !== requestId || searchScopeToken !== requestedScope) {
        return
      }
      setAnswer(next)
      setLastAnswerServing({ provenance: next.provenance, cached: next.cached })
      setReflection(null)
      // Agent context belongs to the question it was built for, and so does a
      // request still building it.
      abortContextRequest()
      setEvidence(next.evidence)
      setActiveQuery(value)
      setSelected(0)
    } catch (caught) {
      if (controller.signal.aborted || isAbort(caught)) return
      if (searchRequestId !== requestId || searchScopeToken !== requestedScope) {
        return
      }
      setError(errorMessage(caught, 'Search failed'))
      setAnswer(null)
      setReflection(null)
      setEvidence([])
    } finally {
      if (
        searchRequestId === requestId &&
        searchScopeToken === requestedScope &&
        !controller.signal.aborted
      ) {
        setLoading(false)
      }
    }
  }
  async function runReflection(value = query().trim()) {
    if (!value || loading()) return
    // The search menu is on every view; its result shows on this one.
    setView('knowledge')
    lastSearchRequest = { kind: 'reflection', query: value }
    const requestId = ++searchRequestId
    const requestedScope = searchScope(source(), effectiveWorkspace(), value)
    const controller = new AbortController()
    searchAbort?.abort()
    searchAbort = controller
    searchScopeToken = requestedScope
    setLoading(true)
    setError('')
    setWorkspaceTab('answer')
    try {
      const reflectionResult = await getReflection(
        value,
        effectiveWorkspace() || undefined,
        source() || undefined,
        controller.signal
      )
      if (searchRequestId !== requestId || searchScopeToken !== requestedScope) return
      setAnswer(null)
      setReflection(reflectionResult)
      abortContextRequest()
      setEvidence([])
      setActiveQuery(value)
      setSelected(0)
    } catch (caught) {
      if (controller.signal.aborted || isAbort(caught)) return
      // A reflection superseded by a newer request or a scope change must not
      // report its failure over the newer surface.
      if (searchRequestId !== requestId || searchScopeToken !== requestedScope) return
      setError(errorMessage(caught, 'Reflection failed'))
    } finally {
      if (
        searchRequestId === requestId &&
        searchScopeToken === requestedScope &&
        !controller.signal.aborted
      ) {
        setLoading(false)
      }
    }
  }
  function retrySearch() {
    const request = lastSearchRequest
    if (!request) return
    if (request.kind === 'reflection') void runReflection(request.query)
    else void runSearch(request.query)
  }
  function submit(event: SubmitEvent, text?: string) {
    event.preventDefault()
    const value = (text ?? query()).trim()
    if (!value) return
    leaveSettings(() => {
      // The title-bar search is global, so submitting it from a utility or
      // settings view must return to the answer surface; otherwise the request
      // succeeds behind the current page and looks like a broken search action.
      setView('knowledge')
      void runSearch(value)
    })
  }
  // Search history steps from any view, so like a submitted search it returns to
  // the answer surface.
  function stepSearchHistory(offset: -1 | 1) {
    leaveSettings(() => {
      const nextIndex = queryHistoryIndex() + offset
      if (nextIndex < 0 || nextIndex >= queryHistory().length) return
      const next = queryHistory()[nextIndex]
      setQueryHistoryIndex(nextIndex)
      setQuery(next)
      setView('knowledge')
      void runSearch(next, source(), effectiveWorkspace(), false)
    })
  }
  function configuredSourceFor(sourceName: string, project: string) {
    return desktopSettings()?.sources.find(
      (candidate) =>
        candidate.project === project &&
        (candidate.name === sourceName || candidate.source === sourceName)
    )
  }
  // Settings keeps its draft when it is already open, so there is nothing to ask about.
  function openSettingsAt(section: 'readiness' | 'services' | 'sources' | 'memory' | 'workspaces') {
    setSettingsSection(section)
    setView('settings')
  }
  const setCoreRestart = (
    outcome: DesktopServiceActivity['status'],
    detail: string | null = null
  ) =>
    setServiceActivity({
      target: 'core services',
      action: 'restart',
      status: outcome,
      detail,
    })
  // Every guard that decides whether a source toggle may go ahead. It runs
  // before the confirmation and again after it, because the shell keeps moving
  // while the dialog is open: Settings can be edited or reloaded, and the
  // source can change or disappear. Returns the saved source to change, or
  // null when the toggle must not proceed. Before the question a blocked toggle
  // sends the operator to Settings; after it the operator is already wherever
  // they went, so it stays put and only reports what blocked it.
  function permittedSourceToToggle(
    nextSource: string,
    project: string,
    enabled: boolean,
    redirect = true
  ) {
    if (sourceToggleBusy()) return null
    if (!isDesktopApp || !desktopSettings()) {
      if (redirect) {
        openSettingsAt('sources')
      }
      return null
    }
    if (settingsDirty()) {
      setSourceToggleError('Save or discard settings changes before toggling a source.')
      if (redirect) {
        openSettingsAt('sources')
      }
      return null
    }
    const current = configuredSourceFor(nextSource, project)
    if (!current) {
      setSourceToggleError(missingSource(nextSource, project))
      return null
    }
    // The switch shows what the server runs with, which a saved change reaches with its restart.
    if (current.enabled === enabled) {
      setSourceToggleError(
        `${current.name} is already ${enabled ? 'enabled' : 'disabled'} in Settings. Restart the Cortana server to apply it.`
      )
      return null
    }
    return current
  }
  async function toggleSource(nextSource: string, project: string, enabled: boolean) {
    const key = `${project}:${nextSource}`
    const confirmedSource = permittedSourceToToggle(nextSource, project, enabled)
    if (!confirmedSource) return
    if (
      !(await confirm(
        `${enabled ? 'Enable' : 'Disable'} ${nextSource} in ${project}? Indexed data is kept.`
      ))
    ) {
      return
    }
    // Re-read everything: the source and settings seen before the question may
    // have been replaced while it was open.
    const current = permittedSourceToToggle(nextSource, project, enabled, false)
    if (!current) return
    if (current.name !== confirmedSource.name || current.kind !== confirmedSource.kind) {
      // The operator approved changing the source as it was. Sources are found
      // by label, so a different connector can now answer to it; it needs its
      // own approval. A refreshed copy of the same connector is still accepted.
      setSourceToggleError(changedWhileConfirming(nextSource, project))
      return
    }
    setSourceToggleBusy(key)
    setSourceToggleError('')
    setSourceToggleNotice('')
    try {
      const update = settingsUpdate(desktopSettings()!)
      const next = await saveDesktopSettings({
        ...update,
        sources: update.sources.with(update.sources.indexOf(current), { ...current, enabled }),
      })
      applyDesktopSettings(next)
      if (next.restart_required) {
        // The saved source change needs a service restart to take effect.
        // Handle it in the background and name the outcome instead of asking
        // the operator to guess which service needs attention.
        setCoreRestart('running')
        setSourceToggleNotice('Source setting saved. Restarting services…')
        void runDesktopServicesActionAll('restart')
          .then(() => {
            setCoreRestart('succeeded')
            applyDesktopSettings({
              ...next,
              restart_required: false,
            })
            setSourceToggleNotice('Source setting saved. Services restarted.')
            return null
          })
          .catch((caught: unknown) => {
            const detail = errorMessage(caught, 'Core services restart failed')
            setCoreRestart('failed', detail)
            setSourceToggleError(
              `Source setting saved, but the service restart failed (${detail}). Restart from Settings → Services.`
            )
          })
      } else {
        setSourceToggleNotice('Source setting saved for future ingestion.')
      }
      // The source setting is already persisted; the status read is best
      // effort and reports its own failure in the status bar.
      statusRefresh?.()
    } catch (caught) {
      const message = errorMessage(caught, 'Source setting could not be saved')
      setSourceToggleError(message)
      if (isOutdatedSave(message)) {
        await getDesktopSettings()
          .then(applyDesktopSettings)
          .catch(() => {
            // The next attempt is refused as well, and reads the settings again.
          })
      }
    } finally {
      setSourceToggleBusy(null)
    }
  }
  async function openSourceSetup(sourceName: string, project: string) {
    if (sourceToggleBusy()) return
    if (!isDesktopApp || !desktopSettings() || desktopSettings()!.needs_setup || settingsDirty()) {
      openSettingsAt('sources')
      return
    }
    const configuredSource = configuredSourceFor(sourceName, project)
    if (!configuredSource) {
      setSourceToggleError(missingSource(sourceName, project))
      return
    }
    if (
      configuredSource &&
      ['google-drive', 'gmail', 'google-calendar'].includes(configuredSource.kind)
    ) {
      // Google authorization needs both an OAuth client and a writable token
      // destination. Keep incomplete setup in the typed source editor instead
      // of opening a provider URL that cannot fix the saved configuration.
      openSettingsAt('sources')
      return
    }
    setSourceToggleBusy(`setup:${sourceName}`)
    setSourceToggleError('')
    setSourceToggleNotice('')
    try {
      await openDesktopSourceSetup(configuredSource.name)
      setSourceToggleNotice('Provider setup opened in your browser.')
    } catch (caught) {
      setSourceToggleError(errorMessage(caught, 'Provider setup could not open'))
    } finally {
      setSourceToggleBusy(null)
    }
  }
  // The guards for starting a source job from the panel, run before the confirmation
  // and again after it for the same reason as permittedSourceToToggle. Returns
  // the saved source, or null when the job must not start.
  function permittedSourceToAuthorize(
    sourceName: string,
    project: string,
    redirect = true,
    action = 'authorizing a source'
  ) {
    if (sourceToggleBusy()) return null
    if (!isDesktopApp || !desktopSettings() || desktopSettings()!.needs_setup || settingsDirty()) {
      if (redirect) {
        openSettingsAt('sources')
      } else if (settingsDirty()) {
        setSourceToggleError(`Save or discard settings changes before ${action}.`)
      }
      return null
    }
    const configuredSource = configuredSourceFor(sourceName, project)
    if (!configuredSource) {
      setSourceToggleError(missingSource(sourceName, project))
      return null
    }
    return configuredSource
  }
  async function authorizeSource(sourceName: string, project: string) {
    const confirmedSource = permittedSourceToAuthorize(sourceName, project)
    if (!confirmedSource) return
    const provider = sourceProvider(confirmedSource.kind)
    const place = provider === 'Discord' ? 'Discord Desktop' : 'your browser'
    if (
      !(await confirm(
        `Authorize ${sourceName} in ${project} with ${provider}? ${provider === 'Discord' ? 'Asks for approval in' : 'Opens'} ${place}; ${provider === 'Google' ? 'a read-only' : 'the'} token is saved.`
      ))
    ) {
      return
    }
    const configuredSource = permittedSourceToAuthorize(sourceName, project, false)
    if (!configuredSource) return
    if (
      configuredSource.name !== confirmedSource.name ||
      configuredSource.kind !== confirmedSource.kind
    ) {
      // The operator approved authorizing the source as it was; a different
      // connector under the same label needs its own approval.
      setSourceToggleError(changedWhileConfirming(sourceName, project))
      return
    }
    setSourceToggleBusy(`authorize:${sourceName}`)
    setSourceToggleError('')
    setSourceToggleNotice('')
    try {
      const job = await startDesktopSourceAuthorization(configuredSource.name)
      sourceJobs.remember(job)
      setSourceToggleNotice(`${provider} authorization opened in ${place}.`)
    } catch (caught) {
      setSourceToggleError(errorMessage(caught, `${provider} authorization could not start`))
    } finally {
      setSourceToggleBusy(null)
    }
  }
  async function removeEmptied(sourceName: string, project: string) {
    const action = 'removing documents'
    const confirmedSource = permittedSourceToAuthorize(sourceName, project, true, action)
    if (!confirmedSource) return
    if (
      !(await confirm(
        `Remove the documents of ${sourceName} in ${project}? Cortana checks the source again first and removes them only if it is still empty.`,
        { destructive: true }
      ))
    ) {
      return
    }
    const configuredSource = permittedSourceToAuthorize(sourceName, project, false, action)
    if (!configuredSource) return
    if (
      configuredSource.name !== confirmedSource.name ||
      configuredSource.kind !== confirmedSource.kind
    ) {
      setSourceToggleError(changedWhileConfirming(sourceName, project))
      return
    }
    setSourceToggleBusy(`remove:${sourceName}`)
    setSourceToggleError('')
    setSourceToggleNotice('')
    try {
      sourceJobs.remember(await startDesktopEmptiedRemoval(configuredSource.name))
    } catch (caught) {
      setSourceToggleError(errorMessage(caught, 'The documents could not be removed'))
    } finally {
      setSourceToggleBusy(null)
    }
  }
  function chooseSource(next: string, project?: string, toggle = true) {
    const requestedWorkspace = project ?? workspace()
    const nextWorkspace = requestedWorkspace || (workspaces()[0]?.id ?? '')
    const sameScope = toggle && source() === next && workspace() === nextWorkspace
    const nextSource = sameScope ? '' : next
    // One update for the whole switch: Solid applies the writes of one
    // synchronous frame together. Applied one at a time, each of the resets
    // below would re-run its dependents (rows, panels, the list and graph effects) on its
    // own, and the workspace write would start a document read for the old
    // source that the source write aborts.
    abortSearchRequest()
    abortContextRequest()
    clearScopedResults(nextWorkspace, nextSource)
    scopeSources(nextWorkspace, nextSource)
    if (project || workspace() !== nextWorkspace) {
      setWorkspace(nextWorkspace)
      if (isDesktopApp) {
        writeWorkspacePreference(nextWorkspace)
      }
    }
    if (isDesktopApp) {
      writeSourceSelectionPreference(nextSource)
    }
    // Choosing the source already in scope (its node in the graph) leaves the
    // scope as it was, so ask for the list read that was just cancelled.
    if (source() === nextSource && effectiveWorkspace() === nextWorkspace) {
      setDocumentRetryNonce((current) => current + 1)
    }
    setSource(nextSource)
    setLeftOpen(false)
  }
  const chooseWorkspace = (next: string) => {
    const nextWorkspace = next || (workspaces()[0]?.id ?? '')
    const nextSource = ''
    if (nextWorkspace !== effectiveWorkspace() || source() !== nextSource) {
      abortSearchRequest()
      abortContextRequest()
      clearScopedResults(nextWorkspace, nextSource)
      scopeSources(nextWorkspace, nextSource)
    }
    setWorkspace(nextWorkspace)
    setSource(nextSource)
    if (isDesktopApp) {
      writeWorkspacePreference(nextWorkspace)
      writeSourceSelectionPreference(nextSource)
    }
  }
  function focusGraphNode(node: BrainGraphNode) {
    if (node.kind === 'document' && node.document_id) {
      navigateGraphFocus(node.document_id)
      return
    }
    if (node.kind === 'workspace') {
      chooseWorkspace(node.project)
      return
    }
    if (node.kind === 'source' && node.source) {
      chooseSource(node.source, node.project, false)
    }
  }
  function navigateGraphFocus(documentId: string | null) {
    if (documentId === graphFocusDocumentId()) return
    const nextHistory = [...graphFocusHistory().slice(0, graphFocusHistoryIndex() + 1), documentId]
    setGraphFocusHistory(nextHistory)
    setGraphFocusHistoryIndex(nextHistory.length - 1)
    setGraphFocusDocumentId(documentId)
  }
  function navigateGraphHistory(offset: -1 | 1) {
    const nextIndex = graphFocusHistoryIndex() + offset
    if (nextIndex < 0 || nextIndex >= graphFocusHistory().length) return
    setGraphFocusHistoryIndex(nextIndex)
    setGraphFocusDocumentId(graphFocusHistory()[nextIndex] ?? null)
  }
  // Resolves once the request settles (or at once when there is nothing to
  // load), so the list can re-arm its infinite-scroll trigger either way.
  async function loadMoreDocuments() {
    if (!documentCursor() || documentsLoading() || documentPageLoading) return
    const requestedScope = documentScope()
    const requestId = ++documentListRequestId
    const controller = new AbortController()
    documentListAbort?.abort()
    documentListAbort = controller
    documentPageLoading = true
    setDocumentsLoading(true)
    setDocumentsError('')
    try {
      const page = await getDocuments(
        effectiveWorkspace() || undefined,
        source() || undefined,
        debouncedDocumentQuery() || undefined,
        documentCursor() ?? undefined,
        controller.signal
      )
      if (documentListRequestId !== requestId) return
      if (documentScope() !== requestedScope) return
      // Append the page in place. Reconciling the merged list walked and diffed
      // every loaded row (and the duplicate check scanned them per new row), so
      // each page cost more than the last.
      const known = new Set(currentDocuments.map((item) => item.id))
      const added = page.documents.filter((item) => !known.has(item.id))
      currentDocuments.push(...added)
      setDocumentsStore((draft) => {
        draft.push(...added)
      })
      setDocumentCursor(page.next_cursor)
      documentListCache.set(requestedScope, {
        documents: snapshotDocuments(),
        cursor: page.next_cursor,
        pageCount: (documentListCache.get(requestedScope)?.pageCount ?? 1) + 1,
      })
    } catch (caught) {
      if (isAbort(caught) || controller.signal.aborted) return
      if (documentListRequestId !== requestId) return
      if (documentScope() === requestedScope) {
        setDocumentsError(errorMessage(caught, 'Documents unavailable'))
      }
    } finally {
      if (
        documentListRequestId === requestId &&
        !controller.signal.aborted &&
        documentScope() === requestedScope
      ) {
        documentPageLoading = false
        setDocumentsLoading(false)
      }
    }
  }
  // Detail reads are shared between hover prefetch, selection and revalidation,
  // so no single caller's AbortSignal may cancel them: an aborted shared request
  // would reject every later caller that joined it. Callers drop stale results
  // by request id instead, and the finished read still warms the cache.
  function fetchDocumentDetail(id: string): Promise<BrainDocument> {
    const inflight = documentDetailRequests.get(id)
    if (inflight) return inflight
    const request = getDocument(id)
      .then((doc) => {
        documentDetailCache.set(id, doc)
        return doc
      })
      .finally(() => {
        if (documentDetailRequests.get(id) === request) documentDetailRequests.delete(id)
      })
    documentDetailRequests.set(id, request)
    return request
  }
  // Hovering a row is a strong open intent; warm the detail cache so the
  // click paints from memory while the revalidation request refreshes it.
  function prefetchDocument(id: string) {
    if (documentDetailCache.get(id) || documentDetailRequests.has(id)) return
    void fetchDocumentDetail(id).catch(() => {})
  }
  async function chooseDocument(id: string) {
    const requestId = ++documentSelectRequestId
    const cached = documentDetailCache.get(id)
    // One render for the click: the tab, the cleared failure and either the cached
    // document or the loading flag land together.
    setWorkspaceTab('document')
    setFailedDocument(null)
    setDocumentLoading(!cached)
    if (cached) {
      setActiveDocument(cached)
      setLeftOpen(false)
    }
    if (cached) {
      void fetchDocumentDetail(id)
        .then((latest) => {
          // An unchanged revision keeps the rendered document as it is.
          if (documentSelectRequestId === requestId && latest.updated_at !== cached.updated_at)
            setActiveDocument(latest)
          return null
        })
        .catch(() => {})
      return
    }
    try {
      const next = await fetchDocumentDetail(id)
      if (documentSelectRequestId !== requestId) return
      setActiveDocument(next)
      setLeftOpen(false)
      setDocumentLoading(false)
    } catch (caught) {
      if (documentSelectRequestId !== requestId || isAbort(caught)) return
      setFailedDocument({
        id,
        message: errorMessage(caught, 'Document unavailable'),
      })
      // The drawer would cover the failure and its retry.
      setLeftOpen(false)
    } finally {
      if (documentSelectRequestId === requestId) setDocumentLoading(false)
    }
  }
  async function retrieveAgentContext() {
    const requestId = ++contextRequestId
    const requestedScope = contextScope(activeQuery(), effectiveWorkspace(), source())
    setContextLoading(true)
    setContextError('')
    contextScopeToken = requestedScope
    const controller = new AbortController()
    contextAbort?.abort()
    contextAbort = controller
    try {
      const next = await getContext(
        activeQuery(),
        effectiveWorkspace() || undefined,
        source() || undefined,
        controller.signal
      )
      if (contextRequestId !== requestId || contextScopeToken !== requestedScope) {
        return
      }
      setContextBundle(next)
    } catch (caught) {
      if (
        contextAbort?.signal.aborted ||
        contextRequestId !== requestId ||
        contextScopeToken !== requestedScope ||
        isAbort(caught)
      ) {
        return
      }
      setContextError(errorMessage(caught, 'Context retrieval failed'))
    } finally {
      if (
        contextRequestId === requestId &&
        contextScopeToken === requestedScope &&
        !controller.signal.aborted
      ) {
        setContextLoading(false)
      }
    }
  }
  // Run `proceed` once unsaved Settings edits are safe to leave. With nothing
  // to lose it runs synchronously; otherwise the shared confirmation dialog
  // asks first, and declining leaves the app exactly where it was.
  function leaveSettings(proceed: () => void) {
    if (view() !== 'settings' || !settingsDirty()) {
      proceed()
      return
    }
    // Re-checked after the answer: the dialog can stay open while the draft is
    // saved or Settings is left some other way. If Settings is no longer on
    // screen the request is stale and does nothing; otherwise the operator still
    // asked to leave, so it proceeds. A draft saved meanwhile has nothing left
    // to discard, and clearing an already-clear flag is harmless.
    const discard = () => {
      if (view() !== 'settings') return
      setSettingsDirty(false)
      proceed()
    }
    const decision = confirm('Discard unsaved Cortana settings changes?', {
      destructive: true,
    })
    if (typeof decision === 'boolean') {
      if (decision) discard()
      return
    }
    void decision.then((confirmed) => {
      if (confirmed) discard()
      return confirmed
    })
  }
  function navigate(next: AppView) {
    const go = () => {
      setView(next)
      // Returning to Knowledge restores the default tab unless the last
      // surface is the completed answer, which stays the active result.
      if (next === 'knowledge' && workspaceTab() !== 'answer') setWorkspaceTab('document')
    }
    if (next === 'settings') go()
    else leaveSettings(go)
  }
  function focusSearch() {
    leaveSettings(() => {
      // Help closing would return focus to its opener after the search menu
      // has opened, and the menu closes when focus leaves it. Send that
      // returning focus to the search box instead.
      if (helpOpen()) helpReturnFocus = () => searchRef.current ?? undefined
      setHelpOpen(false)
      setView('knowledge')
      setSearchOpen(true)
      focusWhenReady(() => searchRef.current, true)
    })
  }
  function openAboutDialog(opener?: HTMLButtonElement) {
    aboutOpenerRef.current = opener
    setAboutDialogMounted(true)
    setAboutOpen(true)
  }
  function openHelpDialog(opener?: HTMLButtonElement) {
    leaveSettings(() => {
      helpOpenerRef.current = opener
      helpReturnFocus = undefined
      setHelpDialogMounted(true)
      setHelpOpen(true)
    })
  }
  function openUpdateDialog(opener?: HTMLButtonElement) {
    leaveSettings(() => {
      updateDialogOpenerRef.current = opener
      setUpdateDialogMounted(true)
      setUpdateDialogOpen(true)
    })
  }
  function openFeedback() {
    leaveSettings(() => {
      void (async () => {
        try {
          await openExternal(
            cortanaFeedbackUrl(desktopInfo()?.desktop_version, isDesktopApp ? 'desktop' : 'web')
          )
          setFeedbackError('')
        } catch (caught: unknown) {
          setFeedbackError(
            caught instanceof Error
              ? `Could not open the Cortana feedback form: ${caught.message}. Please try again.`
              : 'Could not open the Cortana feedback form. Please try again.'
          )
        }
      })()
    })
  }
  // Both side panels belong to Knowledge and are hidden while the graph is
  // full-screen: return there first, so what is picked in a panel is seen.
  function showKnowledgePanels() {
    setView('knowledge')
    if (workspaceTab() === 'graph') setWorkspaceTab('document')
  }
  function revealSourcePanel() {
    showKnowledgePanels()
    // A wide window holds the panel in the sidebar, which may be collapsed.
    if (sourcePaneVisible()) setSidebarOpen(true)
    else setLeftOpen(true)
  }
  function focusDocumentFilter() {
    leaveSettings(() => {
      revealSourcePanel()
      focusWhenReady(() => document.getElementById('document-filter') as HTMLElement | null)
    })
  }
  // The search field lives in the top bar's search menu, so its ref outlives the
  // element once the menu closes. Only a connected field is a usable origin.
  function searchOrigin(): HTMLElement | null {
    return searchRef.current?.isConnected ? searchRef.current : searchTriggerRef.current
  }
  function panelOrigin(origin?: HTMLElement | null) {
    return (
      origin ??
      (document.activeElement instanceof HTMLElement && document.activeElement !== document.body
        ? document.activeElement
        : searchOrigin())
    )
  }
  function openSourcePanel(origin?: HTMLElement | null) {
    sourcePanelOriginRef.current = panelOrigin(origin)
    leaveSettings(revealSourcePanel)
  }
  function openContextPanel(origin?: HTMLElement | null) {
    contextPanelOriginRef.current = panelOrigin(origin)
    leaveSettings(() => {
      showKnowledgePanels()
      if (!contextPaneVisible()) setRightOpen(true)
    })
  }
  function openCommandPalette(origin?: HTMLElement | null) {
    commandPaletteOriginRef.current =
      origin ??
      (document.activeElement instanceof HTMLElement && document.activeElement !== document.body
        ? document.activeElement
        : searchOrigin())
    // Keep keyboard opens anchored to the search trigger when the page has no
    // focused control; the shared dialog restores this explicit origin.
    commandPaletteOriginRef.current?.focus()
    setCommandPaletteMounted(true)
    setCommandPaletteOpen(true)
  }
  function cancelSourceJob(id: string) {
    if (sourceCancelInFlight.has(id)) return
    const current = sourceJobs.jobs.find((job) => job.id === id)
    if (!current || current.status !== 'running') return
    sourceCancelInFlight.add(id)
    const rollback = sourceJobs.remember({
      ...current,
      status: 'cancelling',
      summary: `Cancelling source ${current.operation}…`,
    })
    setSourceJobError('')
    void cancelDesktopSourceValidation(id)
      .then(sourceJobs.remember)
      .then(() => setSourceJobError(''))
      .catch((caught: unknown) => {
        // If native cancellation failed before it could change the job,
        // restore the last known running snapshot so the operator can retry.
        rollback()
        setSourceJobError(errorMessage(caught, 'Source job cancellation failed'))
      })
      .finally(() => {
        sourceCancelInFlight.delete(id)
      })
  }
  const retryStatus = () => {
    statusRefresh?.()
  }
  const retryDocuments = () => {
    setDocumentsError('')
    setDocumentRetryNonce((current) => current + 1)
  }
  function openGraph() {
    leaveSettings(() => {
      setView('knowledge')
      setWorkspaceTab('graph')
    })
  }
  function retryGraph() {
    setGraphRetryNonce((current) => current + 1)
  }
  const graphFullScreen = () => view() === 'knowledge' && workspaceTab() === 'graph'
  // Measure the actual split area so the shared pixel constraints continue to
  // work when the user expands the rail. The viewport estimate is only a
  // fallback for headless layout engines that report a zero content width.
  const paneAreaWidth = () =>
    Math.max(
      1,
      paneGroupWidth() ||
        window.innerWidth -
          (sourcePaneVisible()
            ? document.querySelector('[data-collapsed]')?.getAttribute('data-collapsed') === 'true'
              ? 74
              : 236
            : 0)
    )
  const sourcePaneActive = () => sourcePaneVisible() && sidebarOpen() && !graphFullScreen()
  const contextPaneActive = () => contextPaneVisible() && !graphFullScreen()
  const minimumWorkspaceWidth = () =>
    graphFullScreen() || !sourcePaneVisible() ? 0 : contextPaneVisible() ? 520 : 300
  // Read by the top bar, both panes and both resize handles: a drag would
  // otherwise recompute the layout once per reader on every pointer move.
  const paneWidths = createMemo(() => {
    const available = paneAreaWidth()
    const minimumWorkspace = minimumWorkspaceWidth()
    const sourceMinimum = sourcePaneActive() ? 220 : 0
    const contextMinimum = contextPaneActive() ? 280 : 0
    const sourcePaneWidth = sourcePaneActive()
      ? Math.max(
          sourceMinimum,
          Math.min(sourceWidth(), 520, available - minimumWorkspace - contextMinimum)
        )
      : 0
    const context = contextPaneActive()
      ? Math.max(
          contextMinimum,
          Math.min(contextWidth(), 520, available - minimumWorkspace - sourcePaneWidth)
        )
      : 0
    return {
      available,
      source: sourcePaneWidth,
      context,
      workspace: Math.max(0, available - sourcePaneWidth - context),
    }
  })
  const sourceMaximum = () =>
    Math.max(
      220,
      Math.min(520, paneAreaWidth() - minimumWorkspaceWidth() - (contextPaneActive() ? 280 : 0))
    )
  const contextMaximum = () =>
    Math.max(280, Math.min(520, paneAreaWidth() - minimumWorkspaceWidth() - paneWidths().source))
  const updatePaneWidths = (next: { source?: number; context?: number }) => {
    if (graphFullScreen() || !sourcePaneVisible()) return
    const available = paneAreaWidth()
    const nextSource = sourcePaneActive()
      ? Math.max(220, Math.round(next.source ?? sourceWidth()))
      : sourceWidth()
    const nextContext = contextPaneActive()
      ? Math.max(280, Math.round(next.context ?? contextWidth()))
      : contextWidth()
    const boundedSource = Math.max(
      220,
      Math.min(
        nextSource,
        520,
        available - minimumWorkspaceWidth() - (contextPaneActive() ? 280 : 0)
      )
    )
    const boundedContext = contextPaneActive()
      ? Math.max(
          280,
          Math.min(nextContext, 520, available - minimumWorkspaceWidth() - boundedSource)
        )
      : contextWidth()
    const sourceChanged = sourcePaneActive() && boundedSource !== sourceWidth()
    const contextChanged = contextPaneActive() && boundedContext !== contextWidth()
    if (!sourceChanged && !contextChanged) return
    setSourceWidth(boundedSource)
    setContextWidth(boundedContext)
  }
  // A drag reports every pointer move; the widths are saved once it ends.
  const persistPaneWidths = () => {
    try {
      window.localStorage.setItem(
        paneWidthsStorageKey,
        JSON.stringify({ source: sourceWidth(), context: contextWidth() })
      )
    } catch {
      // Resizing remains available when browser storage is disabled.
    }
  }
  const configuredSourcesForWorkspace = createMemo(() => {
    if (!effectiveWorkspace()) return []
    return Array.from(
      new Set([
        ...(desktopSettings()?.sources ?? [])
          .filter((item) => item.project === effectiveWorkspace())
          .flatMap((item) =>
            [item.name, item.source].filter((value): value is string => Boolean(value))
          ),
        ...(status()?.ingestion.configured_sources ?? [])
          .filter((item) => item.project === effectiveWorkspace())
          .map((item) => item.source),
        ...(status()?.sources ?? [])
          .filter((item) => item.project === effectiveWorkspace())
          .map((item) => item.source),
      ])
    )
  })
  // Settings may arrive before the runtime status call. An empty settings
  // source list is not enough evidence to evict a persisted source because
  // the runtime may still report configured/indexed sources shortly after
  // launch. Treat the inventory as authoritative once status is available,
  // or once non-empty saved source settings are present.
  const sourceInventoryReady = () =>
    status() !== null || (desktopSettings()?.sources.length ?? 0) > 0
  const desktopSourceActionsReady = () =>
    isDesktopApp &&
    desktopSettings() !== null &&
    !desktopSettings()!.needs_setup &&
    desktopSettings()!.sources.length > 0
  const workspaceScope = () =>
    workspaces()
      .map((item) => item.id)
      .join('\u0000')
  // The workspace to auto-select, or null while the selection stands.
  const workspaceAutoSelection = createMemo(() => {
    if (!workspaceScope()) return null
    // Wait for the canonical workspace inventory before auto-selecting; the
    // status-derived fallback list has a different order and would leave the
    // shell pinned to the wrong workspace. Demo mode loads its own desktop
    // settings after a dynamic import, so it waits for them the same way.
    if ((isDesktopApp || isDemoMode) && desktopSettings() === null) return null
    if (workspace() && workspaces().some((item) => item.id === workspace())) return null
    return workspaces()[0]?.id ?? ''
  })
  createEffect(workspaceAutoSelection, (next) => {
    if (next === null) return
    // Reconciles the workspace selection with the loaded inventory and
    // persists it. chooseWorkspace is the click handler's path and reads the
    // current selection as of now, as it does on a click.
    untrack(() => chooseWorkspace(next))
  })
  const sourceEvicted = createMemo(
    () =>
      isDesktopApp &&
      source() !== '' &&
      desktopSettings() !== null &&
      sourceInventoryReady() &&
      !configuredSourcesForWorkspace().includes(source())
  )
  createEffect(
    () => (sourceEvicted() ? effectiveWorkspace() : null),
    (workspaceId) => {
      if (workspaceId === null) return
      writeSourceSelectionPreference('')
      // A request still running for that source has no scope to answer to: end it,
      // or its spinner would never clear.
      untrack(() => {
        abortSearchRequest()
        abortContextRequest()
      })
      // evicts a source no longer in the configured inventory; also persists and rescopes
      setSource('')
      untrack(() => scopeSources(workspaceId, ''))
    }
  )

  const knowledgeMounted = createMemo<boolean>((mounted) => mounted || view() === 'knowledge')

  // The Graph rail is a full-screen alternative to the document workspace:
  // while it is active the source and context panels collapse so the graph
  // spans the whole width between the rail and the status bar.
  return (
    <ShellProvider sidebarOpen={sidebarOpen} onSidebarOpenChange={setSidebarOpen}>
      <ApplicationShell
        header={{
          systemActions: () => (
            <>
              <StatusChip
                label={`Index: ${statusError() ? 'offline' : status() ? 'online' : 'checking'}`}
                tone={statusError() ? 'danger' : status() ? 'success' : 'unknown'}
              />
              <Button
                variant="ghost"
                size="sm"
                tooltip="Review indexed documents, source counts, and retrieval metrics."
                onClick={() => leaveSettings(() => setView('index'))}
              >
                View index metrics
              </Button>
              <Button
                variant="ghost"
                size="sm"
                tooltip="Configure sources and their workspace assignments."
                onClick={() => openSettingsAt('sources')}
              >
                Configure sources
              </Button>
              <ActiveSourceJobs
                jobs={sourceJobs.jobs}
                onOpen={() => leaveSettings(() => setView('inbox'))}
              />
              <SourceJobsErrorIndicator
                error={sourceJobsError()}
                onOpen={() => leaveSettings(() => setView('inbox'))}
              />
              <SourceJobAttentionIndicator
                jobs={sourceJobs.jobs}
                onOpen={() => leaveSettings(() => setView('inbox'))}
              />
              <InstallerIndicator job={installerJob()} onOpen={() => openSettingsAt('readiness')} />
              <ServiceActivityIndicator
                activity={serviceActivity()}
                onOpen={() => openSettingsAt('services')}
              />
              <ReadinessActivityIndicator
                activity={readinessActivity()}
                onOpen={() => openSettingsAt('readiness')}
              />
              <ServiceHealthIndicator
                report={desktopServices()}
                error={desktopServicesError()}
                embeddingRequired={desktopSettings()?.embedding.provider !== 'cloud'}
                onOpen={() => openSettingsAt('services')}
              />
              {isDesktopApp ? (
                <Button
                  tooltip="Cortana · Updates"
                  variant="ghost"
                  size="sm"
                  type="button"
                  onClick={(event) => openUpdateDialog(event.currentTarget)}
                >
                  Cortana {desktopInfo()?.desktop_version || '—'} · Updates
                  {desktopUpdateStatusSuffix(desktopUpdate())}
                </Button>
              ) : null}
            </>
          ),
          get query() {
            return query()
          },
          get loading() {
            return loading()
          },
          searchRef,
          searchTriggerRef,
          onSystemStatusOpenChange: setSystemStatusOpen,
          get searchOpen() {
            return searchOpen()
          },
          onSearchOpenChange: setSearchOpen,
          get canGoBack() {
            return queryHistoryIndex() > 0
          },
          get canGoForward() {
            return queryHistoryIndex() >= 0 && queryHistoryIndex() < queryHistory().length - 1
          },
          onQueryChange: setQuery,
          onSubmit: submit,
          onReflect: () => leaveSettings(() => void runReflection()),
          onHistoryBack: () => stepSearchHistory(-1),
          onHistoryForward: () => stepSearchHistory(1),
          onOpenSources: openSourcePanel,
          onOpenFilters: focusDocumentFilter,
          onOpenHistory: () => navigate('conversations'),
          onOpenContext: openContextPanel,
          onOpenCommands: openCommandPalette,
          get workspaces() {
            return workspaces()
          },
          get workspace() {
            return effectiveWorkspace()
          },
          onWorkspaceChange: chooseWorkspace,
          onManageWorkspaces: () => openSettingsAt('workspaces'),
          get hasSidebar() {
            return view() === 'knowledge' && !graphFullScreen()
          },
          get sidebarWidth() {
            return paneWidths().source
          },
          get location() {
            return view() === 'knowledge'
              ? workspaceTab() === 'graph'
                ? 'Graph'
                : workspaceTab() === 'timeline'
                  ? 'Timeline'
                  : 'Knowledge'
              : view() === 'agent-tools'
                ? 'Agent tools'
                : view()[0].toUpperCase() + view().slice(1)
          },
        }}
        navigation={{
          get view() {
            return view()
          },
          get workspaceTab() {
            return workspaceTab()
          },
          onNavigate: navigate,
          onOpenGraph: openGraph,
          onOpenAbout: openAboutDialog,
          onOpenHelp: openHelpDialog,
          onOpenFeedback: openFeedback,
          onOpenUpdates: openUpdateDialog,
          onSearch: focusSearch,
        }}
        workspaces={workspaces()}
        workspace={effectiveWorkspace()}
        onWorkspaceChange={chooseWorkspace}
        status={
          <StatusBar demo={isDemoMode}>
            <StatusBarItem>
              Index {statusError() ? 'offline' : status() ? 'online' : 'checking'}
            </StatusBarItem>
            <StatusBarItem title={status()?.embedding_fingerprint ?? undefined}>
              Embedding: {embeddingLabel(status()?.embedding_fingerprint)}
            </StatusBarItem>
            <StatusBarItem>Query: {status()?.query.mode ?? '—'}</StatusBarItem>
            <StatusBarItem>
              <FileText class="mr-1 inline size-3" aria-hidden="true" />
              Docs: {status() ? status()!.documents.toLocaleString() : '—'}
            </StatusBarItem>
            <IngestionIndicator status={status()} />
          </StatusBar>
        }
      >
        <div
          class="m7-app-content flex min-h-0 min-w-0 flex-1 overflow-hidden"
          data-m7-production-shell-ready=""
        >
          {view() === 'settings' ? (
            <Loading
              fallback={
                <div tabindex={-1} class="settings-view relative" aria-busy="true">
                  <LoadingBar label="Loading settings" />
                </div>
              }
            >
              <SettingsView
                desktopSettings={desktopSettings() ?? undefined}
                sourceSummaries={configuredSources(status())}
                onLoaded={applyDesktopSettings}
                onInvalidated={() => setDesktopSettings(null)}
                initialSection={settingsSection()}
                onDirtyChange={setSettingsDirty}
                onJob={sourceJobs.remember}
                sourceJobs={sourceJobs.jobs}
                installerJob={installerJob()}
                onInstallerJob={setInstallerJob}
                readiness={desktopReadiness()}
                onReadiness={setDesktopReadiness}
                readinessActivity={readinessActivity()}
                onReadinessScan={runReadinessScan}
                services={desktopServices()}
                onServices={(nextServices) => {
                  setDesktopServices(nextServices)
                  if (nextServices.activity) setServiceActivity(nextServices.activity)
                }}
                servicesError={desktopServicesError()}
                onServicesError={setDesktopServicesError}
                desktopInfo={desktopInfo()}
                onDesktopInfo={setDesktopInfo}
                serviceActivity={serviceActivity()}
                onServiceActivity={setServiceActivity}
                onSaved={(next) => {
                  applyDesktopSettings(next)
                  setSettingsDirty(false)
                  // A settings save can change the configured embedding/runtime
                  // services. Refresh the shell-owned snapshots immediately rather
                  // than waiting for the next 15-second health tick.
                  servicesRefresh?.()
                  statusRefresh?.()
                  const infoRequestId = ++desktopInfoRequestId
                  void getDesktopInfo()
                    .then((nextInfo) => {
                      if (desktopInfoRequestId === infoRequestId) {
                        setDesktopInfo(nextInfo)
                      }
                      return null
                    })
                    .catch(() => {
                      // Keep the previous metadata snapshot when the refresh is
                      // unavailable; the Services panel can retry explicitly.
                    })
                  if (
                    !next.workspaces.some((item) => item.id === effectiveWorkspace()) &&
                    next.workspaces.length > 0
                  ) {
                    chooseWorkspace(next.workspaces[0].id)
                  } else if (
                    source() &&
                    !next.sources.some(
                      (item) =>
                        (item.name === source() || item.source === source()) &&
                        (!effectiveWorkspace() || item.project === effectiveWorkspace())
                    )
                  ) {
                    abortSearchRequest()
                    abortContextRequest()
                    clearScopedResults(effectiveWorkspace(), '')
                    scopeSources(effectiveWorkspace(), '')
                    setSource('')
                    if (isDesktopApp) writeSourceSelectionPreference('')
                  }
                }}
              />
            </Loading>
          ) : null}
          {/* Knowledge mounts on its first visit, then stays mounted (hidden) while
              other views show: returning restores the open document, scroll and
              panes instantly instead of rebuilding the list and both panels. */}
          <Show when={knowledgeMounted()}>
            <div
              ref={setPaneGroupElement}
              class="m7-workspace-split relative flex"
              hidden={view() !== 'knowledge'}
            >
              <PixelPane
                id="m7-sources-sidebar"
                role="region"
                aria-label="Sources and documents"
                width={paneWidths().source}
              >
                {/* Hidden, not unmounted: the graph's full-screen mode keeps the panels'
                    state and avoids rebuilding them when the graph closes. */}
                <div class="contents" hidden={graphFullScreen()}>
                  <PanelBoundary
                    side="start"
                    breakpoint={800}
                    open={leftOpen()}
                    title="Sources and documents"
                    description="Choose the source or document used by the current workspace."
                    finalFocus={sourcePanelOriginRef}
                    onOpenChange={setLeftOpen}
                  >
                    <SourcePanel
                      status={status()}
                      workspace={effectiveWorkspace()}
                      workspaces={workspaces()}
                      documentQuery={documentQuery()}
                      documentScope={documentScope()}
                      selected={source()}
                      documents={documents}
                      selectedDocument={activeDocument()?.id ?? ''}
                      documentsLoading={documentsLoading()}
                      documentsError={documentsError()}
                      hasMoreDocuments={Boolean(documentCursor())}
                      statusError={statusError()}
                      onRetryStatus={retryStatus}
                      sourceJobError={sourceJobsError()}
                      onRetrySourceJobs={sourceJobsRetry()}
                      onSelect={chooseSource}
                      onDocumentQueryChange={setDocumentQuery}
                      onSelectDocument={(id) => void chooseDocument(id)}
                      onPrefetchDocument={prefetchDocument}
                      onLoadMoreDocuments={loadMoreDocuments}
                      onRetryDocuments={retryDocuments}
                      onOpenSourcesSettings={() => {
                        openSettingsAt('sources')
                        focusWhenReady(
                          () =>
                            document.querySelector(
                              '.settings-view:not([aria-busy])'
                            ) as HTMLElement | null
                        )
                      }}
                      onOpenSourceSetup={
                        desktopSourceActionsReady()
                          ? (name, project) => void openSourceSetup(name, project)
                          : undefined
                      }
                      onAuthorizeSource={
                        desktopSourceActionsReady()
                          ? (name, project) => void authorizeSource(name, project)
                          : undefined
                      }
                      onRemoveEmptied={
                        desktopSourceActionsReady()
                          ? (name, project) => void removeEmptied(name, project)
                          : undefined
                      }
                      onToggleSource={
                        desktopSourceActionsReady()
                          ? (name, project, enabled) => void toggleSource(name, project, enabled)
                          : undefined
                      }
                      sourceToggleBusy={sourceToggleBusy()}
                      sourceToggleDisabled={
                        settingsDirty() ||
                        desktopSettings() === null ||
                        Boolean(desktopSettings()?.needs_setup)
                      }
                      sourceToggleError={sourceToggleError()}
                      sourceToggleNotice={sourceToggleNotice()}
                      onClose={() => setLeftOpen(false)}
                      onCancelSourceJob={cancelSourceJob}
                      jobs={sourceJobs.jobs}
                    />
                  </PanelBoundary>
                </div>
              </PixelPane>
              <PixelPane role="region" aria-label="Knowledge workspace">
                <Workspace
                  query={activeQuery()}
                  answer={answer()}
                  selectResultOnChange={false}
                  reflection={reflection()}
                  evidence={evidence}
                  selected={selected()}
                  loading={loading()}
                  error={error()}
                  document={activeDocument()}
                  documentLoading={documentLoading()}
                  documentError={failedDocument()?.message}
                  onRetryDocument={() => {
                    const failed = failedDocument()
                    if (failed) void chooseDocument(failed.id)
                  }}
                  selectDocumentOnChange={false}
                  graph={graph()}
                  graphLoading={graphLoading()}
                  graphError={graphError()}
                  graphAppendLoading={graphAppendLoading()}
                  graphPaginationReady={graphPaginationReady()}
                  onLoadMoreGraph={loadMoreGraph}
                  onRetryGraph={retryGraph}
                  tab={workspaceTab()}
                  onTabChange={setWorkspaceTab}
                  onSelect={setSelected}
                  onSelectDocument={(id) => void chooseDocument(id)}
                  onFocusGraphNode={focusGraphNode}
                  graphFocused={graphFocusDocumentId() !== null}
                  onResetGraphFocus={() => navigateGraphFocus(null)}
                  graphCanGoBack={graphFocusHistoryIndex() > 0}
                  graphCanGoForward={graphFocusHistoryIndex() + 1 < graphFocusHistory().length}
                  onGraphBack={() => navigateGraphHistory(-1)}
                  onGraphForward={() => navigateGraphHistory(1)}
                  graphEdgeKind={graphEdgeKind()}
                  onGraphEdgeKindChange={setGraphEdgeKind}
                  graphOrigin={graphOrigin()}
                  onGraphOriginChange={setGraphOrigin}
                  graphMinConfidence={graphMinConfidence()}
                  onGraphMinConfidenceChange={setGraphMinConfidence}
                  onRetry={retrySearch}
                />
              </PixelPane>
              <PixelPane role="region" aria-label="Agent context" width={paneWidths().context}>
                {/* Hidden, not unmounted: the graph's full-screen mode keeps the panels'
                    state and avoids rebuilding them when the graph closes. */}
                <div class="contents" hidden={graphFullScreen()}>
                  <PanelBoundary
                    side="end"
                    breakpoint={1281}
                    open={rightOpen()}
                    title="Agent context"
                    description="Evidence and memory shared with agents."
                    finalFocus={contextPanelOriginRef}
                    onOpenChange={setRightOpen}
                  >
                    <ContextPanel
                      query={activeQuery()}
                      evidence={evidence}
                      answer={answer()}
                      selected={selected()}
                      status={status()}
                      context={agentContext()}
                      contextTokens={agentContextTokens()}
                      serverContext={contextBundle()}
                      contextLoading={contextLoading()}
                      contextError={contextError()}
                      onRetrieveContext={() => void retrieveAgentContext()}
                      onSelect={(index) => {
                        setSelected(index)
                        // The passage shows in the workspace, behind the drawer.
                        setWorkspaceTab('sources')
                        setRightOpen(false)
                      }}
                      onClose={() => setRightOpen(false)}
                    />
                  </PanelBoundary>
                </div>
              </PixelPane>
              <Show when={sourcePaneActive()}>
                <PixelResizeHandle
                  side="left"
                  label="Resize sources panel"
                  controls="m7-sources-sidebar"
                  value={paneWidths().source}
                  minimum={220}
                  maximum={sourceMaximum()}
                  onChange={(width) => updatePaneWidths({ source: width })}
                  onCommit={persistPaneWidths}
                />
              </Show>
              <Show when={contextPaneActive()}>
                <PixelResizeHandle
                  side="right"
                  label="Resize context panel"
                  value={paneWidths().context}
                  minimum={280}
                  maximum={contextMaximum()}
                  onChange={(width) => updatePaneWidths({ context: width })}
                  onCommit={persistPaneWidths}
                />
              </Show>
            </div>
          </Show>
          {view() === 'inbox' ? (
            <Loading
              fallback={
                <div class="utility-view" aria-busy="true">
                  <div role="status">Loading activity…</div>
                </div>
              }
            >
              <ActivityInbox
                status={status()}
                statusError={statusError()}
                sourceJobs={sourceJobs.jobs}
                sourceJobError={sourceJobsError()}
                onRetrySourceJobs={sourceJobsRetry()}
                onOpenSettings={() => openSettingsAt('sources')}
                onRetryStatus={retryStatus}
                onCancelSourceJob={cancelSourceJob}
              />
            </Loading>
          ) : view() !== 'knowledge' && view() !== 'settings' ? (
            <Loading
              fallback={
                <div class="utility-view" aria-busy="true">
                  <div role="status">Loading workspace view…</div>
                </div>
              }
            >
              <UtilityView
                kind={utilityKindOf(view())}
                lastAnswerServing={lastAnswerServing()}
                status={status()}
                statusError={statusError()}
                onRetryStatus={retryStatus}
                query={activeQuery()}
                answer={answer()}
                evidence={evidence}
                loading={loading()}
                error={error()}
                contextBundle={contextBundle()}
                contextLoading={contextLoading()}
                contextError={contextError()}
                contextTokens={agentContextTokens()}
                onSearchFocus={focusSearch}
                onRetrieveContext={() => void retrieveAgentContext()}
                onOpenSettings={() => openSettingsAt(view() === 'index' ? 'sources' : 'services')}
              />
            </Loading>
          ) : null}
          <Show when={aboutDialogMounted()}>
            <Loading>
              <AboutDialog
                open={aboutOpen()}
                onOpenChange={setAboutOpen}
                identity={{
                  name: 'Cortana',
                  icon: '/app-icon.svg',
                  version: desktopInfo()?.desktop_version,
                  platform: isDesktopApp ? 'desktop' : 'web',
                  copyright: 'Copyright © 2026 Cortana contributors',
                  sourceUrl: PROJECT_URL,
                }}
                openExternal={openExternal}
                restoreFocusRef={() => aboutOpenerRef.current}
              />
            </Loading>
          </Show>
          <Show when={helpDialogMounted()}>
            <Loading>
              <HelpCenterDialog
                open={helpOpen()}
                onClose={() => setHelpOpen(false)}
                openExternal={isDesktopApp ? openExternal : undefined}
                restoreFocusRef={() => helpReturnFocus?.()}
              />
            </Loading>
          </Show>
          <Show when={updateDialogMounted()}>
            <Loading>
              <UpdateDialog
                adapter={updateAdapter}
                appName="Cortana"
                appIcon="/app-icon.svg"
                fallbackVersion={desktopInfo()?.desktop_version}
                changelog={desktopUpdate()?.changelog}
                channelControl={
                  isDesktopApp
                    ? (controls) => (
                        <UpdateChannelControl
                          controls={controls}
                          reloadOn={() => updateDialogOpen()}
                        />
                      )
                    : undefined
                }
                open={updateDialogOpen()}
                onOpenChange={setUpdateDialogOpen}
                restoreFocusRef={() => updateDialogOpenerRef.current}
              />
            </Loading>
          </Show>
          <Show when={commandPaletteMounted()}>
            <Loading>
              <CommandPalette
                open={commandPaletteOpen()}
                finalFocus={commandPaletteOriginRef}
                onOpenChange={setCommandPaletteOpen}
                workspaces={workspaces()}
                onSearch={focusSearch}
                onFilterDocuments={focusDocumentFilter}
                onChooseWorkspace={(nextWorkspace) => {
                  chooseWorkspace(nextWorkspace)
                  setDocumentQuery('')
                }}
                onOpenSettings={() => setView('settings')}
              />
            </Loading>
          </Show>
        </div>
      </ApplicationShell>
    </ShellProvider>
  )
}
function IngestionIndicator(incoming: { status: BrainStatus | null }) {
  const props = incoming
  const runs = () => props.status?.sync_runs ?? []
  const running = () => runs().filter((run) => run.status === 'running').length
  const failed = () =>
    runs().filter((run) => ['failed', 'budget_exceeded'].includes(run.status)).length
  const state = () =>
    running()
      ? 'running'
      : failed()
        ? 'warning'
        : props.status?.ingestion.scheduled
          ? 'healthy'
          : 'manual'
  const label = () =>
    running()
      ? `${running()} running`
      : failed()
        ? `${failed()} ${failed() === 1 ? 'needs' : 'need'} attention`
        : props.status?.ingestion.scheduled
          ? 'scheduled'
          : 'paused · manual'
  return (
    <StatusChip
      label={`Ingestion: ${props.status ? label() : 'checking'}`}
      tone={
        !props.status
          ? 'unknown'
          : state() === 'running'
            ? 'info'
            : state() === 'warning'
              ? 'warning'
              : state() === 'healthy'
                ? 'success'
                : 'neutral'
      }
    />
  )
}
function ActiveSourceJobs(incoming: { jobs: DesktopSourceJob[]; onOpen: () => void }) {
  const props = incoming
  const active = () => activeJobs(props.jobs)
  const now = createClock(() => active().length > 0)
  const detail = () =>
    active()
      .map(
        (job) =>
          `${job.project} · ${job.source} · ${job.operation} · ${describeSourceJobProgress(job, Math.floor(now() / 1000))}`
      )
      .join(', ')
  return (
    <Show when={active().length > 0}>
      <Button
        variant="ghost"
        size="sm"
        type="button"
        aria-label="Open active source jobs"
        tooltip={`${detail()}. Open the activity inbox.`}
        onClick={props.onOpen}
      >
        <Spinner size="inline" label={false} /> {active().length} active source job
        {active().length === 1 ? '' : 's'}
      </Button>
    </Show>
  )
}
function SourceJobsErrorIndicator(incoming: { error: string; onOpen: () => void }) {
  const props = incoming
  const detail = () => props.error.replace(/\s+/g, ' ').trim()
  return (
    <Show when={detail()}>
      <Button
        variant="ghost"
        size="sm"
        type="button"
        aria-label="Open source job status"
        tooltip={`${detail()}. Open the activity inbox.`}
        onClick={props.onOpen}
      >
        Source job status unavailable
      </Button>
    </Show>
  )
}
function SourceJobAttentionIndicator(incoming: { jobs: DesktopSourceJob[]; onOpen: () => void }) {
  const props = incoming
  const attention = () => sourceJobAttention(props.jobs)
  const detail = () =>
    attention()
      .map((job) => `${job.project} · ${job.source} · ${job.status}`)
      .join(', ')
  return (
    <Show when={attention().length > 0}>
      <Button
        variant="ghost"
        size="sm"
        type="button"
        aria-label="Open source job attention"
        tooltip={`${detail()}. Open the activity inbox.`}
        onClick={props.onOpen}
      >
        <StatusChip compact label="Source jobs need attention" tone="danger" />{' '}
        {describeSourceJobAttention(attention().length)}
      </Button>
    </Show>
  )
}
function isActiveInstaller(job: DesktopInstallJob): boolean {
  return job.status === 'running' || job.status === 'cancelling'
}
function isMissingInstallerJobError(error: unknown): boolean {
  return error instanceof Error && error.message.includes('installation job was not found')
}
function InstallerIndicator(incoming: { job: DesktopInstallJob | null; onOpen: () => void }) {
  const props = incoming
  const job = () => props.job
  const active = () => job() !== null && isActiveInstaller(job()!)
  const state = () => (active() ? 'running' : job()?.status === 'succeeded' ? 'healthy' : 'warning')
  const label = () =>
    active() ? `Install: ${job()!.tool} · ${job()!.status}` : `Install: ${job()?.status}`
  return (
    <Show when={job()}>
      <Button
        variant="ghost"
        size="sm"
        type="button"
        aria-label={`Open installer status for ${job()!.tool}`}
        tooltip={`${job()!.summary}. Open readiness for details.`}
        onClick={props.onOpen}
      >
        <StatusChip
          label={label()}
          tone={state() === 'running' ? 'info' : state() === 'healthy' ? 'success' : 'warning'}
        />
      </Button>
    </Show>
  )
}
function ServiceActivityIndicator(incoming: {
  activity: DesktopServiceActivity | null
  onOpen: () => void
}) {
  const props = incoming
  const activity = () => props.activity
  const active = () => activity()?.status === 'running'
  const state = () =>
    active() ? 'running' : activity()?.status === 'succeeded' ? 'healthy' : 'warning'
  const action = () => (activity()?.action === 'install' ? 'Install' : activity()?.action)
  return (
    <Show when={activity()}>
      <Button
        variant="ghost"
        size="sm"
        type="button"
        aria-label="Open service activity"
        tooltip={`${action()} ${activity()!.target}${activity()!.detail ? `: ${activity()!.detail}` : ''}. Open services for details.`}
        onClick={props.onOpen}
      >
        <StatusChip
          label={`Service: ${action()} ${activity()!.target}${active() ? '…' : activity()!.status === 'succeeded' ? ' · done' : ' · failed'}`}
          tone={state() === 'running' ? 'info' : state() === 'healthy' ? 'success' : 'warning'}
        />
      </Button>
    </Show>
  )
}
function ReadinessActivityIndicator(incoming: {
  activity: DesktopReadinessActivity | null
  onOpen: () => void
}) {
  const props = incoming
  const activity = () => props.activity
  const active = () => activity()?.status === 'running'
  const state = () =>
    active() ? 'running' : activity()?.status === 'succeeded' ? 'healthy' : 'warning'
  return (
    <Show when={activity()}>
      <Button
        variant="ghost"
        size="sm"
        type="button"
        aria-label="Open readiness activity"
        tooltip={`${activity()!.detail || (active() ? 'System readiness scan is running.' : 'System readiness scan completed.')}`}
        onClick={props.onOpen}
      >
        <StatusChip
          label={`Readiness: ${active() ? 'scanning…' : activity()!.status === 'succeeded' ? 'ready' : 'failed'}`}
          tone={state() === 'running' ? 'info' : state() === 'healthy' ? 'success' : 'warning'}
        />
      </Button>
    </Show>
  )
}
export function ServiceHealthIndicator(incoming: {
  report: DesktopServiceReport | null
  error: string
  embeddingRequired?: boolean
  onOpen: () => void
}) {
  const props = merge(
    {
      embeddingRequired: true,
    },
    incoming
  )
  const report = () => props.report
  const core = () =>
    report()!.services.filter(
      (service) =>
        service.name === 'server' || (service.name === 'embedding' && props.embeddingRequired)
    )
  const coreLoaded = () => core().filter((service) => service.loaded).length
  // The last exit status is historical: a KeepAlive service keeps the code from
  // its previous run, and launchd also records the signal that stopped it for a
  // restart, so a recovered service would otherwise warn forever. Only a core
  // service that is *not* running can be failing because of it.
  const coreExitFailure = () =>
    core().some(
      (service) =>
        service.state !== 'running' &&
        service.last_exit_status !== null &&
        service.last_exit_status !== 0
    )
  const coreAttention = () =>
    core().length === 0 || coreLoaded() < core().length || coreExitFailure()
  const state = () => (!report()!.supported || coreAttention() ? 'warning' : 'healthy')
  const detail = () =>
    report()!
      .services.map(
        (service) =>
          `${service.name}: ${service.state || (service.installed ? 'installed' : 'not installed')}`
      )
      .join(' · ')
  const label = () =>
    !report()!.supported
      ? `Services: unsupported on ${report()!.platform}`
      : coreAttention()
        ? 'Services: core attention'
        : `Services: core ${coreLoaded()}/${core().length} online`
  return (
    <Switch>
      <Match when={props.error}>
        <Button
          variant="ghost"
          size="sm"
          type="button"
          aria-label="Open service health"
          tooltip={`${props.error}. Open Services for details.`}
          onClick={props.onOpen}
        >
          <StatusChip label={'Services: unavailable'} tone={'danger'} />
        </Button>
      </Match>
      <Match when={report()}>
        <Button
          variant="ghost"
          size="sm"
          type="button"
          aria-label="Open service health"
          tooltip={`${detail()}. Open Services to control or install them.`}
          onClick={props.onOpen}
        >
          <StatusChip label={label()} tone={state() === 'healthy' ? 'success' : 'warning'} />
        </Button>
      </Match>
    </Switch>
  )
}
function desktopUpdateStatusSuffix(update: DesktopUpdate | null): string {
  if (!update) return ''
  if (
    update.phase === 'downloading' ||
    update.phase === 'installing' ||
    update.phase === 'cancelling'
  ) {
    const percent =
      update.total_bytes && update.total_bytes > 0
        ? ` ${Math.min(100, Math.round((update.downloaded_bytes / update.total_bytes) * 100))}%`
        : ''
    return ` · ${update.phase}${percent}`
  }
  if (update.restart_required || update.phase === 'installed') return ' · Restart required'
  if (update.phase === 'failed') return ' · update failed'
  if (update.phase === 'cancelled') return ' · update cancelled'
  if (update.phase === 'unavailable') return ' · no signed package for this platform'
  if (update.phase === 'available' && update.available_version) {
    return ` · ${update.available_version} available`
  }
  return ''
}
