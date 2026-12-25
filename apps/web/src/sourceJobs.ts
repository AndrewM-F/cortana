import { errorMessage } from './lib/errorMessage'
import { createEffect, createMemo, createSignal, createStore, reconcile } from 'solid-js'

import { getDesktopSourceJobs, getDesktopSourceValidation, isDesktopApp } from './api/api'
import { formatDuration } from './lib/formatDuration'
import { useDesktopForeground } from './lib/foreground'
import { pollIntervals } from './pollIntervals'
import type { DesktopSourceJob } from './types'

/** Bounded snapshot list: the most recent job snapshots, newest first. */
export const MAX_SOURCE_JOB_SNAPSHOTS = 8

export function isActiveJob(job: DesktopSourceJob): boolean {
  return job.status === 'running' || job.status === 'cancelling'
}

const SOURCE_JOB_OPERATION_LABELS: Record<DesktopSourceJob['operation'], string> = {
  'connection-check': 'Connection check',
  validation: 'Budget validation',
  authorization: 'Authorization',
  'trial-sync': 'Trial sync',
  'initial-sync': 'Initial sync',
  'document-removal': 'Document removal',
}

/** The readable name of a source job's operation. */
export function sourceJobOperationLabel(operation: DesktopSourceJob['operation']): string {
  return SOURCE_JOB_OPERATION_LABELS[operation]
}

export function describeSourceJob(job: DesktopSourceJob): string {
  return `${job.source} · ${job.operation} · ${job.status}`
}

/** Native error raised by desktop_source_validation_status for an unknown id. */
export function isMissingJobError(error: unknown): boolean {
  return error instanceof Error && error.message.includes('source job was not found')
}

/** Pure upsert: the latest snapshot is placed first and the list stays bounded. */
export function upsertJob(jobs: DesktopSourceJob[], next: DesktopSourceJob): DesktopSourceJob[] {
  const existing = jobs.find((job) => job.id === next.id)
  // A poll can resolve after the action boundary has already remembered a
  // newer result. Never let that older in-flight snapshot make a completed
  // job look active again or replace its terminal summary in the shell.
  if (existing && snapshotRegresses(existing, next)) return jobs
  return [next, ...jobs.filter((job) => job.id !== next.id)].slice(0, MAX_SOURCE_JOB_SNAPSHOTS)
}

/** Merge a native recovery snapshot without regressing a newer renderer state. */
export function mergeJobSnapshots(
  jobs: DesktopSourceJob[],
  recovered: DesktopSourceJob[]
): DesktopSourceJob[] {
  // Native snapshots are newest-first. Apply them oldest-first so the final
  // list keeps the same newest-first ordering as upsertJob while still using
  // its stale-poll protection for ids already remembered by the shell.
  // oxlint-disable-next-line unicorn/no-array-reverse -- copy before reducing for ES2020 webviews
  const merged = [...recovered].reverse().reduce(upsertJob, jobs)
  // oxlint-disable-next-line unicorn/no-array-sort -- sort a local merged snapshot
  return merged.sort(compareJobRecency).slice(0, MAX_SOURCE_JOB_SNAPSHOTS)
}

function compareJobRecency(left: DesktopSourceJob, right: DesktopSourceJob): number {
  if (left.started_at_unix_seconds !== right.started_at_unix_seconds) {
    return right.started_at_unix_seconds - left.started_at_unix_seconds
  }
  const leftSequence = jobSequence(left.id)
  const rightSequence = jobSequence(right.id)
  if (leftSequence !== null && rightSequence !== null && leftSequence !== rightSequence) {
    return rightSequence - leftSequence
  }
  return 0
}

function jobSequence(id: string): number | null {
  const value = id.slice(id.lastIndexOf('-') + 1)
  return /^\d+$/.test(value) ? Number(value) : null
}

function snapshotRegresses(existing: DesktopSourceJob, next: DesktopSourceJob): boolean {
  if (existing.completed_at_unix_seconds !== null) {
    if (next.completed_at_unix_seconds === null) return true
    if (next.completed_at_unix_seconds < existing.completed_at_unix_seconds) return true
  }
  return existing.status === 'cancelling' && next.status === 'running'
}

export function dropJob(jobs: DesktopSourceJob[], id: string): DesktopSourceJob[] {
  return jobs.filter((job) => job.id !== id)
}

export function activeJobs(jobs: DesktopSourceJob[]): DesktopSourceJob[] {
  return jobs.filter(isActiveJob)
}

export function activeJobIds(jobs: DesktopSourceJob[]): string[] {
  return activeJobs(jobs).map((job) => job.id)
}

/** Terminal snapshots retained for the Inbox's bounded operational history. */
export function recentCompletedJobs(jobs: DesktopSourceJob[]): DesktopSourceJob[] {
  return jobs.filter((job) => !isActiveJob(job))
}

/**
 * Terminal source failures whose latest result for that workspace/source needs attention.
 * A cancelled run is a user action, not a failure, so it never needs attention.
 */
export function sourceJobAttention(jobs: DesktopSourceJob[]): DesktopSourceJob[] {
  const seenSources = new Set<string>()
  return jobs.filter((job) => {
    const scope = `${job.project}\u0000${job.source}`
    if (seenSources.has(scope)) return false
    seenSources.add(scope)
    return !isActiveJob(job) && job.status === 'failed'
  })
}

/** Shell label for the attention count, with noun and verb agreeing in number. */
export function describeSourceJobAttention(count: number): string {
  return `${count} source job${count === 1 ? ' needs' : 's need'} attention`
}

/** Return the fixed wall-clock budget enforced by the native job boundary. */
export function sourceJobBudgetSeconds(job: DesktopSourceJob): number | null {
  // Google OAuth uses a five-minute native loopback callback timeout. Keep
  // authorization activity bounded in the shell just like validation and
  // sync, while the token exchange remains covered by the sidecar timeout.
  if (job.operation === 'authorization') return 5 * 60
  if (job.operation === 'validation') {
    return job.budget === 'small'
      ? 15 * 60
      : job.budget === 'medium'
        ? 30 * 60
        : job.budget === 'large'
          ? 60 * 60
          : 60
  }
  if (job.operation === 'trial-sync') return 5 * 60
  if (job.operation === 'initial-sync') {
    return job.budget === 'small'
      ? 15 * 60
      : job.budget === 'medium'
        ? 30 * 60
        : job.budget === 'large'
          ? 60 * 60
          : null
  }
  return null
}

export function sourceJobElapsedSeconds(
  job: DesktopSourceJob,
  nowSeconds = Math.floor(Date.now() / 1000)
): number {
  const end = job.completed_at_unix_seconds ?? nowSeconds
  return Math.max(0, end - job.started_at_unix_seconds)
}

/** Human-readable elapsed/budget telemetry for active-job surfaces. */
export function describeSourceJobProgress(
  job: DesktopSourceJob,
  nowSeconds = Math.floor(Date.now() / 1000)
): string {
  const elapsed = formatDuration(sourceJobElapsedSeconds(job, nowSeconds))
  const budget = sourceJobBudgetSeconds(job)
  return budget === null ? `${elapsed} elapsed` : `${elapsed} / ${formatDuration(budget)}`
}

/**
 * Owns the cross-view source-job snapshot list. SettingsView reports started
 * jobs through remember(); while the view is unmounted the list survives here
 * and only active ids are polled. A missing-job error drops the id; any other
 * error retains the last snapshot.
 */
export function useSourceJobs() {
  // Reconcile by id so a 1s poll that returns unchanged snapshots does not
  // invalidate every list derived from the job store.
  const [jobs, setJobs] = createStore<DesktopSourceJob[]>([])
  // Solid 2 shows a store write to its readers on the next flush, but one poll
  // records several snapshots in a row and each builds on the last. The
  // imperative paths here read and write this plain copy; the store only
  // publishes it.
  let current: DesktopSourceJob[] = []
  const publish = (next: DesktopSourceJob[]) => {
    current = next
    setJobs(reconcile(next, 'id'))
  }
  const [error, setError] = createSignal('')
  const foreground = useDesktopForeground()
  const [retryNonce, setRetryNonce] = createSignal(0)
  const hasActiveJob = createMemo(() => jobs.some(isActiveJob))
  let revision = 0
  const revisions = new Map<string, number>()

  const record = (job: DesktopSourceJob) => {
    const next = upsertJob(current, job)
    if (next === current) return false
    revisions.set(job.id, ++revision)
    publish(next)
    const retained = new Set(next.map((item) => item.id))
    for (const id of revisions.keys()) if (!retained.has(id)) revisions.delete(id)
    return true
  }

  const remember = (job: DesktopSourceJob) => {
    setError('')
    const existing = current.find((item) => item.id === job.id)
    // reconcile mutates store objects in place, so capture the old snapshot first.
    const previous = existing && { ...existing, acl: [...existing.acl] }
    if (!record(job)) return () => {}
    const recordedRevision = revisions.get(job.id)
    return () => {
      if (
        job.status !== 'cancelling' ||
        previous?.status !== 'running' ||
        revisions.get(job.id) !== recordedRevision
      )
        return
      revisions.set(job.id, ++revision)
      publish(current.map((item) => (item.id === job.id ? previous : item)))
    }
  }

  // One polling session per foreground period (and per retry). Its poll and
  // recovery read check `disposed` so a session that ended never writes.
  type PollSession = { disposed: boolean; polling: boolean }
  let session: PollSession | null = null
  const live = (owner: PollSession) => !owner.disposed && session === owner && foreground()

  createEffect(
    () => ({ isForeground: foreground(), nonce: retryNonce() }),
    ({ isForeground }) => {
      // Source jobs continue in the native process while the window is hidden;
      // only their renderer snapshot polling pauses. Re-entering the foreground
      // starts with a native recovery read so the UI does not resume from stale
      // progress.
      if (!isDesktopApp || !isForeground) return
      const owner: PollSession = { disposed: false, polling: false }
      session = owner
      void getDesktopSourceJobs()
        .then((next) => {
          if (!live(owner)) return null
          for (const candidate of next) {
            const existing = current.find((job) => job.id === candidate.id)
            if (!existing || !snapshotRegresses(existing, candidate))
              revisions.set(candidate.id, ++revision)
          }
          publish(mergeJobSnapshots(current, next))
          setError('')
          return null
        })
        .catch((caught: unknown) => {
          if (!live(owner)) return
          // A failed recovery read is distinct from an empty native history:
          // preserve remembered jobs, but tell the operator that the snapshot
          // may be stale and expose the same explicit retry action used by the
          // active poller.
          setError(errorMessage(caught, 'Source job history unavailable'))
        })
      return () => {
        owner.disposed = true
        if (session === owner) session = null
      }
    }
  )

  // The poll exists only while a job is active in a live session, so an idle
  // or backgrounded shell runs no timer at all. The memo compares, so the
  // interval is not restarted on every job snapshot.
  const pollActive = createMemo(() => isDesktopApp && foreground() && hasActiveJob())
  createEffect(pollActive, (active) => {
    if (!active) return
    const timer = window.setInterval(poll, pollIntervals.sourceJobMs)
    return () => window.clearInterval(timer)
  })

  function poll() {
    const owner = session
    if (!owner || !live(owner) || owner.polling) return
    const ids = activeJobIds(current)
    if (ids.length === 0) return
    owner.polling = true
    void Promise.allSettled(ids.map((id) => getDesktopSourceValidation(id)))
      .then((results) => {
        if (!live(owner)) return null
        let nextError: string | null = null
        results.forEach((result, index) => {
          if (result.status === 'fulfilled') {
            record(result.value)
          } else if (isMissingJobError(result.reason)) {
            revisions.delete(ids[index])
            publish(dropJob(current, ids[index]))
          } else if (result.reason instanceof Error) {
            nextError = result.reason.message || 'Source job status unavailable'
          } else {
            nextError = 'Source job status unavailable'
          }
        })
        if (nextError) setError(nextError)
        else if (
          results.every(
            (result) =>
              result.status === 'fulfilled' ||
              isMissingJobError(result.status === 'rejected' ? result.reason : undefined)
          )
        ) {
          setError('')
        }
        return null
      })
      .finally(() => {
        owner.polling = false
      })
  }

  const retry = () => {
    setError('')
    setRetryNonce((value) => value + 1)
  }

  return { jobs, remember, track: remember, error, retry }
}
