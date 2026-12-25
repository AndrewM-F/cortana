import { errorMessage } from '../../lib/errorMessage'
import { Spinner } from '@adea-ai/ui/components/ui/spinner'
import { EmptyState } from '@adea-ai/ui/components/ui/empty'
import {
  Accordion,
  AccordionItem,
  AccordionTrigger,
  AccordionContent,
} from '@adea-ai/ui/components/ui/accordion'
import { Label } from '@adea-ai/ui/components/ui/label'
import { EntityIcon } from '@adea-ai/ui/components/ui/entity-icon'
import { Badge } from '@adea-ai/ui/components/ui/badge'
import {
  AlertTriangle,
  CircleStop,
  ExternalLink,
  File,
  FolderOpen,
  KeyRound,
  Plus,
  RefreshCw,
  ShieldCheck,
  Trash2,
  Zap,
} from '@lucide/solid'
import { createEffect, createMemo, createSignal, For, Show, untrack } from 'solid-js'
import { cn } from '@adea-ai/ui/lib/utils'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@adea-ai/ui/components/ui/dialog'
import { WorkspaceLogo } from '../../workspaceLogos'
import { sourceJobOperationLabel } from '../../sourceJobs'
import { SourceIcon } from '../sourceIcons'
import { sourceDisplayName, sourceProvider } from '../sourceIconData'
import {
  cancelDesktopSourceValidation,
  getDesktopSourceValidation,
  openDesktopSourceSetup,
  startDesktopSourceAuthorization,
} from '../../api/api'
import {
  listDesktopBuzzCommunities,
  listDesktopDiscordChannels,
  listDesktopDiscordServers,
  listDesktopGithubRepositories,
  listDesktopSlackWorkspaces,
  removeDesktopSource,
  pickDesktopPath,
  planDesktopInitialSync,
  startDesktopInitialSync,
  startDesktopSourceConnectionCheck,
  startDesktopSourceTrialSync,
  startDesktopSourceValidation,
} from '../../api/settingsApi'
import { EMPTIED_LABEL, isEmptied } from '../../operations'
import { INITIAL_SYNC_BUDGETS } from '../../types'
import type {
  BuzzCommunitySummary,
  DesktopInitialSyncPlan,
  DesktopSettings,
  DesktopSourceJob,
  DiscordGuildChannels,
  DiscordServerSummary,
  GithubRepositorySummary,
  InitialSyncBudget,
  SlackWorkspaceSummary,
  SourceKind,
  SourceSettings,
  SourceWithSync,
} from '../../types'
import { useSettingsConfirm } from './SettingsConfirm'
import { type SettingsSectionProps } from './settingsSectionProps'
import { StatusGlyph } from './SettingsWorkflowShared'
import { ListInput, ListTextarea } from './ListField'
import { applyConfirmed, jobGlyphState, sourceSubtitle, splitLines } from './SettingsWorkflowUtils'
import { useDesktopForeground } from '../../lib/foreground'
import { Text } from '@adea-ai/ui/components/ui/typography'
import { PropertyList, PropertyTerm, PropertyValue } from '@adea-ai/ui/components/composites/stat'
import { FormField, FieldGroup, NumberField } from '@adea-ai/ui/components/ui/field'
import { SettingsSection } from '@adea-ai/ui/components/composites/settings'
import { ActionButton } from '@adea-ai/ui/components/composites/action-button'
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from '@adea-ai/ui/components/ui/card'
import { CodeBlock } from '@adea-ai/ui/components/ui/code-block'
import { ScrollArea } from '@adea-ai/ui/components/ui/scroll-area'
import { Checkbox } from '@adea-ai/ui/components/ui/checkbox'
import { Input } from '@adea-ai/ui/components/ui/input'
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
  SecretInputGroup,
} from '@adea-ai/ui/components/ui/input-group'
import { RadioGroupItem, RadioGroup } from '@adea-ai/ui/components/ui/radio-group'
import { NativeSelect } from '@adea-ai/ui/components/ui/native-select'
import { Switch } from '@adea-ai/ui/components/ui/switch'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@adea-ai/ui/components/ui/tabs'
import { pollIntervals } from '../../pollIntervals'
const SOURCE_KINDS: Array<{
  value: SourceKind
  label: string
}> = [
  {
    value: 'filesystem',
    label: 'Files and code',
  },
  {
    value: 'apple-notes',
    label: 'Apple Notes',
  },
  {
    value: 'buzz',
    label: 'Buzz',
  },
  {
    value: 'google-drive',
    label: 'Google Drive',
  },
  {
    value: 'gmail',
    label: 'Gmail',
  },
  {
    value: 'google-calendar',
    label: 'Google Calendar',
  },
  {
    value: 'github',
    label: 'GitHub code',
  },
  {
    value: 'slack',
    label: 'Slack',
  },
  {
    value: 'discord',
    label: 'Discord',
  },
]
const UNASSIGNED_WORKSPACE = '__unassigned__'
/**
 * Access-state text colour per tone; the text itself carries the meaning.
 * Authorization is per account (one Google token serves Drive, Gmail and
 * Calendar), so a dead grant reads on the card instead of surfacing later as a
 * connector error.
 */
const ACCESS_TONE_CLASS = {
  ok: 'text-foreground',
  warning: 'text-warning',
  error: 'text-destructive',
  muted: 'text-muted-foreground',
} as const
const FIELD_NAVIGATION_KEYS = new Set(['ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown'])
// An accordion root that moves between its triggers with these keys claims them even when they
// come from a field inside a panel, and cancels them. That stops the number fields stepping and
// the text fields moving their caret, so a key pressed in a field stays with the field. The
// ui-sdk accordion under @adea-ai/ui (Solid 2) does not navigate with these keys today; the
// guard keeps the fields working if it starts to.
function keepNavigationKeysInFields(event: KeyboardEvent) {
  if (
    FIELD_NAVIGATION_KEYS.has(event.key) &&
    (event.target instanceof HTMLInputElement || event.target instanceof HTMLTextAreaElement)
  ) {
    event.stopPropagation()
  }
}
/** A path field with a native picker beside it. */
function PathInput(props: {
  value: string
  disabled: boolean
  required?: boolean
  placeholder: string
  'aria-label'?: string
  chooseLabel: string
  onValue: (value: string) => void
  onChoose: () => void
}) {
  return (
    <InputGroup>
      <InputGroupInput
        value={props.value}
        disabled={props.disabled}
        required={props.required}
        placeholder={props.placeholder}
        aria-label={props['aria-label']}
        onInput={(event) => props.onValue(event.target.value)}
      />
      <InputGroupAddon align="end">
        <ActionButton
          variant="ghost"
          size="icon-sm"
          type="button"
          disabled={props.disabled}
          aria-label={props.chooseLabel}
          tooltip={props.chooseLabel}
          onClick={() => props.onChoose()}
        >
          <FolderOpen size={14} aria-hidden="true" />
        </ActionButton>
      </InputGroupAddon>
    </InputGroup>
  )
}

type DiscoveryKind = 'github' | 'discord-channels' | 'discord-servers' | 'slack' | 'buzz'

function discoveryKey(kind: DiscoveryKind, sourceName: string) {
  return `${kind}\u0000${sourceName}`
}

/** The list with `value` removed when present, appended when not. */
function toggledMember<T>(list: readonly T[], value: T): T[] {
  return list.includes(value) ? list.filter((item) => item !== value) : [...list, value]
}

function DiscoverButton(props: {
  /** Also the button's accessible name and visible text. */
  tooltip: string
  busy: boolean
  disabled: boolean
  onDiscover: () => void
}) {
  return (
    <ActionButton
      tooltip={props.tooltip}
      class="justify-self-start"
      variant="secondary"
      size="sm"
      type="button"
      aria-label={props.tooltip}
      disabled={props.disabled || props.busy}
      onClick={() => props.onDiscover()}
    >
      {props.busy ? (
        <Spinner size="sm" label={false} />
      ) : (
        <RefreshCw size={14} aria-hidden="true" />
      )}{' '}
      {props.tooltip}
    </ActionButton>
  )
}

function initialSourceWorkspace(settings: DesktopSettings): string {
  const workspaceIds = new Set(settings.workspaces.map((workspace) => workspace.id))
  if (settings.sources.some((source) => !workspaceIds.has(source.project))) {
    return UNASSIGNED_WORKSPACE
  }
  return (
    settings.workspaces.find((workspace) =>
      settings.sources.some((source) => source.project === workspace.id)
    )?.id ||
    settings.workspaces[0]?.id ||
    UNASSIGNED_WORKSPACE
  )
}
export function SourcesSection(
  incoming: SettingsSectionProps & {
    canValidate: boolean
    /** Per-source authorization and validation state from the brain status. */
    sourceSummaries?: SourceWithSync[]
    secretValues: Record<string, string>
    onSecret: (values: Record<string, string>) => void
    clearedSecrets: Set<string>
    onClearSecret: (name: string) => void
    onJob?: (job: DesktopSourceJob) => void | (() => void)
    sourceJobs?: DesktopSourceJob[]
    onPersistSources?: (sources: SourceSettings[]) => Promise<DesktopSettings>
    onSourceRemoved?: () => Promise<void>
    onRemovingChange?: (removing: boolean) => void
  }
) {
  const props = incoming
  const confirm = useSettingsConfirm()
  const [job, setJob] = createSignal<DesktopSourceJob | null>(null)
  const applyJob = (next: DesktopSourceJob) => {
    setJob(next)
    return props.onJob?.(next)
  }
  const [error, setError] = createSignal('')
  const [removing, setRemoving] = createSignal(false)
  // Per-source actions (setup, authorize, test, sync) all have to run against
  // saved configuration. Hiding them while the form is dirty left an empty row
  // with no hint that anything was missing, so the row keeps them and explains
  // the reason instead.
  const actionsBlocked = () => Boolean(activeJob()) || removing()
  const purgeSource = async (source: SourceSettings) => {
    if (!props.canValidate || actionsBlocked()) return
    setRemoving(true)
    props.onRemovingChange?.(true)
    setError('')
    try {
      const plan = await removeDesktopSource(source.name, true)
      if (!plan.configuration_fingerprint || plan.source !== source.name || !plan.project)
        throw new Error('Source purge preview is invalid')
      const approved = await confirm(
        `Remove ${plan.source} and permanently delete its indexed evidence in ${plan.project}? Currently ${plan.documents ?? 0} documents and ${plan.chunks ?? 0} chunks. This also deletes their vectors, code indexes and graph links. Native memory and backups are retained.`,
        { destructive: true }
      )
      if (!approved) return
      await removeDesktopSource(source.name, false, plan.configuration_fingerprint)
      const sources = props.settings.sources.filter((item) => item.name !== source.name)
      if (initialSync()?.source === source.name) setInitialSync(null)
      if (props.onSourceRemoved) await props.onSourceRemoved()
      else props.update((current) => ({ ...current, sources }))
    } catch (caught) {
      setError(errorMessage(caught, 'Source purge failed'))
    } finally {
      setRemoving(false)
      props.onRemovingChange?.(false)
    }
  }
  const summaryFor = (source: SourceSettings) =>
    props.sourceSummaries?.find((item) => item.name === source.name)
  /**
   * Whether a source can reach its data, in one line: authorization first
   * (a dead grant explains any later failure) and then validation coverage.
   * Authorization is per account (every Google service of one account shares a
   * single token file), so the token is named when the config has one.
   */
  const accessState = (source: SourceSettings) => {
    const summary = summaryFor(source)
    if (!summary) return null
    const account = source.token_path?.split('/').pop() ?? source.token_env ?? null
    const authorization = summary.authorization
    if (authorization && authorization.method !== 'none') {
      if (!authorization.authorized) {
        return {
          tone: 'error' as const,
          text: account ? `Not authorized (${account})` : 'Not authorized — authorize to continue',
        }
      }
    }
    if (isEmptied({ enabled: source.enabled, sync: summary.sync })) {
      return {
        tone: 'warning' as const,
        text: EMPTIED_LABEL,
      }
    }
    const validation = summary.validation
    if (!validation) {
      // Nothing has been validated yet: stay quiet rather than assert a state
      // the server has not reported.
      if (!authorization || authorization.method === 'none') return null
      return {
        tone: 'muted' as const,
        text: account
          ? `Authorized (${account}) · not validated yet`
          : 'Authorized · not validated yet',
      }
    }
    if (validation.status === 'failed') {
      if (validation.error_category === 'authorization') {
        return {
          tone: 'error' as const,
          text: `Needs re-authorization${account ? ` (${account})` : ''}${validation.error ? `: ${validation.error}` : ''}`,
        }
      }
      return {
        tone: 'error' as const,
        text: `Validation failed${validation.error ? `: ${validation.error}` : ''}`,
      }
    }
    if (validation.fresh === false) {
      return {
        tone: 'warning' as const,
        text: 'Validation stale — revalidate before the next sync',
      }
    }
    if (validation.complete === false) {
      return {
        tone: 'warning' as const,
        text: 'Sample validation only. Sync needs a full one.',
      }
    }
    const prefix = authorization?.authorized && account ? `Authorized (${account}) · ` : ''
    return { tone: 'ok' as const, text: `${prefix}Validated` }
  }
  const actionsReason = () =>
    props.canValidate ? null : 'Save source changes before using these actions'
  const [githubRepositories, setGithubRepositories] = createSignal<
    Record<
      string,
      {
        items: GithubRepositorySummary[]
        truncated: boolean
      }
    >
  >({})
  const [discordChannels, setDiscordChannels] = createSignal<
    Record<
      string,
      {
        guilds: DiscordGuildChannels[]
        truncated: boolean
      }
    >
  >({})
  const [discordServers, setDiscordServers] = createSignal<
    Record<
      string,
      {
        guilds: DiscordServerSummary[]
        truncated: boolean
      }
    >
  >({})
  const [slackWorkspaces, setSlackWorkspaces] = createSignal<
    Record<
      string,
      {
        teams: SlackWorkspaceSummary[]
        truncated: boolean
      }
    >
  >({})
  const [buzzCommunities, setBuzzCommunities] = createSignal<
    Record<
      string,
      {
        communities: BuzzCommunitySummary[]
        truncated: boolean
      }
    >
  >({})
  // The tab the section opens on; the reset effect below moves it when that
  // workspace goes away.
  const [sourceWorkspace, setSourceWorkspace] = createSignal(
    untrack(() => initialSourceWorkspace(props.settings))
  )
  const [sourceTypeOpen, setSourceTypeOpen] = createSignal(false)
  const [sourceType, setSourceType] = createSignal<SourceKind>('filesystem')
  const [connectingSource, setConnectingSource] = createSignal(false)
  const [initialSync, setInitialSync] = createSignal<{
    source: string
    budget: InitialSyncBudget
    plan: DesktopInitialSyncPlan | null
    planning: boolean
    flowError: string
  } | null>(null)
  let validationPlanKey = ''
  const sharedJobIds = new Set<string>()
  const cancelInFlight = new Set<string>()
  const foreground = useDesktopForeground()
  const workspaceIdList = createMemo(
    () => props.settings.workspaces.map((workspace) => workspace.id),
    {
      equals: (previous, next) =>
        previous.length === next.length && previous.every((id, index) => id === next[index]),
    }
  )
  const workspaceIds = createMemo(() => new Set(workspaceIdList()))
  // A source can move between workspaces without the workspace list changing,
  // so the tab badges read one shared count instead of a per-row snapshot.
  const sourceCountByWorkspace = createMemo(() => {
    const counts = new Map<string, number>()
    for (const source of props.settings.sources) {
      counts.set(source.project, (counts.get(source.project) ?? 0) + 1)
    }
    return counts
  })
  const unassignedSourceCount = createMemo(
    () => props.settings.sources.filter((source) => !workspaceIds().has(source.project)).length
  )
  const sourceWorkspaceIsAssigned = () => workspaceIds().has(sourceWorkspace())
  const visibleSources = () =>
    props.settings.sources
      .map((source, index) => ({
        source,
        index,
      }))
      .filter(({ source }) =>
        sourceWorkspace() === UNASSIGNED_WORKSPACE
          ? !workspaceIds().has(source.project)
          : source.project === sourceWorkspace()
      )
  const selectedWorkspace = () =>
    props.settings.workspaces.find(({ id }) => id === sourceWorkspace())
  // Memoized so only a change to the selection, its assignment or the
  // workspace inventory reaches the reset below.
  const workspaceResetKey = createMemo(() =>
    [
      sourceWorkspace(),
      sourceWorkspaceIsAssigned(),
      unassignedSourceCount(),
      workspaceIdList().join(' '),
    ].join(' ')
  )
  const workspaceNeedsReset = createMemo(() => {
    workspaceResetKey()
    return (
      !sourceWorkspaceIsAssigned() &&
      !(sourceWorkspace() === UNASSIGNED_WORKSPACE && unassignedSourceCount())
    )
  })
  createEffect(
    workspaceNeedsReset,
    (reset) => {
      // The settings as they are when the selection lost its workspace.
      if (reset) setSourceWorkspace(untrack(() => initialSourceWorkspace(props.settings)))
    },
    { defer: true }
  )

  // In the full Desktop shell, App owns one poller for the source-job list so
  // SourcePanel, the tray/status bar, and Settings all observe the same
  // snapshots. A standalone SettingsView still uses its local observer.
  createEffect(
    // The job ids are read here, in the compute, so the apply below only
    // compares plain strings.
    () => {
      const current = job()
      const shared = props.sourceJobs ? [...props.sourceJobs] : null
      return {
        shared,
        sharedIds: shared?.map((candidate) => candidate.id) ?? [],
        current,
        currentId: current?.id ?? '',
      }
    },
    ({ shared, sharedIds, current, currentId }) => {
      if (!shared) return
      const currentIds = new Set(sharedIds)
      sharedIds.forEach((id) => sharedJobIds.add(id))
      for (const id of sharedJobIds) {
        if (!currentIds.has(id) && id !== currentId) sharedJobIds.delete(id)
      }
      // A job may have started while Settings was unmounted. Adopt the newest
      // recovered snapshot so this section can show and cancel it immediately,
      // instead of only locking the editor in the background.
      if (!current) {
        // adopt the shared poller's recovered job snapshot
        if (shared[0]) setJob(shared[0])
        return
      }
      const next = shared[sharedIds.indexOf(currentId)]
      if (next && next !== current) {
        // reconcile with the shared job registry snapshot
        setJob(next)
      } else if (!next && sharedJobIds.has(currentId)) {
        sharedJobIds.delete(currentId)
        setJob(null)
      }
    }
  )
  const standalonePolledJob = () => {
    if (props.sourceJobs || !foreground()) return null
    const current = job()
    return current && ['running', 'cancelling'].includes(current.status) ? current : null
  }
  createEffect(standalonePolledJob, (polled) => {
    if (!polled) return
    let active = true
    const timer = window.setTimeout(() => {
      void getDesktopSourceValidation(polled.id)
        .then((result) => {
          if (!active) return null
          applyJob(result)
          return null
        })
        .catch((caught: unknown) => {
          if (active) {
            setError(errorMessage(caught, 'Source validation status failed'))
          }
        })
    }, pollIntervals.standaloneSourceJobMs)
    return () => {
      active = false
      window.clearTimeout(timer)
    }
  })
  const activeJob = () =>
    (job() && ['running', 'cancelling'].includes(job()!.status) ? job() : undefined) ??
    props.sourceJobs?.find((candidate) => ['running', 'cancelling'].includes(candidate.status))
  const observedJob = () => activeJob() ?? job() ?? props.sourceJobs?.[0]
  const initialSyncSource = () =>
    initialSync()
      ? props.settings.sources.find((item) => item.name === initialSync()!.source)
      : undefined
  const requestPlan = async (source: string, budget: InitialSyncBudget) => {
    setInitialSync((current) =>
      current && current.source === source
        ? {
            ...current,
            budget,
            plan: null,
            planning: true,
            flowError: '',
          }
        : current
    )
    try {
      const plan = await planDesktopInitialSync(source, budget)
      setInitialSync((current) =>
        current && current.source === source && current.budget === budget
          ? {
              ...current,
              plan,
              planning: false,
              flowError: '',
            }
          : current
      )
    } catch (caught) {
      setInitialSync((current) =>
        current && current.source === source
          ? {
              ...current,
              planning: false,
              flowError: errorMessage(caught, 'Initial sync plan request failed'),
            }
          : current
      )
    }
  }

  // Whether polling is owned by this section or by App, a successful
  // validation must unlock a fresh plan for the selected initial-sync budget.
  // Keeping this transition here avoids coupling the flow to one polling
  // implementation and prevents duplicate plan requests on rerenders.
  createEffect(
    () => {
      const observed = observedJob()
      const flow = initialSync()
      if (
        !observed ||
        observed.status !== 'succeeded' ||
        observed.operation !== 'validation' ||
        !flow ||
        flow.source !== observed.source
      ) {
        return null
      }
      return { key: `${observed.id}:${flow.budget}`, source: observed.source, budget: flow.budget }
    },
    (next) => {
      if (!next || validationPlanKey === next.key) return
      validationPlanKey = next.key
      void requestPlan(next.source, next.budget)
    }
  )
  const openInitialSync = (source: SourceSettings, budget: InitialSyncBudget = 'small') => {
    setError('')
    setInitialSync({
      source: source.name,
      budget,
      plan: null,
      planning: false,
      flowError: '',
    })
    void requestPlan(source.name, budget)
  }
  const validateInitialSyncBudget = async (source: SourceSettings) => {
    if (!initialSync()) return
    if (!props.canValidate) {
      setError(
        'Save source changes before checking the connection so the native runtime uses this exact config.'
      )
      return
    }
    const budget = initialSync()!.budget
    if (
      !(await confirm(
        `Validate ${source.name} for an initial sync budget?\n\nCortana may read up to ${budgetLabel(budget)} without embedding, indexing, reconciling, or starting a sync.`
      ))
    ) {
      return
    }
    setError('')
    try {
      applyJob(await startDesktopSourceValidation(source.name, budget))
    } catch (caught) {
      setError(errorMessage(caught, 'Budget validation failed to start'))
    }
  }
  const startInitialSync = async (source: SourceSettings) => {
    if (!initialSync()?.plan) return
    const plan = initialSync()!.plan!
    if (
      !(await confirm(
        `Start a guarded initial sync for ${source.name}?\n\nIt may embed and index at most ${plan.budget_documents} documents or ${mebibytes(plan.budget_bytes)} MiB for up to ${minutes(plan.budget_seconds)} minutes. It requires a matching successful validation, and it will not delete or reconcile existing records. Committed batches remain indexed if you cancel.`
      ))
    ) {
      return
    }
    setError('')
    try {
      const next = await startDesktopInitialSync(source.name, plan.budget, plan.plan_id)
      applyJob(next)
      setInitialSync(null)
    } catch (caught) {
      setError(errorMessage(caught, 'Initial sync failed to start'))
    }
  }
  const changeSource = (index: number, patch: Partial<SourceSettings>) => {
    const current = props.settings.sources[index]
    if (activeJob() && current?.name === activeJob()!.source) return
    // A native initial-sync plan is tied to the exact saved source config.
    // Editing or renaming that source invalidates the plan; force a fresh
    // plan/validation rather than leaving an old plan ID in the UI.
    if (initialSync() && current?.name === initialSync()!.source) setInitialSync(null)
    props.update((previous) => ({
      ...previous,
      sources: previous.sources.map((source, position) =>
        position === index
          ? {
              ...source,
              ...patch,
            }
          : source
      ),
    }))
  }
  const addSource = (kind: SourceKind, root: string | null = null) => {
    const targetWorkspace = sourceWorkspaceIsAssigned()
      ? sourceWorkspace()
      : props.settings.workspaces[0]?.id || 'personal'
    if (!sourceWorkspaceIsAssigned()) setSourceWorkspace(targetWorkspace)
    props.update((current) => {
      const source = newSource(current, targetWorkspace, kind)
      if (root) {
        source.root = root
        source.name = nextAvailablePathIdentifier(
          identifierFromPath(root),
          current.sources.map((item) => item.name)
        )
      }
      return {
        ...current,
        sources: [...current.sources, source],
      }
    })
    setSourceTypeOpen(false)
  }
  const addFilesystemSource = async (picker: 'directory' | 'source-file') => {
    setError('')
    try {
      const root = await pickDesktopPath(picker)
      if (root) addSource('filesystem', root)
    } catch (caught) {
      setError(errorMessage(caught, 'File selection failed'))
    }
  }
  const connectProviderSource = async (kind: SourceKind) => {
    if (!props.onPersistSources) {
      addSource(kind)
      return
    }
    if (kind === 'buzz') {
      addSource(kind)
      return
    }
    if (!props.canValidate) {
      setError('Save or discard current settings changes before connecting a provider.')
      return
    }
    setError('')
    setConnectingSource(true)
    try {
      const targetWorkspace = sourceWorkspaceIsAssigned()
        ? sourceWorkspace()
        : props.settings.workspaces[0]?.id || 'personal'
      const source = newSource(props.settings, targetWorkspace, kind)
      source.name = nextAvailablePathIdentifier(
        kind,
        props.settings.sources.map((item) => item.name)
      )
      // The desktop refuses to enable these before repositories or channels are
      // chosen, and those can only be discovered once the account is authorized.
      source.enabled = !['github', 'slack', 'discord'].includes(kind)
      if (kind !== 'apple-notes') {
        const oauthClientPath = await pickDesktopPath('oauth-client')
        if (!oauthClientPath) return
        const tokenPicker = isGoogleSource(kind)
          ? 'google-token'
          : kind === 'github'
            ? 'github-token'
            : kind === 'discord'
              ? 'discord-token'
              : 'slack-token'
        const tokenPath = await pickDesktopPath(tokenPicker)
        if (!tokenPath) return
        source.oauth_client_path = oauthClientPath
        source.token_path = tokenPath
        // Slack reads messages with its bot token; the token file only lists workspaces.
        source.token_env = kind === 'slack' ? defaultTokenEnv(kind) : null
      }
      await props.onPersistSources([...props.settings.sources, source])
      setSourceTypeOpen(false)
      if (kind === 'apple-notes') await openDesktopSourceSetup(source.name)
      else applyJob(await startDesktopSourceAuthorization(source.name))
    } catch (caught) {
      setError(errorMessage(caught, 'Source connection could not be started'))
    } finally {
      setConnectingSource(false)
    }
  }
  const checkSourceConnection = async (source: SourceSettings) => {
    if (!props.canValidate) {
      setError(
        'Save source changes before validating so the native runtime uses this exact config.'
      )
      return
    }
    if (
      !(await confirm(
        `Check the connection for ${source.name} now?\n\nCortana checks the configured path or credentials and does not index documents, record validation coverage, or start a sync.`
      ))
    ) {
      return
    }
    setError('')
    try {
      applyJob(await startDesktopSourceConnectionCheck(source.name))
    } catch (caught) {
      setError(errorMessage(caught, 'Source connection check failed to start'))
    }
  }
  const authorizeSource = async (source: SourceSettings) => {
    if (!props.canValidate) {
      setError(
        'Save source changes before authorizing so the native runtime uses this exact config.'
      )
      return
    }
    const provider = sourceProvider(source.kind)
    const authorizationGuidance =
      source.kind === 'discord'
        ? 'Cortana will ask the running Discord Desktop client for approval and store the resulting token in the configured private file.'
        : source.kind === 'apple-notes'
          ? 'Cortana will ask macOS for Automation access to Apple Notes during validation; no note data is read during this setup step.'
          : 'Cortana will open the system browser and store the resulting token in the configured private file.'
    if (
      !(await confirm(
        `Authorize ${source.name} with ${provider}?\n\n${authorizationGuidance} No source data is read during authorization.`
      ))
    ) {
      return
    }
    setError('')
    try {
      applyJob(await startDesktopSourceAuthorization(source.name))
    } catch (caught) {
      setError(errorMessage(caught, `${provider} authorization failed to start`))
    }
  }
  // In-flight discoveries, one entry per kind and source, so two discoveries
  // running side by side cannot clear each other's spinner.
  const [discoveriesInFlight, setDiscoveriesInFlight] = createSignal<ReadonlySet<string>>(new Set())
  const discovering = (kind: DiscoveryKind, sourceName: string) =>
    discoveriesInFlight().has(discoveryKey(kind, sourceName))
  const discover = async <T extends { truncated: boolean }>(
    kind: DiscoveryKind,
    source: SourceSettings,
    discovery: {
      /** What is discovered, for the save-first message. */
      noun: string
      request: (sourceName: string) => Promise<T>
      apply: (result: T) => void
      truncatedNotice: string
      failure: string
    }
  ) => {
    if (!props.canValidate) {
      setError(`Save source changes before discovering ${discovery.noun}.`)
      return
    }
    const key = discoveryKey(kind, source.name)
    setError('')
    setDiscoveriesInFlight((current) => new Set(current).add(key))
    try {
      const result = await discovery.request(source.name)
      discovery.apply(result)
      if (result.truncated) setError(discovery.truncatedNotice)
    } catch (caught) {
      setError(errorMessage(caught, discovery.failure))
    } finally {
      setDiscoveriesInFlight((current) => {
        const next = new Set(current)
        next.delete(key)
        return next
      })
    }
  }
  const discoverGithubRepositories = (source: SourceSettings) =>
    discover('github', source, {
      noun: 'repositories',
      request: listDesktopGithubRepositories,
      apply: (result) =>
        setGithubRepositories((current) => ({
          ...current,
          [source.name]: { items: result.repositories, truncated: result.truncated },
        })),
      truncatedNotice: 'Showing the 1,000 most recently updated repositories.',
      failure: 'GitHub repository discovery failed',
    })
  const toggleGithubRepository = (index: number, source: SourceSettings, fullName: string) => {
    changeSource(index, {
      repositories: toggledMember(source.repositories, fullName),
    })
  }
  const discoverDiscordChannels = (source: SourceSettings) =>
    discover('discord-channels', source, {
      noun: 'channels',
      request: listDesktopDiscordChannels,
      apply: (result) =>
        setDiscordChannels((current) => ({
          ...current,
          [source.name]: { guilds: result.guilds, truncated: result.truncated },
        })),
      truncatedNotice: 'Showing the first 100 servers.',
      failure: 'Discord channel discovery failed',
    })
  const toggleDiscordChannel = (index: number, source: SourceSettings, channelId: string) => {
    changeSource(index, {
      channels: toggledMember(source.channels, channelId),
    })
  }
  const selectAllDiscordTextChannels = (
    index: number,
    source: SourceSettings,
    discovery: {
      guilds: DiscordGuildChannels[]
      truncated: boolean
    }
  ) => {
    const assignedServers = new Set(source.servers)
    const channels = discovery.guilds
      .filter((guild) => assignedServers.size === 0 || assignedServers.has(guild.id))
      .flatMap((guild) =>
        guild.channels
          .filter((channel) => channel.kind === 'text' || channel.kind === 'announcement')
          .map((channel) => channel.id)
      )
    changeSource(index, {
      channels: [...new Set(channels)],
    })
  }
  const discoverDiscordServers = (source: SourceSettings) =>
    discover('discord-servers', source, {
      noun: 'servers',
      request: listDesktopDiscordServers,
      apply: (result) =>
        setDiscordServers((current) => ({
          ...current,
          [source.name]: { guilds: result.guilds, truncated: result.truncated },
        })),
      truncatedNotice: 'Showing the first 100 servers.',
      failure: 'Discord server discovery failed',
    })
  const toggleDiscordServer = (index: number, source: SourceSettings, guildId: string) => {
    changeSource(index, {
      servers: toggledMember(source.servers, guildId),
    })
  }
  const discoverSlackWorkspaces = (source: SourceSettings) =>
    discover('slack', source, {
      noun: 'workspaces',
      request: listDesktopSlackWorkspaces,
      apply: (result) =>
        setSlackWorkspaces((current) => ({
          ...current,
          [source.name]: { teams: result.teams, truncated: result.truncated },
        })),
      truncatedNotice: 'Showing the first 100 teams.',
      failure: 'Slack workspace discovery failed',
    })
  const toggleSlackTeam = (index: number, source: SourceSettings, team: SlackWorkspaceSummary) => {
    // A Slack user token is scoped to exactly one workspace, so assigning a
    // team replaces the previous assignment instead of accumulating.
    const assigned = source.teams.includes(team.id)
    changeSource(index, {
      teams: assigned ? [] : [team.id],
      team_names: assigned ? [] : [team.name],
    })
  }
  const discoverBuzzCommunities = (source: SourceSettings) =>
    discover('buzz', source, {
      noun: 'communities',
      request: listDesktopBuzzCommunities,
      apply: (result) =>
        setBuzzCommunities((current) => ({
          ...current,
          [source.name]: { communities: result.communities, truncated: result.truncated },
        })),
      truncatedNotice: 'Showing the first 100 communities.',
      failure: 'Buzz community discovery failed',
    })
  const toggleBuzzCommunity = (
    index: number,
    source: SourceSettings,
    community: BuzzCommunitySummary
  ) => {
    // Community assignment is per-workspace: the checked community ids land
    // in the source's `communities` field with display names kept
    // index-aligned in `community_names`. This source belongs to exactly one
    // workspace, so the chooser is scoped to the selected workspace.
    const assigned = source.communities.includes(community.id)
    changeSource(index, {
      communities: toggledMember(source.communities, community.id),
      community_names: assigned
        ? source.community_names.filter(
            (_, position) => source.communities[position] !== community.id
          )
        : [...source.community_names, community.name],
    })
  }
  const trialSyncSource = async (source: SourceSettings) => {
    if (!props.canValidate) {
      setError('Save source changes before syncing so the native runtime uses this exact config.')
      return
    }
    if (
      !(await confirm(
        `Run a guarded trial sync for ${source.name}?\n\nThis requires a matching successful validation. It may embed and index at most 25 documents or 5 MiB for up to 5 minutes. It will not delete or reconcile existing records. Committed batches remain indexed if you cancel.`
      ))
    ) {
      return
    }
    setError('')
    try {
      applyJob(await startDesktopSourceTrialSync(source.name))
    } catch (caught) {
      setError(errorMessage(caught, 'Trial sync failed to start'))
    }
  }
  const openSetup = async (source: SourceSettings) => {
    if (!props.canValidate) {
      setError('Save this source before opening its account setup page.')
      return
    }
    setError('')
    try {
      await openDesktopSourceSetup(source.name)
    } catch (caught) {
      setError(errorMessage(caught, 'Account setup page could not be opened'))
    }
  }
  const choosePath = async (
    index: number,
    kind:
      | 'directory'
      | 'oauth-client'
      | 'google-token'
      | 'github-token'
      | 'discord-token'
      | 'slack-token',
    field: 'root' | 'token_path' | 'oauth_client_path'
  ) => {
    setError('')
    try {
      const path = await pickDesktopPath(kind)
      if (path)
        changeSource(index, {
          [field]: path,
        })
    } catch (caught) {
      setError(errorMessage(caught, 'Path selection failed'))
    }
  }
  const cancel = async () => {
    const current = observedJob()
    if (!current || current.status !== 'running' || cancelInFlight.has(current.id)) return
    cancelInFlight.add(current.id)
    const previous = { ...current, acl: [...current.acl] }
    const optimistic = {
      ...current,
      status: 'cancelling' as const,
      summary: `Cancelling source ${current.operation}…`,
    }
    const rollback = applyJob(optimistic)
    setError('')
    try {
      applyJob(await cancelDesktopSourceValidation(current.id))
    } catch (caught) {
      if (typeof rollback === 'function') rollback()
      if (job() === optimistic) {
        setJob(previous)
        if (typeof rollback !== 'function') props.onJob?.(previous)
      }
      setError(errorMessage(caught, 'Source job cancellation failed'))
    } finally {
      cancelInFlight.delete(current.id)
    }
  }
  return (
    <SettingsSection
      bodyLayout="content"
      title="Ingestion sources"
      description="Sources per workspace. Saving never ingests data."
      help="Most sources need only Check connection, then Initial sync. Budget validation runs inside Initial sync; Trial sync is an optional recovery check."
    >
      <div class="p-4">
        <Dialog
          open={sourceTypeOpen()}
          onOpenChange={(open) => {
            if (open) setError('')
            setSourceTypeOpen(open)
          }}
        >
          <div class="source-settings-toolbar">
            <span>
              {props.settings.sources.filter((source) => source.enabled).length} enabled ·{' '}
              {props.settings.sources.length} configured
            </span>
            <DialogTrigger
              as={ActionButton}
              tooltip="Choose a source to add to this workspace"
              variant="secondary"
              type="button"
              disabled={props.settings.sources.length >= 128}
            >
              <Plus size={15} aria-hidden="true" /> Add source
            </DialogTrigger>
          </div>

          <DialogContent size="lg">
            <DialogHeader>
              <DialogTitle>Choose a source type</DialogTitle>
              <DialogDescription>
                {sourceType() === 'filesystem'
                  ? `Choose a file or folder for ${selectedWorkspace()?.name || 'the first workspace'}.`
                  : sourceType() === 'buzz'
                    ? `Add a Buzz connector for ${selectedWorkspace()?.name || 'the first workspace'}, then choose communities.`
                    : `Connect ${SOURCE_KINDS.find((kind) => kind.value === sourceType())?.label || 'this provider'} to ${selectedWorkspace()?.name || 'the first workspace'}.`}{' '}
                Nothing is indexed until you sync.
              </DialogDescription>
            </DialogHeader>
            <RadioGroup
              class="sm:grid-cols-2"
              aria-label="Source type"
              value={sourceType()}
              onChange={(value) => setSourceType(value as SourceKind)}
            >
              <For each={SOURCE_KINDS}>
                {(kind) => (
                  <RadioGroupItem
                    variant="card"
                    value={kind.value}
                    label={kind.label}
                    media={
                      <EntityIcon
                        name={kind.label}
                        icon={<SourceIcon kind={kind.value} />}
                        tone="neutral"
                        monochrome
                        aria-hidden="true"
                      />
                    }
                  />
                )}
              </For>
            </RadioGroup>
            <Show when={sourceTypeOpen() && error()}>
              <Text as="p" role="status">
                {error()}
              </Text>
            </Show>
            <DialogFooter>
              <ActionButton
                tooltip="Cancel this operation and return to the previous view."
                variant="secondary"
                size="sm"
                type="button"
                onClick={() => setSourceTypeOpen(false)}
              >
                Cancel
              </ActionButton>
              {sourceType() === 'filesystem' ? (
                <>
                  <ActionButton
                    tooltip="Choose file"
                    variant="secondary"
                    size="sm"
                    type="button"
                    onClick={() => void addFilesystemSource('source-file')}
                  >
                    <File size={15} aria-hidden="true" />
                    Choose file
                  </ActionButton>
                  <ActionButton
                    tooltip="Choose folder"
                    variant="default"
                    size="sm"
                    type="button"
                    onClick={() => void addFilesystemSource('directory')}
                  >
                    <FolderOpen size={15} aria-hidden="true" /> Choose folder
                  </ActionButton>
                </>
              ) : (
                <ActionButton
                  tooltip={`Connect ${SOURCE_KINDS.find((kind) => kind.value === sourceType())?.label || 'source'} to the selected workspace.`}
                  variant="default"
                  size="sm"
                  type="button"
                  disabled={connectingSource()}
                  onClick={() => void connectProviderSource(sourceType())}
                >
                  {connectingSource() ? <Spinner size="md" label={false} /> : null}
                  {sourceType() === 'buzz' ? 'Add' : 'Connect'}{' '}
                  {SOURCE_KINDS.find((kind) => kind.value === sourceType())?.label || 'source'}
                </ActionButton>
              )}
            </DialogFooter>
          </DialogContent>
        </Dialog>

        <Tabs value={sourceWorkspace()} onChange={setSourceWorkspace}>
          <TabsList
            class="source-workspace-tabs"
            aria-label="Source workspace"
            appearance="underline"
            scrollable
          >
            <For each={props.settings.workspaces}>
              {(workspace) => (
                <TabsTrigger value={workspace.id}>
                  <WorkspaceLogo workspace={workspace} size="small" />
                  <span>{workspace.name}</span>
                  <Badge variant="secondary" size="sm">
                    {sourceCountByWorkspace().get(workspace.id) ?? 0}
                  </Badge>
                </TabsTrigger>
              )}
            </For>
            {unassignedSourceCount() > 0 && (
              <TabsTrigger value={UNASSIGNED_WORKSPACE}>
                <AlertTriangle size={15} aria-hidden="true" />
                <span>Needs assignment</span>
                <Badge variant="secondary" size="sm">
                  {unassignedSourceCount()}
                </Badge>
              </TabsTrigger>
            )}
          </TabsList>

          <TabsContent value={sourceWorkspace()}>
            <Text as="p" variant="micro" tone="muted" class="mt-2">
              {selectedWorkspace()
                ? `Showing sources assigned to ${selectedWorkspace()!.name}.`
                : 'Assign these sources to a workspace before syncing.'}
            </Text>

            {activeJob() && (
              <div class="mb-3.5">
                <Text as="p" role="status">
                  {activeJob()!.source} is locked while its operation runs.
                </Text>
              </div>
            )}

            <div class="source-settings-list">
              {props.settings.sources.length === 0 && (
                <EmptyState
                  headingLevel={3}
                  title="No sources configured"
                  detail="Add a source, then check its connection."
                />
              )}
              {props.settings.sources.length > 0 && visibleSources().length === 0 && (
                <EmptyState
                  headingLevel={3}
                  title={
                    sourceWorkspace() === UNASSIGNED_WORKSPACE
                      ? 'No sources need assignment'
                      : `No sources in ${selectedWorkspace()?.name || 'this workspace'}`
                  }
                  detail={
                    sourceWorkspace() === UNASSIGNED_WORKSPACE
                      ? 'All configured sources are assigned to a workspace.'
                      : 'Add one, or switch workspaces in the sidebar.'
                  }
                />
              )}
              <For keyed={false} each={props.settings.sources}>
                {(source, index) => {
                  const secret = () =>
                    source().token_env
                      ? props.settings.secrets.find((item) => item.name === source().token_env)
                      : undefined
                  const runningThis = () => activeJob()?.source === source().name
                  const sourceLocked = () => runningThis() || removing()
                  const secretDisabledReason = () =>
                    !source().editable
                      ? 'This source is managed by policy'
                      : !source().token_env
                        ? 'Set a token environment variable first'
                        : 'Locked while this source is syncing'
                  const sourceLabel = () =>
                    SOURCE_KINDS.find((kind) => kind.value === source().kind)?.label ||
                    'External connector'
                  const workspaceAssigned = () =>
                    props.settings.workspaces.some((workspace) => workspace.id === source().project)
                  return (
                    <Show
                      when={
                        sourceWorkspace() === UNASSIGNED_WORKSPACE
                          ? !workspaceIds().has(source().project)
                          : source().project === sourceWorkspace()
                      }
                    >
                      <Card size="sm">
                        <CardHeader>
                          <div class="flex flex-wrap items-center justify-between gap-3.5">
                            <div class="flex min-w-0 items-center gap-2.5">
                              <EntityIcon
                                name={`${sourceLabel()} connector`}
                                icon={<SourceIcon kind={source().kind} />}
                                tone="neutral"
                                monochrome
                              />
                              <div class="flex min-w-0 flex-col gap-1">
                                <CardTitle>
                                  <span class="block truncate">
                                    {sourceDisplayName(
                                      source().kind,
                                      source().name || 'New source'
                                    )}
                                  </span>
                                </CardTitle>
                                <CardDescription>
                                  <span class="block truncate" title={sourceSubtitle(source())}>
                                    {sourceSubtitle(source())}
                                  </span>
                                </CardDescription>
                                <Show when={accessState(source())}>
                                  {(state) => (
                                    <Text variant="micro">
                                      <span class={ACCESS_TONE_CLASS[state().tone]}>
                                        {state().text}
                                      </span>
                                    </Text>
                                  )}
                                </Show>
                                <Show
                                  when={
                                    summaryFor(source())?.validation?.secret_paths_skipped != null
                                  }
                                >
                                  <Text variant="micro" tone="muted">
                                    Credential paths skipped:{' '}
                                    {summaryFor(source())?.validation?.secret_paths_skipped}
                                  </Text>
                                </Show>
                              </div>
                            </div>
                            {!workspaceAssigned() && (
                              <div class="inline-flex max-w-full min-w-37.5 flex-wrap items-center gap-1.5">
                                <Label for={`source-workspace-${index}`}>Assign workspace</Label>
                                <NativeSelect
                                  id={`source-workspace-${index}`}
                                  class="max-w-60"
                                  aria-label={`Workspace for ${source().name}`}
                                  value={source().project ?? ''}
                                  disabled={sourceLocked()}
                                  onChange={(event) =>
                                    changeSource(index, {
                                      project: event.target.value,
                                    })
                                  }
                                  options={[
                                    ...(source().project
                                      ? [
                                          {
                                            value: source().project,
                                            label: 'Unassigned: ' + source().project,
                                          },
                                        ]
                                      : [
                                          {
                                            value: '',
                                            label: 'Choose a workspace',
                                            disabled: true,
                                          },
                                        ]),
                                    ...props.settings.workspaces.map((workspace) => ({
                                      value: workspace.id,
                                      label: workspace.name,
                                    })),
                                  ]}
                                />
                              </div>
                            )}
                            <div class="flex min-w-0 flex-wrap items-center justify-end gap-2">
                              <div class="inline-flex items-center gap-2">
                                <Text variant="micro" tone="muted">
                                  {source().enabled ? 'Enabled' : 'Disabled'}
                                </Text>
                                <Switch
                                  aria-label={`Enable ${source().name}`}
                                  checked={source().enabled}
                                  disabled={
                                    sourceLocked() || (!workspaceAssigned() && !source().enabled)
                                  }
                                  title={
                                    !workspaceAssigned()
                                      ? 'Assign this source to a workspace before enabling it'
                                      : undefined
                                  }
                                  onChange={(checked: boolean) =>
                                    changeSource(index, {
                                      enabled: checked,
                                    })
                                  }
                                />
                              </div>
                              {hasBrowserSetup(source().kind) && (
                                <ActionButton
                                  variant="ghost"
                                  size="icon-sm"
                                  type="button"
                                  aria-label={setupActionLabel(source().kind)}
                                  disabled={actionsBlocked()}
                                  tooltip={actionsReason() ?? setupActionLabel(source().kind)}
                                  onClick={() => void openSetup(source())}
                                >
                                  <ExternalLink size={14} aria-hidden="true" />
                                </ActionButton>
                              )}
                              {(isGoogleSource(source().kind) ||
                                source().kind === 'github' ||
                                source().kind === 'discord' ||
                                source().kind === 'slack') &&
                                canAuthorizeSource(source()) && (
                                  <ActionButton
                                    variant="ghost"
                                    size="icon-sm"
                                    type="button"
                                    aria-label="Authorize"
                                    disabled={actionsBlocked()}
                                    tooltip={actionsReason() ?? 'Authorize'}
                                    onClick={() => void authorizeSource(source())}
                                  >
                                    <KeyRound size={14} aria-hidden="true" />
                                  </ActionButton>
                                )}
                              {workspaceAssigned() && (
                                <ActionButton
                                  variant="ghost"
                                  size="icon-sm"
                                  type="button"
                                  aria-label="Test connection"
                                  disabled={actionsBlocked()}
                                  tooltip={actionsReason() ?? 'Test connection'}
                                  onClick={() => void checkSourceConnection(source())}
                                >
                                  <ShieldCheck size={14} aria-hidden="true" />
                                </ActionButton>
                              )}
                              {source().enabled && workspaceAssigned() && (
                                <ActionButton
                                  variant="ghost"
                                  size="icon-sm"
                                  type="button"
                                  aria-label="Initial sync"
                                  disabled={actionsBlocked()}
                                  tooltip={actionsReason() ?? 'Initial sync'}
                                  onClick={() => openInitialSync(source())}
                                >
                                  <Zap size={14} aria-hidden="true" />
                                </ActionButton>
                              )}
                              <ActionButton
                                variant="destructive"
                                size="icon-sm"
                                type="button"
                                aria-label={`Remove ${source().name}`}
                                tooltip={`Remove ${source().name}`}
                                disabled={sourceLocked()}
                                onClick={() => {
                                  const remove = () => {
                                    if (initialSync()?.source === source().name)
                                      setInitialSync(null)
                                    props.update((current) => ({
                                      ...current,
                                      sources: current.sources.filter(
                                        (_, position) => position !== index
                                      ),
                                    }))
                                  }
                                  applyConfirmed(
                                    confirm(
                                      `Remove ${source().name} from configuration? Existing indexed data is not deleted.`,
                                      { destructive: true }
                                    ),
                                    remove
                                  )
                                }}
                              >
                                <Trash2 size={14} aria-hidden="true" />
                              </ActionButton>
                              <ActionButton
                                variant="destructive"
                                size="sm"
                                type="button"
                                tooltip="Remove this saved source and permanently delete its indexed evidence"
                                disabled={!props.canValidate || actionsBlocked()}
                                onClick={() => void purgeSource(source())}
                              >
                                Remove and purge
                              </ActionButton>
                            </div>
                          </div>
                        </CardHeader>
                        <CardContent>
                          <Show when={!source().editable || !workspaceAssigned()}>
                            <div class="flex flex-col gap-3">
                              {!source().editable && (
                                <Text as="p" role="note">
                                  This external command is managed in the TOML file. Desktop can
                                  retain, disable, or remove it, but cannot edit or create shell
                                  commands.
                                </Text>
                              )}

                              {!workspaceAssigned() && (
                                <Text as="p" role="note">
                                  This source uses the legacy{' '}
                                  <code>{source().project || 'unassigned'}</code> scope. Assign it
                                  to a workspace above before enabling, validating, or syncing it.
                                </Text>
                              )}
                            </div>
                          </Show>

                          <Accordion collapsible>
                            <AccordionItem value={`source-${index}`}>
                              <AccordionTrigger>
                                <span class="source-advanced-label">
                                  <span>Advanced source settings</span>
                                  <Text as="small" variant="micro" tone="muted">
                                    Workspace, credentials, filters, and safety limits
                                  </Text>
                                </span>
                              </AccordionTrigger>
                              <AccordionContent onKeyDown={keepNavigationKeysInFields}>
                                <FieldGroup columns={2}>
                                  <FormField label="Source name" hint="stable lowercase identifier">
                                    <Input
                                      value={source().name}
                                      disabled={sourceLocked() || !source().editable}
                                      required
                                      maxlength={64}
                                      pattern="[a-z0-9][a-z0-9_\-]*"
                                      onInput={(event) =>
                                        changeSource(index, {
                                          name: event.target.value,
                                        })
                                      }
                                    />
                                  </FormField>
                                  <FormField label="Connector">
                                    <NativeSelect
                                      class="w-full"
                                      value={source().kind}
                                      disabled={sourceLocked() || !source().editable}
                                      onChange={(event) => {
                                        const kind = event.target.value as SourceKind
                                        changeSource(index, {
                                          kind,
                                          token_env: defaultTokenEnv(kind),
                                          ...(kind === 'apple-notes'
                                            ? {}
                                            : {
                                                folders: [],
                                                exclude_folders: [],
                                              }),
                                          ...(kind === 'buzz'
                                            ? {}
                                            : { communities: [], community_names: [] }),
                                          ...(kind === 'website'
                                            ? {}
                                            : { urls: [], allowed_domains: [] }),
                                        })
                                      }}
                                      options={[
                                        ...(source().kind === 'external'
                                          ? [{ value: 'external', label: 'External command' }]
                                          : []),
                                        // Kinds the catalog connects, not this menu.
                                        ...(['website', 'gitlab', 'gitlab-activity'].includes(
                                          source().kind
                                        )
                                          ? [
                                              {
                                                value: source().kind,
                                                label: sourceDisplayName(source().kind, ''),
                                              },
                                            ]
                                          : []),
                                        ...SOURCE_KINDS.map((kind) => ({
                                          value: kind.value,
                                          label: kind.label,
                                        })),
                                      ]}
                                    />
                                  </FormField>
                                  {source().kind === 'apple-notes' && (
                                    <>
                                      <FormField
                                        label="Include Apple Notes folders"
                                        hint="one folder per line; empty includes all. macOS asks for Automation access."
                                        class="col-span-full"
                                      >
                                        <ListTextarea
                                          aria-label="Include Apple Notes folders"
                                          rows={3}
                                          separator={'\n'}
                                          parse={splitLines}
                                          values={source().folders ?? []}
                                          disabled={sourceLocked() || !source().editable}
                                          onValues={(folders) => changeSource(index, { folders })}
                                        />
                                      </FormField>
                                      <FormField
                                        label="Exclude Apple Notes folders"
                                        hint="one folder per line; exclusions win"
                                        class="col-span-full"
                                      >
                                        <ListTextarea
                                          aria-label="Exclude Apple Notes folders"
                                          rows={3}
                                          separator={'\n'}
                                          parse={splitLines}
                                          values={source().exclude_folders ?? []}
                                          disabled={sourceLocked() || !source().editable}
                                          onValues={(exclude_folders) =>
                                            changeSource(index, { exclude_folders })
                                          }
                                        />
                                      </FormField>
                                    </>
                                  )}
                                  {(source().kind === 'filesystem' || source().kind === 'buzz') && (
                                    <FormField
                                      label={
                                        source().kind === 'buzz'
                                          ? 'Buzz data directory'
                                          : 'Root directory'
                                      }
                                      hint="absolute, non-root path"
                                      class="col-span-full"
                                    >
                                      <PathInput
                                        value={source().root || ''}
                                        disabled={sourceLocked() || !source().editable}
                                        required={source().enabled}
                                        placeholder="/Users/you/Documents"
                                        onValue={(value) =>
                                          changeSource(index, { root: value || null })
                                        }
                                        chooseLabel="Choose source directory"
                                        onChoose={() => void choosePath(index, 'directory', 'root')}
                                      />
                                    </FormField>
                                  )}
                                  {source().kind === 'buzz' && (
                                    <FormField
                                      label="Community chooser"
                                      hint="communities this workspace may index; open Buzz once first"
                                      group
                                      class="col-span-full"
                                    >
                                      <div class="grid gap-4">
                                        <DiscoverButton
                                          tooltip="Discover communities"
                                          busy={discovering('buzz', source().name)}
                                          disabled={!props.canValidate || sourceLocked()}
                                          onDiscover={() => void discoverBuzzCommunities(source())}
                                        />
                                        {buzzCommunities()[source().name] && (
                                          <div class="grid gap-2">
                                            {buzzCommunities()[source().name].communities.length ===
                                            0 ? (
                                              <small>
                                                No communities recorded in the identity file.
                                              </small>
                                            ) : (
                                              <For
                                                each={buzzCommunities()[source().name].communities}
                                              >
                                                {(community) => (
                                                  <Label>
                                                    <Checkbox
                                                      aria-label={`Include ${community.name}`}
                                                      checked={source().communities.includes(
                                                        community.id
                                                      )}
                                                      disabled={
                                                        sourceLocked() || !source().editable
                                                      }
                                                      onChange={() =>
                                                        toggleBuzzCommunity(
                                                          index,
                                                          source(),
                                                          community
                                                        )
                                                      }
                                                    />
                                                    <span>{community.name}</span>
                                                  </Label>
                                                )}
                                              </For>
                                            )}
                                            {buzzCommunities()[source().name].truncated && (
                                              <small>
                                                Buzz returned more than 100 communities; only the
                                                first 100 are shown.
                                              </small>
                                            )}
                                          </div>
                                        )}
                                      </div>
                                    </FormField>
                                  )}
                                  <FormField
                                    label="Source label"
                                    hint="identifier stored on indexed documents"
                                  >
                                    <Input
                                      aria-label="Source label"
                                      value={source().source || ''}
                                      disabled={sourceLocked() || !source().editable}
                                      maxlength={128}
                                      placeholder={source().name}
                                      onInput={(event) =>
                                        changeSource(index, {
                                          source: event.target.value || null,
                                        })
                                      }
                                    />
                                  </FormField>
                                  {source().kind === 'filesystem' && (
                                    <FormField
                                      label="Excluded paths"
                                      hint="comma or line separated, relative paths"
                                    >
                                      <ListInput
                                        values={source().exclude}
                                        disabled={sourceLocked() || !source().editable}
                                        onValues={(exclude) => changeSource(index, { exclude })}
                                      />
                                    </FormField>
                                  )}
                                  {isGoogleSource(source().kind) && (
                                    <>
                                      <FormField
                                        label="Google OAuth token file"
                                        hint="created by Cortana; optional with a token path variable"
                                        class="col-span-full"
                                      >
                                        <PathInput
                                          value={source().token_path || ''}
                                          disabled={sourceLocked() || !source().editable}
                                          required={source().enabled && !source().token_env}
                                          placeholder="/Users/you/.config/cortana/google-token.json"
                                          onValue={(value) =>
                                            changeSource(index, { token_path: value || null })
                                          }
                                          chooseLabel="Choose Google token destination"
                                          onChoose={() =>
                                            void choosePath(index, 'google-token', 'token_path')
                                          }
                                        />
                                      </FormField>
                                      <FormField
                                        label="Google Desktop OAuth client JSON"
                                        hint="downloaded from Google Cloud Console; required to authorize"
                                        class="col-span-full"
                                      >
                                        <PathInput
                                          value={source().oauth_client_path || ''}
                                          disabled={sourceLocked() || !source().editable}
                                          placeholder="/Users/you/Downloads/google-oauth-client.json"
                                          onValue={(value) =>
                                            changeSource(index, {
                                              oauth_client_path: value || null,
                                            })
                                          }
                                          chooseLabel="Choose Google OAuth client JSON"
                                          onChoose={() =>
                                            void choosePath(
                                              index,
                                              'oauth-client',
                                              'oauth_client_path'
                                            )
                                          }
                                        />
                                      </FormField>
                                      <FormField
                                        label="Google token path environment variable"
                                        hint="optional; an absolute token JSON path"
                                      >
                                        <Input
                                          value={source().token_env || ''}
                                          disabled={sourceLocked() || !source().editable}
                                          pattern="[A-Z_][A-Z0-9_]*"
                                          placeholder="CORTANA_GOOGLE_TOKEN_PATH"
                                          onInput={(event) =>
                                            changeSource(index, {
                                              token_env: event.target.value || null,
                                            })
                                          }
                                        />
                                      </FormField>
                                      <FormField
                                        label="Google token path value"
                                        hint="write-only path; leave blank to keep the existing value"
                                      >
                                        <SecretInputGroup
                                          value={
                                            source().token_env
                                              ? props.secretValues[source().token_env!] || ''
                                              : ''
                                          }
                                          disabled={
                                            sourceLocked() ||
                                            !source().editable ||
                                            !source().token_env
                                          }
                                          clearLabel="Clear Google token path"
                                          disabledReason={secretDisabledReason()}
                                          onChange={(event) => {
                                            if (source().token_env) {
                                              props.onSecret({
                                                ...props.secretValues,
                                                [source().token_env!]: event.currentTarget.value,
                                              })
                                            }
                                          }}
                                          onClear={
                                            source().token_env &&
                                            secret()?.configured &&
                                            !props.clearedSecrets.has(secret()!.name)
                                              ? () =>
                                                  applyConfirmed(
                                                    confirm(
                                                      `Clear the stored Google token path for ${source().name}? The change remains a draft until you save settings.`,
                                                      { destructive: true }
                                                    ),
                                                    () => props.onClearSecret(source().token_env!)
                                                  )
                                              : undefined
                                          }
                                        />
                                      </FormField>
                                      <FormField
                                        label="Google query"
                                        hint="optional provider-native filter"
                                        class="col-span-full"
                                      >
                                        <Input
                                          value={source().query || ''}
                                          disabled={sourceLocked() || !source().editable}
                                          maxlength={2048}
                                          placeholder={
                                            source().kind === 'gmail' ? 'newer_than:1y' : ''
                                          }
                                          onInput={(event) =>
                                            changeSource(index, {
                                              query: event.target.value || null,
                                            })
                                          }
                                        />
                                      </FormField>
                                    </>
                                  )}
                                  {source().kind === 'github' && (
                                    <>
                                      <FormField
                                        label="Repository chooser"
                                        hint="select the repositories Cortana may index"
                                        group
                                        class="col-span-full"
                                      >
                                        <div class="grid gap-4">
                                          <DiscoverButton
                                            tooltip="Discover repositories"
                                            busy={discovering('github', source().name)}
                                            disabled={!props.canValidate || sourceLocked()}
                                            onDiscover={() =>
                                              void discoverGithubRepositories(source())
                                            }
                                          />
                                          {githubRepositories()[source().name] && (
                                            <div class="grid gap-2">
                                              {githubRepositories()[source().name].items.length ===
                                              0 ? (
                                                <small>No accessible repositories returned.</small>
                                              ) : (
                                                <For
                                                  each={githubRepositories()[source().name].items}
                                                >
                                                  {(repository) => (
                                                    <Label>
                                                      <Checkbox
                                                        aria-label={`Include ${repository.full_name}`}
                                                        checked={source().repositories.includes(
                                                          repository.full_name
                                                        )}
                                                        disabled={
                                                          sourceLocked() || !source().editable
                                                        }
                                                        onChange={() =>
                                                          toggleGithubRepository(
                                                            index,
                                                            source(),
                                                            repository.full_name
                                                          )
                                                        }
                                                      />
                                                      <span>
                                                        {repository.full_name}
                                                        {repository.private ? ' · private' : ''}
                                                      </span>
                                                    </Label>
                                                  )}
                                                </For>
                                              )}
                                            </div>
                                          )}
                                        </div>
                                      </FormField>
                                      <FormField
                                        label="GitHub OAuth token file"
                                        hint="created by Cortana; blank uses an environment token"
                                        class="col-span-full"
                                      >
                                        <PathInput
                                          value={source().token_path || ''}
                                          disabled={sourceLocked() || !source().editable}
                                          required={source().enabled && !source().token_env}
                                          placeholder="/Users/you/.config/cortana/github-token.json"
                                          onValue={(value) =>
                                            changeSource(index, { token_path: value || null })
                                          }
                                          chooseLabel="Choose GitHub token destination"
                                          onChoose={() =>
                                            void choosePath(index, 'github-token', 'token_path')
                                          }
                                        />
                                      </FormField>
                                    </>
                                  )}
                                  {(source().kind === 'github' ||
                                    source().kind === 'slack' ||
                                    source().kind === 'discord') && (
                                    <>
                                      {source().kind === 'discord' && (
                                        <FormField
                                          label="Server chooser"
                                          hint="servers this workspace may index; approve in Discord first"
                                          group
                                          class="col-span-full"
                                        >
                                          <div class="grid gap-4">
                                            <DiscoverButton
                                              tooltip="Discover servers"
                                              busy={discovering('discord-servers', source().name)}
                                              disabled={!props.canValidate || sourceLocked()}
                                              onDiscover={() =>
                                                void discoverDiscordServers(source())
                                              }
                                            />
                                            {discordServers()[source().name] && (
                                              <div class="grid gap-2">
                                                {discordServers()[source().name].guilds.length ===
                                                0 ? (
                                                  <small>No accessible servers returned.</small>
                                                ) : (
                                                  <For
                                                    each={discordServers()[source().name].guilds}
                                                  >
                                                    {(guild) => (
                                                      <Label>
                                                        <Checkbox
                                                          aria-label={`Include ${guild.name}`}
                                                          checked={source().servers.includes(
                                                            guild.id
                                                          )}
                                                          disabled={
                                                            sourceLocked() || !source().editable
                                                          }
                                                          onChange={() =>
                                                            toggleDiscordServer(
                                                              index,
                                                              source(),
                                                              guild.id
                                                            )
                                                          }
                                                        />
                                                        <span>{guild.name}</span>
                                                      </Label>
                                                    )}
                                                  </For>
                                                )}
                                                {discordServers()[source().name].truncated && (
                                                  <small>
                                                    Discord returned more than 100 servers; only the
                                                    first 100 are shown.
                                                  </small>
                                                )}
                                              </div>
                                            )}
                                          </div>
                                        </FormField>
                                      )}
                                      {source().kind === 'discord' && (
                                        <FormField
                                          label="Channel chooser"
                                          hint="channels Cortana may index; needs Discord Desktop running"
                                          group
                                          class="col-span-full"
                                        >
                                          <div class="grid gap-4">
                                            <DiscoverButton
                                              tooltip="Discover channels"
                                              busy={discovering('discord-channels', source().name)}
                                              disabled={!props.canValidate || sourceLocked()}
                                              onDiscover={() =>
                                                void discoverDiscordChannels(source())
                                              }
                                            />
                                            {discordChannels()[source().name] && (
                                              <div class="grid gap-2">
                                                <ActionButton
                                                  tooltip="Select all Discord text channels"
                                                  class="justify-self-start"
                                                  variant="secondary"
                                                  size="sm"
                                                  type="button"
                                                  aria-label="Select all Discord text channels"
                                                  disabled={sourceLocked() || !source().editable}
                                                  onClick={() =>
                                                    selectAllDiscordTextChannels(
                                                      index,
                                                      source(),
                                                      discordChannels()[source().name]
                                                    )
                                                  }
                                                >
                                                  Select all text channels
                                                </ActionButton>
                                                <small>
                                                  Selects text and announcement channels in assigned
                                                  servers; voice, forum, stage, and category
                                                  channels are excluded.
                                                </small>
                                                {discordChannels()[source().name].guilds.length ===
                                                0 ? (
                                                  <small>No accessible servers returned.</small>
                                                ) : (
                                                  <For
                                                    each={discordChannels()[source().name].guilds}
                                                  >
                                                    {(guild) => {
                                                      const assigned = () =>
                                                        source().servers.length === 0 ||
                                                        source().servers.includes(guild.id)
                                                      return (
                                                        <div
                                                          class={cn(
                                                            'discord-guild',
                                                            !assigned() &&
                                                              'discord-guild-unassigned'
                                                          )}
                                                        >
                                                          <strong>{guild.name}</strong>
                                                          {!assigned() && (
                                                            <small>
                                                              {' '}
                                                              · not assigned to this workspace
                                                            </small>
                                                          )}
                                                          {guild.truncated && (
                                                            <small> · first 100 channels</small>
                                                          )}
                                                          {guild.channels.length === 0 ? (
                                                            <small>No channels returned.</small>
                                                          ) : (
                                                            <div class="flex flex-col gap-1">
                                                              <For each={guild.channels}>
                                                                {(channel) => (
                                                                  <Label
                                                                    title={
                                                                      assigned()
                                                                        ? undefined
                                                                        : 'Assign this server in the server chooser before selecting its channels'
                                                                    }
                                                                  >
                                                                    <Checkbox
                                                                      aria-label={`${channel.name} · ${channel.kind}`}
                                                                      checked={source().channels.includes(
                                                                        channel.id
                                                                      )}
                                                                      disabled={
                                                                        sourceLocked() ||
                                                                        !source().editable
                                                                      }
                                                                      onChange={() =>
                                                                        toggleDiscordChannel(
                                                                          index,
                                                                          source(),
                                                                          channel.id
                                                                        )
                                                                      }
                                                                    />
                                                                    <span>
                                                                      {channel.name} ·{' '}
                                                                      {channel.kind}
                                                                    </span>
                                                                  </Label>
                                                                )}
                                                              </For>
                                                            </div>
                                                          )}
                                                        </div>
                                                      )
                                                    }}
                                                  </For>
                                                )}
                                                {discordChannels()[source().name].truncated && (
                                                  <small>
                                                    Discord returned more than 100 servers; only the
                                                    first 100 are shown.
                                                  </small>
                                                )}
                                              </div>
                                            )}
                                          </div>
                                        </FormField>
                                      )}
                                      <FormField
                                        label={
                                          source().kind === 'github'
                                            ? 'Repositories'
                                            : 'Channel IDs'
                                        }
                                        hint={
                                          source().kind === 'github'
                                            ? 'one owner/repository per line; only these are indexed'
                                            : 'comma or line separated'
                                        }
                                        class="col-span-full"
                                      >
                                        <ListTextarea
                                          separator={source().kind === 'github' ? '\n' : ', '}
                                          values={
                                            source().kind === 'github'
                                              ? source().repositories
                                              : source().channels
                                          }
                                          disabled={sourceLocked() || !source().editable}
                                          required={source().enabled}
                                          rows={source().kind === 'github' ? 3 : 1}
                                          placeholder={
                                            source().kind === 'github'
                                              ? 'owner/repository'
                                              : 'Channel IDs'
                                          }
                                          aria-label={
                                            source().kind === 'github'
                                              ? 'GitHub repositories'
                                              : 'Channel IDs'
                                          }
                                          onValues={(values) =>
                                            changeSource(
                                              index,
                                              source().kind === 'github'
                                                ? { repositories: values }
                                                : { channels: values }
                                            )
                                          }
                                        />
                                      </FormField>
                                      {source().kind !== 'discord' && (
                                        <FormField
                                          label="Token variable"
                                          hint={
                                            secret()?.configured &&
                                            !props.clearedSecrets.has(secret()!.name)
                                              ? `Configured via ${secret()!.source}`
                                              : 'stored in Cortana owner-only secret file'
                                          }
                                        >
                                          <Input
                                            value={source().token_env || ''}
                                            disabled={sourceLocked() || !source().editable}
                                            required={
                                              source().enabled &&
                                              source().kind !== 'github' &&
                                              !source().token_path
                                            }
                                            pattern="[A-Z_][A-Z0-9_]*"
                                            onInput={(event) =>
                                              changeSource(index, {
                                                token_env: event.target.value || null,
                                              })
                                            }
                                          />
                                        </FormField>
                                      )}
                                      {source().kind !== 'discord' && (
                                        <FormField
                                          label="New token"
                                          hint="write-only; leave blank to keep existing"
                                        >
                                          <SecretInputGroup
                                            value={
                                              source().token_env
                                                ? props.secretValues[source().token_env!] || ''
                                                : ''
                                            }
                                            disabled={
                                              sourceLocked() ||
                                              !source().editable ||
                                              !source().token_env
                                            }
                                            clearLabel="Clear stored token"
                                            disabledReason={secretDisabledReason()}
                                            onChange={(event) => {
                                              if (source().token_env) {
                                                props.onSecret({
                                                  ...props.secretValues,
                                                  [source().token_env!]: event.currentTarget.value,
                                                })
                                              }
                                            }}
                                            onClear={
                                              source().token_env &&
                                              secret()?.configured &&
                                              !props.clearedSecrets.has(secret()!.name)
                                                ? () =>
                                                    applyConfirmed(
                                                      confirm(
                                                        `Clear the stored token for ${source().name}? The change remains a draft until you save settings.`,
                                                        { destructive: true }
                                                      ),
                                                      () => props.onClearSecret(source().token_env!)
                                                    )
                                                : undefined
                                            }
                                          />
                                        </FormField>
                                      )}
                                      {source().kind === 'discord' && (
                                        <>
                                          <FormField
                                            label="Discord RPC token file"
                                            hint="created through Discord Desktop"
                                            class="col-span-full"
                                          >
                                            <PathInput
                                              value={source().token_path || ''}
                                              disabled={sourceLocked() || !source().editable}
                                              placeholder="/Users/you/.config/cortana/discord-rpc-token.json"
                                              onValue={(value) =>
                                                changeSource(index, { token_path: value || null })
                                              }
                                              chooseLabel="Choose Discord RPC token destination"
                                              onChoose={() =>
                                                void choosePath(
                                                  index,
                                                  'discord-token',
                                                  'token_path'
                                                )
                                              }
                                            />
                                          </FormField>
                                          <FormField
                                            label="Discord RPC client JSON"
                                            hint="client_id and optional client_secret"
                                            class="col-span-full"
                                          >
                                            <PathInput
                                              value={source().oauth_client_path || ''}
                                              disabled={sourceLocked() || !source().editable}
                                              placeholder="/Users/you/.config/cortana/discord-rpc-client.json"
                                              onValue={(value) =>
                                                changeSource(index, {
                                                  oauth_client_path: value || null,
                                                })
                                              }
                                              chooseLabel="Choose Discord RPC client JSON"
                                              onChoose={() =>
                                                void choosePath(
                                                  index,
                                                  'oauth-client',
                                                  'oauth_client_path'
                                                )
                                              }
                                            />
                                          </FormField>
                                        </>
                                      )}
                                      {source().kind === 'slack' && (
                                        <>
                                          <FormField
                                            label="Workspace chooser"
                                            hint="one Slack workspace per source; authorize first"
                                            group
                                            class="col-span-full"
                                          >
                                            <div class="grid gap-4">
                                              <DiscoverButton
                                                tooltip="Discover workspaces"
                                                busy={discovering('slack', source().name)}
                                                disabled={!props.canValidate || sourceLocked()}
                                                onDiscover={() =>
                                                  void discoverSlackWorkspaces(source())
                                                }
                                              />
                                              {slackWorkspaces()[source().name] && (
                                                <div class="grid gap-2">
                                                  {slackWorkspaces()[source().name].teams.length ===
                                                  0 ? (
                                                    <small>
                                                      No accessible workspaces returned.
                                                    </small>
                                                  ) : (
                                                    <For
                                                      each={slackWorkspaces()[source().name].teams}
                                                    >
                                                      {(team) => (
                                                        <Label>
                                                          <Checkbox
                                                            aria-label={`Include ${team.name}`}
                                                            checked={source().teams.includes(
                                                              team.id
                                                            )}
                                                            disabled={
                                                              sourceLocked() || !source().editable
                                                            }
                                                            onChange={() =>
                                                              toggleSlackTeam(index, source(), team)
                                                            }
                                                          />
                                                          <span>{team.name}</span>
                                                        </Label>
                                                      )}
                                                    </For>
                                                  )}
                                                  {slackWorkspaces()[source().name].truncated && (
                                                    <small>
                                                      Slack returned more than 100 teams; only the
                                                      first 100 are shown.
                                                    </small>
                                                  )}
                                                </div>
                                              )}
                                            </div>
                                          </FormField>
                                          <FormField
                                            label="Slack OAuth token file"
                                            hint="created by Cortana; only lists the workspace. SLACK_BOT_TOKEN syncs messages."
                                            class="col-span-full"
                                          >
                                            <PathInput
                                              value={source().token_path || ''}
                                              disabled={sourceLocked() || !source().editable}
                                              placeholder="/Users/you/.config/cortana/slack-user-token.json"
                                              onValue={(value) =>
                                                changeSource(index, { token_path: value || null })
                                              }
                                              chooseLabel="Choose Slack OAuth token destination"
                                              onChoose={() =>
                                                void choosePath(index, 'slack-token', 'token_path')
                                              }
                                            />
                                          </FormField>
                                          <FormField
                                            label="Slack OAuth client JSON"
                                            hint="JSON containing the OAuth app client_id; required for browser authorization. Register the loopback redirect URI http://127.0.0.1:47521/callback in the Slack app first"
                                            class="col-span-full"
                                          >
                                            <PathInput
                                              value={source().oauth_client_path || ''}
                                              disabled={sourceLocked() || !source().editable}
                                              placeholder="/Users/you/.config/cortana/slack-oauth-client.json"
                                              onValue={(value) =>
                                                changeSource(index, {
                                                  oauth_client_path: value || null,
                                                })
                                              }
                                              chooseLabel="Choose Slack OAuth client JSON"
                                              onChoose={() =>
                                                void choosePath(
                                                  index,
                                                  'oauth-client',
                                                  'oauth_client_path'
                                                )
                                              }
                                            />
                                          </FormField>
                                        </>
                                      )}
                                    </>
                                  )}
                                  {source().editable && (
                                    <>
                                      <NumberField
                                        optional
                                        label="Document limit"
                                        hint="blank uses global budget"
                                        disabled={sourceLocked()}
                                        min={1}
                                        max={1000000}
                                        value={source().max_documents}
                                        onChange={(max_documents) =>
                                          changeSource(index, { max_documents })
                                        }
                                      />
                                      <NumberField
                                        optional
                                        label="Content limit (bytes)"
                                        hint="blank uses global budget"
                                        disabled={sourceLocked()}
                                        min={1024}
                                        max={1099511627776}
                                        value={source().max_bytes}
                                        onChange={(max_bytes) => changeSource(index, { max_bytes })}
                                      />
                                      <NumberField
                                        optional
                                        label="Content limit (characters)"
                                        hint="blank uses connector defaults"
                                        disabled={sourceLocked()}
                                        min={1}
                                        max={10000000}
                                        value={source().max_content_chars}
                                        onChange={(max_content_chars) =>
                                          changeSource(index, { max_content_chars })
                                        }
                                      />
                                      <NumberField
                                        optional
                                        label="Duration limit (seconds)"
                                        hint="blank uses the global budget"
                                        disabled={sourceLocked()}
                                        min={1}
                                        max={86400}
                                        value={source().max_duration_seconds}
                                        onChange={(max_duration_seconds) =>
                                          changeSource(index, { max_duration_seconds })
                                        }
                                      />
                                      <FormField
                                        label="Document labels"
                                        hint="comma or line separated"
                                        class="col-span-full"
                                      >
                                        <ListInput
                                          disabled={sourceLocked()}
                                          values={source().labels}
                                          onValues={(labels) => changeSource(index, { labels })}
                                        />
                                      </FormField>
                                      <FormField
                                        label="Document ACL labels"
                                        hint="comma or line separated; leave blank only for public data"
                                        class="col-span-full"
                                      >
                                        <ListInput
                                          disabled={sourceLocked()}
                                          values={source().acl}
                                          onValues={(acl) => changeSource(index, { acl })}
                                        />
                                      </FormField>
                                    </>
                                  )}
                                </FieldGroup>
                              </AccordionContent>
                            </AccordionItem>
                          </Accordion>
                          {observedJob()?.source === source().name && (
                            <div class={`source-validation-job ${observedJob()!.status}`}>
                              <div>
                                <StatusGlyph {...jobGlyphState(observedJob()!.status)} />
                                <span class="source-validation-job-text">
                                  <strong>
                                    {sourceJobOperationLabel(observedJob()!.operation)} ·{' '}
                                    {observedJob()!.status}
                                  </strong>
                                  <small>{observedJob()!.summary}</small>
                                </span>
                                {['running', 'cancelling'].includes(observedJob()!.status) && (
                                  <ActionButton
                                    tooltip="Cancel this operation and return to the previous view."
                                    variant="outline"
                                    size="xs"
                                    type="button"
                                    disabled={observedJob()!.status === 'cancelling'}
                                    onClick={() => void cancel()}
                                  >
                                    <CircleStop size={14} aria-hidden="true" /> Cancel
                                  </ActionButton>
                                )}
                                {observedJob()!.retryable && (
                                  <ActionButton
                                    tooltip="Retry the last failed request."
                                    variant="outline"
                                    size="xs"
                                    type="button"
                                    disabled={!props.canValidate || Boolean(activeJob())}
                                    onClick={() => {
                                      if (observedJob()!.operation === 'authorization')
                                        void authorizeSource(source())
                                      else if (observedJob()!.operation === 'trial-sync')
                                        void trialSyncSource(source())
                                      else if (
                                        observedJob()!.operation === 'initial-sync' ||
                                        observedJob()!.operation === 'validation'
                                      ) {
                                        void openInitialSync(
                                          source(),
                                          (observedJob()!.budget as InitialSyncBudget | null) ||
                                            'small'
                                        )
                                      } else void checkSourceConnection(source())
                                    }}
                                  >
                                    <RefreshCw size={14} aria-hidden="true" /> Retry
                                  </ActionButton>
                                )}
                              </div>
                              {observedJob()!.log && (
                                <ScrollArea class="mt-3 max-h-44" aria-label="Source job log">
                                  <CodeBlock
                                    code={observedJob()!.log!}
                                    title="Source job log"
                                    complete
                                  />
                                </ScrollArea>
                              )}
                            </div>
                          )}
                        </CardContent>
                      </Card>
                    </Show>
                  )
                }}
              </For>
            </div>

            {initialSync() && initialSyncSource() && (
              <Dialog
                open
                onOpenChange={(open) => {
                  if (!open) setInitialSync(null)
                }}
              >
                <DialogContent size="xl">
                  <DialogHeader>
                    <DialogTitle>Initial sync</DialogTitle>
                    <DialogDescription>
                      <Text variant="overline" class="eyebrow">
                        Guided initial sync
                      </Text>{' '}
                      Review the bounded first-import plan for {initialSyncSource()!.name}. Check
                      the connection first, then start the sync only when the selected budget is
                      covered by a successful validation.
                    </DialogDescription>
                  </DialogHeader>
                  <InitialSyncFlow
                    source={initialSyncSource()!}
                    flow={initialSync()!}
                    busy={Boolean(activeJob()) || !props.canValidate}
                    onBudget={(budget) => void requestPlan(initialSync()!.source, budget)}
                    onValidate={() =>
                      void validateInitialSyncBudget(
                        sourceOf(props.settings, initialSync()!.source)
                      )
                    }
                    onStart={() =>
                      void startInitialSync(sourceOf(props.settings, initialSync()!.source))
                    }
                  />
                  <Show when={error()}>
                    <Text as="p" role="status">
                      {error()}
                    </Text>
                  </Show>
                </DialogContent>
              </Dialog>
            )}

            {error() && !sourceTypeOpen() && !(initialSync() && initialSyncSource()) && (
              <Text as="p" role="status">
                {error()}
              </Text>
            )}
            <Accordion collapsible>
              <AccordionItem value="details">
                <AccordionTrigger>How source sync limits work</AccordionTrigger>
                <AccordionContent>
                  <p>
                    Check connection verifies the configured path or credentials without reading
                    source documents or recording validation coverage. Budget validation is an
                    explicit initial-sync safety step and writes only metadata about the outcome.
                    Trial sync is an optional guarded recovery check, requires an exact successful
                    validation, limits work to 25 documents and 5 MiB, and never performs deletion
                    reconciliation. It is not required for the normal first import. Initial sync is
                    planned first, uses one of three fixed budgets (up to 2,000 documents, 128 MiB,
                    60 minutes), requires validation at equal or larger limits, and never escalates
                    beyond the selected budget.
                  </p>
                </AccordionContent>
              </AccordionItem>
            </Accordion>
          </TabsContent>
        </Tabs>
      </div>
    </SettingsSection>
  )
}
function sourceOf(settings: DesktopSettings, name: string): SourceSettings {
  return settings.sources.find((item) => item.name === name)!
}
function identifierFromPath(path: string): string {
  const segments = path.split(/[\\/]/).filter(Boolean)
  const leaf = segments[segments.length - 1] || 'source'
  return (
    leaf
      .replace(/\.[^.]+$/, '')
      .toLowerCase()
      .replace(/[^a-z0-9_-]+/g, '-')
      .replace(/^-+|-+$/g, '') || 'source'
  )
}
function canAuthorizeSource(source: SourceSettings): boolean {
  if (!source.oauth_client_path) return false
  if (source.kind === 'discord' || source.kind === 'slack') return Boolean(source.token_path)
  return Boolean(source.token_path || source.token_env)
}
function budgetLabel(budget: InitialSyncBudget) {
  const tier = INITIAL_SYNC_BUDGETS.find((item) => item.budget === budget)
  return tier
    ? `${tier.documents.toLocaleString()} documents or ${mebibytes(tier.bytes)} MiB for up to ${minutes(tier.seconds)} minutes`
    : budget
}
function mebibytes(bytes: number) {
  return Math.round(bytes / 1048576)
}
function minutes(seconds: number) {
  return Math.round(seconds / 60)
}
function InitialSyncFlow(incoming: {
  source: SourceSettings
  flow: {
    source: string
    budget: InitialSyncBudget
    plan: DesktopInitialSyncPlan | null
    planning: boolean
    flowError: string
  }
  busy: boolean
  onBudget: (budget: InitialSyncBudget) => void
  onValidate: () => void
  onStart: () => void
}) {
  const props = incoming
  const plan = () => props.flow.plan
  return (
    <section class="initial-sync-flow" aria-label={`Initial sync plan for ${props.source.name}`}>
      <RadioGroup
        class="md:grid-cols-3"
        role="radiogroup"
        aria-label="Initial sync budget"
        value={props.flow.budget}
        onChange={(value) => props.onBudget(value as InitialSyncBudget)}
      >
        <For each={INITIAL_SYNC_BUDGETS}>
          {(tier) => (
            <RadioGroupItem
              variant="card"
              value={tier.budget}
              label={tier.budget[0].toUpperCase() + tier.budget.slice(1)}
              description={budgetLabel(tier.budget)}
              disabled={props.flow.planning || props.busy}
            />
          )}
        </For>
      </RadioGroup>
      {props.flow.planning && (
        <Text as="p" variant="micro" tone="muted">
          Requesting a native plan…
        </Text>
      )}
      {props.flow.flowError && (
        <Text as="p" role="status">
          {props.flow.flowError}
        </Text>
      )}
      <Show when={plan()} keyed>
        {(currentPlan) => (
          <>
            <PropertyList class="max-sm:grid-cols-1">
              <PropertyTerm>Source</PropertyTerm>
              <PropertyValue class="max-sm:mb-2 max-sm:last:mb-0">
                {currentPlan.source} · {currentPlan.kind} · {currentPlan.project}
              </PropertyValue>
              <PropertyTerm>Selected budget</PropertyTerm>
              <PropertyValue class="max-sm:mb-2 max-sm:last:mb-0">
                {currentPlan.budget_documents.toLocaleString()} documents ·{' '}
                {mebibytes(currentPlan.budget_bytes)} MiB · {minutes(currentPlan.budget_seconds)}{' '}
                minutes
              </PropertyValue>
              <PropertyTerm>Validation gate</PropertyTerm>
              <PropertyValue class="max-sm:mb-2 max-sm:last:mb-0">
                {currentPlan.requires_validation ? 'Required at equal or larger limits' : 'None'}
              </PropertyValue>
              <PropertyTerm>Deletion reconciliation</PropertyTerm>
              <PropertyValue class="max-sm:mb-2 max-sm:last:mb-0">Disabled</PropertyValue>
              <PropertyTerm>Writes indexed data</PropertyTerm>
              <PropertyValue class="max-sm:mb-2 max-sm:last:mb-0">
                Yes — committed batches become searchable
              </PropertyValue>
            </PropertyList>
            {!currentPlan.enabled && (
              <Text as="p" role="note">
                Enable this source and save before an initial sync.
              </Text>
            )}
            {currentPlan.validation_covers_budget !== true && (
              <section class="flex flex-col gap-2" aria-label="Initial sync validation">
                <Text as="p">
                  <span>
                    {currentPlan.validation_covers_budget === false
                      ? 'Last validation used smaller limits. Validate again before syncing.'
                      : 'Not validated yet. Validate before syncing.'}
                  </span>
                </Text>
                {!props.busy && (
                  <div>
                    <ActionButton
                      tooltip="Validate for this budget"
                      variant="outline"
                      size="xs"
                      onClick={props.onValidate}
                    >
                      Validate for this budget
                    </ActionButton>
                  </div>
                )}
              </section>
            )}
            <div class="initial-sync-actions">
              <ActionButton
                tooltip="Start initial sync"
                variant="outline"
                size="sm"
                disabled={
                  !currentPlan.enabled ||
                  currentPlan.validation_covers_budget !== true ||
                  props.busy ||
                  props.flow.planning
                }
                onClick={props.onStart}
              >
                <Zap size={15} aria-hidden="true" /> Start initial sync
              </ActionButton>
              <span>
                Execution requires explicit confirmation and reuses the native validation-gated,
                no-reconcile source-job boundary.
              </span>
            </div>
          </>
        )}
      </Show>
    </section>
  )
}
function newSource(
  settings: DesktopSettings,
  project?: string,
  kind: SourceKind = 'filesystem'
): SourceSettings {
  return {
    name: nextAvailableIdentifier(
      'source',
      settings.sources.map((source) => source.name)
    ),
    kind,
    enabled: true,
    project: project || settings.workspaces[0]?.id || 'personal',
    root: null,
    source: null,
    channels: [],
    folders: [],
    exclude_folders: [],
    repositories: [],
    servers: [],
    teams: [],
    team_names: [],
    communities: [],
    community_names: [],
    token_env: defaultTokenEnv(kind),
    token_path: null,
    oauth_client_path: null,
    query: null,
    labels: [],
    max_content_chars: null,
    max_documents: null,
    max_bytes: null,
    max_duration_seconds: null,
    exclude: [],
    acl: [],
    editable: true,
  }
}
function nextAvailableIdentifier(prefix: string, used: readonly string[]): string {
  const occupied = new Set(used)
  for (let number = 1; ; number += 1) {
    const candidate = `${prefix}-${number}`
    if (!occupied.has(candidate)) return candidate
  }
}
function nextAvailablePathIdentifier(prefix: string, used: readonly string[]): string {
  if (!used.includes(prefix)) return prefix
  return nextAvailableIdentifier(prefix, used)
}
function defaultTokenEnv(kind: SourceKind): string | null {
  if (kind === 'github') return 'GITHUB_TOKEN'
  if (kind === 'slack') return 'SLACK_BOT_TOKEN'
  return null
}
function isGoogleSource(kind: SourceKind) {
  return ['google-drive', 'gmail', 'google-calendar'].includes(kind)
}
function hasBrowserSetup(kind: SourceKind) {
  return (
    isGoogleSource(kind) ||
    kind === 'github' ||
    kind === 'slack' ||
    kind === 'discord' ||
    kind === 'apple-notes'
  )
}
function setupActionLabel(kind: SourceKind) {
  return kind === 'apple-notes' ? 'Grant Apple Notes access' : 'Setup'
}
