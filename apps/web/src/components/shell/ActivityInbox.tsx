import { Spinner } from '@adea-ai/ui/components/ui/spinner'
import {
  Accordion,
  AccordionItem,
  AccordionTrigger,
  AccordionContent,
} from '@adea-ai/ui/components/ui/accordion'
import { AlertTriangle, CheckCircle2, CircleStop, CircleX, Inbox, Settings } from '@lucide/solid'
import { createMemo, createProjection, For, Show } from 'solid-js'

import { createClock } from '@/lib/clock'
import { describeSyncRunProgress } from '@/operations'
import {
  activeJobs,
  describeSourceJobProgress,
  isActiveJob,
  recentCompletedJobs,
  sourceJobOperationLabel,
} from '@/sourceJobs'
import type { BrainStatus, DesktopSourceJob, SourceSyncSummary } from '@/types'
import { StatusChip } from '@adea-ai/ui/components/ui/status-chip'
import { ActionButton as Button } from '@adea-ai/ui/components/composites/action-button'
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from '@adea-ai/ui/components/ui/card'
import { EmptyState } from '@adea-ai/ui/components/ui/empty'
import { Progress } from '@adea-ai/ui/components/ui/progress'
import { Heading, Text } from '@adea-ai/ui/components/ui/typography'
import { CodeBlock } from '@adea-ai/ui/components/ui/code-block'
import { Separator } from '@adea-ai/ui/components/ui/separator'
import { formatByteSize } from '@adea-ai/ui/lib/bytes'
import {
  PageHeader,
  PageHeaderContent,
  PageHeaderDescription,
  PageHeaderTitle,
} from '@adea-ai/ui/components/layout/page'

const ATTENTION_STATUSES = new Set<SourceSyncSummary['status']>([
  'running',
  'failed',
  'cancelled',
  'budget_exceeded',
])

type SyncRunRow = SourceSyncSummary & { key: string }

const formatTransferSize = (bytes: number) =>
  formatByteSize(bytes, ['KB', 'MB', 'GB', 'TB'], (value) => value.toFixed(value >= 10 ? 0 : 1))

export type ActivityInboxProps = {
  status: BrainStatus | null
  statusError?: string
  sourceJobs: DesktopSourceJob[]
  sourceJobError?: string
  onRetrySourceJobs?: () => void
  onOpenSettings: () => void
  onRetryStatus?: () => void
  onCancelSourceJob?: (id: string) => void
}

function statusBadge(status: SourceSyncSummary['status'] | DesktopSourceJob['status']) {
  const label =
    status === 'budget_exceeded'
      ? 'Budget exceeded'
      : status === 'cancelling'
        ? 'Cancelling…'
        : status[0].toUpperCase() + status.slice(1)
  const tone =
    status === 'failed' || status === 'budget_exceeded'
      ? 'danger'
      : status === 'cancelled'
        ? 'neutral'
        : status === 'succeeded'
          ? 'success'
          : 'info'
  return <StatusChip tone={tone} label={label} />
}

function statusIcon(status: SourceSyncSummary['status'] | DesktopSourceJob['status']) {
  if (status === 'running' || status === 'cancelling') {
    return <Spinner size="md" label={false} />
  }
  if (status === 'succeeded') return <CheckCircle2 class="size-4" aria-hidden="true" />
  if (status === 'cancelled') return <CircleX class="size-4" aria-hidden="true" />
  return <AlertTriangle class="size-4" aria-hidden="true" />
}

function ActivityEmpty(props: {
  loading: boolean
  error: string
  onRetryStatus?: () => void
  onOpenSettings: () => void
}) {
  return (
    <EmptyState
      class="min-h-64"
      headingLevel={2}
      busy={props.loading}
      icon={props.error ? <AlertTriangle aria-hidden="true" /> : <Inbox aria-hidden="true" />}
      announceAs={props.error ? 'alert' : props.loading ? 'status' : undefined}
      title={
        props.loading
          ? 'Loading sync health'
          : props.error
            ? 'Sync health unavailable'
            : 'No sync attention'
      }
      detail={
        props.error ||
        (props.loading
          ? 'Waiting for runtime status…'
          : 'All sources idle. Latest syncs finished cleanly.')
      }
      actionTooltip="Review configuration and resolve setup requirements."
      {...(props.error && props.onRetryStatus
        ? {
            action: props.onRetryStatus,
            actionLabel: 'Retry status',
            actionTooltip: 'Retry status',
            secondaryAction: props.onOpenSettings,
            secondaryActionLabel: 'Open settings',
            secondaryActionTooltip: 'Review configuration and resolve setup requirements.',
          }
        : { action: props.onOpenSettings, actionLabel: 'Open settings' })}
    />
  )
}

function SyncActivityCard(props: { run: SourceSyncSummary; now: number }) {
  const documents = () => props.run.progress_documents ?? props.run.documents ?? 0
  const progress = () =>
    props.run.budget_documents
      ? Math.min(100, Math.round((documents() / props.run.budget_documents) * 100))
      : null
  return (
    <Card>
      <CardHeader>
        <CardTitle>
          <span class="flex min-w-0 items-center gap-2">
            {statusIcon(props.run.status)}
            <span class="min-w-0 break-words">{props.run.source}</span>
          </span>
        </CardTitle>
        <CardDescription class="break-words">
          {props.run.project} · started {new Date(props.run.started_at).toLocaleString()}
        </CardDescription>
        <CardAction>{statusBadge(props.run.status)}</CardAction>
      </CardHeader>
      <CardContent>
        <div class="flex min-w-0 items-center gap-4 max-[520px]:flex-col max-[520px]:items-stretch max-[520px]:gap-3">
          <p class="m-0 min-w-0 flex-1 text-sm text-muted-foreground">
            {describeSyncRunProgress(props.run, props.now)}
          </p>
          <div class="flex min-w-0 shrink-0 items-center justify-end gap-3 whitespace-nowrap max-[520px]:justify-start max-[520px]:whitespace-normal">
            <Show when={props.run.status === 'running'}>
              <div class="w-32 shrink lg:w-48">
                <Progress
                  value={progress() ?? undefined}
                  indeterminate={progress() === null}
                  hideValue
                  aria-label={`${props.run.source} sync progress`}
                />
              </div>
            </Show>
            <p class="m-0 text-right text-xs text-muted-foreground max-[520px]:text-left">
              {documents().toLocaleString()} documents ·{' '}
              {formatTransferSize(props.run.progress_bytes ?? props.run.bytes ?? 0)}
            </p>
          </div>
        </div>
      </CardContent>
    </Card>
  )
}

function SourceJobCard(props: {
  job: DesktopSourceJob
  now: number
  onCancel?: (id: string) => void
}) {
  const completed = () =>
    props.job.completed_at_unix_seconds
      ? new Date(props.job.completed_at_unix_seconds * 1000)
      : null
  const started = () => new Date(props.job.started_at_unix_seconds * 1000)
  const running = () => isActiveJob(props.job)
  return (
    <Card>
      <CardHeader>
        <CardTitle>
          <span class="flex min-w-0 items-center gap-2">
            {statusIcon(props.job.status)}
            <span class="min-w-0 break-words">
              {props.job.source} · {sourceJobOperationLabel(props.job.operation)}
            </span>
          </span>
        </CardTitle>
        <CardDescription class="break-words">
          {props.job.project} · started {started().toLocaleString()}
        </CardDescription>
        <CardAction>{statusBadge(props.job.status)}</CardAction>
      </CardHeader>
      <CardContent>
        <div class="flex min-w-0 items-center gap-4 max-[520px]:flex-col max-[520px]:items-stretch max-[520px]:gap-3">
          <p class="m-0 min-w-0 flex-1 text-sm text-muted-foreground">
            {describeSourceJobProgress(props.job, Math.floor(props.now / 1000))}
          </p>
          <div class="flex min-w-0 shrink-0 items-center justify-end gap-3 whitespace-nowrap max-[520px]:justify-start max-[520px]:whitespace-normal">
            <Show when={running()}>
              <div class="w-32 shrink lg:w-48">
                <Progress
                  value={undefined}
                  indeterminate
                  hideValue
                  aria-label={`${props.job.source} ${sourceJobOperationLabel(props.job.operation)} in progress`}
                />
              </div>
            </Show>
            <Show when={completed()}>
              <p class="m-0 text-right text-xs text-muted-foreground max-[520px]:text-left">
                Completed in{' '}
                {Math.max(0, Math.round((completed()!.getTime() - started().getTime()) / 1000))}{' '}
                seconds
              </p>
            </Show>
            <Show when={props.onCancel && running()}>
              <Button
                tooltip={`Cancel ${props.job.project} ${props.job.source} ${props.job.operation}`}
                variant="outline"
                size="xs"
                disabled={props.job.status === 'cancelling'}
                aria-label={`Cancel ${props.job.project} ${props.job.source} ${props.job.operation}`}
                onClick={() => props.onCancel?.(props.job.id)}
              >
                <CircleStop aria-hidden="true" /> Cancel
              </Button>
            </Show>
          </div>
        </div>
        <Show when={props.job.log}>
          <Accordion collapsible class="mt-3">
            <AccordionItem value="details">
              <AccordionTrigger>View job log</AccordionTrigger>
              <AccordionContent>
                <CodeBlock code={props.job.log!} title="Log" maxHeight={180} wrap complete />
              </AccordionContent>
            </AccordionItem>
          </Accordion>
        </Show>
      </CardContent>
    </Card>
  )
}

export function ActivityInbox(props: ActivityInboxProps) {
  const statusError = () => props.statusError ?? ''
  const sourceJobError = () => props.sourceJobError ?? ''
  // Status is replaced on every poll. Reconciling its runs by workspace, source
  // and start time keeps each card in place and updates its counters instead
  // of rebuilding the list every 15 seconds.
  const attention = createProjection<SyncRunRow[]>(
    () =>
      (props.status?.sync_runs ?? [])
        .filter((run) => ATTENTION_STATUSES.has(run.status))
        .map((run) =>
          Object.assign({}, run, {
            key: `${run.project}\u0000${run.source}\u0000${run.started_at}`,
          })
        ),
    [],
    { key: 'key' }
  )
  // Source jobs are a reconciled store, so the filtered rows keep their identity.
  const active = createMemo(() => activeJobs(props.sourceJobs))
  const completed = createMemo(() => recentCompletedJobs(props.sourceJobs))
  const now = createClock(
    () => active().length > 0 || attention.some((run) => run.status === 'running')
  )
  const empty = () => attention.length === 0 && active().length === 0 && completed().length === 0

  return (
    <div class="utility-view" data-m7-activity-inbox>
      <PageHeader>
        <PageHeaderContent>
          <Text variant="overline">Attention</Text>
          <PageHeaderTitle>Inbox</PageHeaderTitle>
          <PageHeaderDescription>
            Current sync health and source-job activity. Nothing here is fabricated history.
          </PageHeaderDescription>
        </PageHeaderContent>
      </PageHeader>
      <Separator />
      <div
        data-utility-body=""
        data-m7-activity-body
        class="grid min-h-0 flex-1 grid-cols-1 content-start gap-7 overflow-y-auto px-5 pt-5 pb-14"
      >
        <Show when={sourceJobError()}>
          <section class="flex flex-col gap-2" aria-label="Source job recovery">
            <Text as="p" variant="label">
              Source jobs unavailable
            </Text>
            <Text as="p" role="status">
              {sourceJobError()}
            </Text>
            <Show when={props.onRetrySourceJobs}>
              <div>
                <Button
                  tooltip="Retry the last failed request."
                  variant="outline"
                  size="xs"
                  onClick={props.onRetrySourceJobs}
                >
                  Retry
                </Button>
              </div>
            </Show>
          </section>
        </Show>
        <Show when={statusError() && props.status}>
          <section class="flex flex-col gap-2" aria-label="Sync snapshot recovery">
            <Text as="p" variant="label">
              Showing the last known sync snapshot
            </Text>
            <Text as="p" role="status">
              {statusError()}
            </Text>
            <Show when={props.onRetryStatus}>
              <div>
                <Button
                  tooltip="Retry the last failed request."
                  variant="outline"
                  size="xs"
                  onClick={props.onRetryStatus}
                >
                  Retry
                </Button>
              </div>
            </Show>
          </section>
        </Show>
        <Show
          when={!empty()}
          fallback={
            <ActivityEmpty
              loading={!props.status && !statusError()}
              error={statusError()}
              onRetryStatus={props.onRetryStatus}
              onOpenSettings={props.onOpenSettings}
            />
          }
        >
          <div class="flex flex-col gap-6">
            <Show when={attention.length}>
              <section class="flex flex-col gap-3" aria-labelledby="m7-sync-attention">
                <Heading id="m7-sync-attention" size="section">
                  Sync attention
                </Heading>
                <div class="grid grid-cols-1 gap-3">
                  <For each={attention}>{(run) => <SyncActivityCard run={run} now={now()} />}</For>
                </div>
              </section>
            </Show>
            <Show when={active().length}>
              <section class="flex flex-col gap-3" aria-labelledby="m7-active-source-jobs">
                <Heading id="m7-active-source-jobs" size="section">
                  Active source jobs
                </Heading>
                <div class="grid grid-cols-1 gap-3">
                  <For each={active()}>
                    {(job) => (
                      <SourceJobCard job={job} now={now()} onCancel={props.onCancelSourceJob} />
                    )}
                  </For>
                </div>
              </section>
            </Show>
            <Show when={completed().length}>
              <section class="flex flex-col gap-3" aria-labelledby="m7-recent-source-jobs">
                <Heading id="m7-recent-source-jobs" size="section">
                  Recent source jobs
                </Heading>
                <div class="grid grid-cols-1 gap-3">
                  <For each={completed()}>{(job) => <SourceJobCard job={job} now={now()} />}</For>
                </div>
              </section>
            </Show>
          </div>
        </Show>
        <div class="flex flex-wrap gap-2">
          <Button
            tooltip="Manage ingestion in settings"
            variant="secondary"
            size="sm"
            onClick={props.onOpenSettings}
          >
            <Settings aria-hidden="true" /> Manage ingestion in settings
          </Button>
        </div>
      </div>
    </div>
  )
}
