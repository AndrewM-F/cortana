import { mkdir, rm } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { createChannelUpdateManager } from '@adea-ai/app-framework/channel-update-manager'
import type { InstallerPlatform } from '@adea-ai/app-framework/installer-layout'
import { isUpdateChannel, type UpdateChannel } from '@adea-ai/app-framework/release-version'
import { ServiceError, type createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import type { ReleaseTrust } from '@adea-ai/app-framework/signed-release'
import { createUpdateChannelStore } from '@adea-ai/app-framework/update-channel-store'
import {
  armUpdateHelper,
  resumeUpdate,
  scheduleUpdateShutdown,
  stageUpdateSwap,
} from '@adea-ai/app-framework/update-install'
import changelog from '../../../../CHANGELOG.md' with { type: 'text' }
import releaseConfig from '../../release-config.json' with { type: 'json' }
import { UPDATE_HELPER, appConfig } from '../app-config'

/**
 * Signed updates for the Electrobun shell, on the framework update system:
 * the channel the user picked (`update-channel.json` in the app's data
 * directory), discovery of the channel's signed release descriptor for this
 * platform, verified download, a staged swap beside the install, and the
 * post-exit helper that swaps it in and relaunches. `resumeUpdate` reports and
 * cleans up after a helper on the next start.
 *
 * The services keep the Tauri shell's command names and snapshot shape, so
 * the one UI (`apps/web`) drives both shells the same way.
 */

const REPOSITORY = 'adea-ai/cortana'
const RELEASES_URL = `https://github.com/${REPOSITORY}/releases`
/** Largest signed archive accepted for download. */
const MAX_DOWNLOAD_BYTES = 1024 * 1024 * 1024
/** Largest tree an archive may expand to. */
const MAX_EXPANDED_BYTES = 4 * 1024 * 1024 * 1024
/** Lets the install reply reach the window before the app quits. */
const QUIT_DELAY_MS = 250

type Phase =
  | 'idle'
  | 'checking'
  | 'current'
  | 'unavailable'
  | 'available'
  | 'downloading'
  | 'installing'
  | 'cancelling'
  | 'cancelled'
  | 'installed'
  | 'failed'

/** The snapshot every update service returns; see `DesktopUpdate` in apps/web. */
export type UpdateSnapshot = {
  current_version: string
  available_version: string | null
  release_date: string | null
  release_notes: string | null
  changelog: string
  github_url: string
  phase: Phase
  downloaded_bytes: number
  total_bytes: number | null
  error: string | null
  restart_required: boolean
}

type ManagerState = ReturnType<ReturnType<typeof createChannelUpdateManager>['status']>
type Manager = Pick<
  ReturnType<typeof createChannelUpdateManager>,
  'status' | 'readChannel' | 'saveChannel' | 'check' | 'install'
>

/** The release platform this host runs on, or null where Cortana ships no Electrobun build. */
export function updatePlatform(
  platform: string = process.platform,
  arch: string = process.arch
): InstallerPlatform | null {
  if (platform === 'darwin' && arch === 'arm64') return 'macos-arm64'
  if (platform === 'win32' && arch === 'x64') return 'windows-x64'
  if (platform === 'linux' && arch === 'x64') return 'linux-x64'
  return null
}

/**
 * The installed app tree the swap replaces: the `.app` bundle on macOS, the
 * app directory elsewhere. The host entry runs from `Resources/app/bun`.
 */
export function installTarget(entryDirectory: string, platform: InstallerPlatform): string {
  return resolve(
    entryDirectory,
    ...(platform === 'macos-arm64' ? ['..', '..', '..', '..'] : ['..', '..', '..'])
  )
}

/** Each channel's signed descriptor for `platform`, as release-config.json names them. */
export function discoveryNames(platform: InstallerPlatform): Record<UpdateChannel, string> {
  return {
    stable: `stable-${platform}.json`,
    'pre-release': `daily-${platform}.json`,
    dev: `dev-${platform}.json`,
  }
}

/**
 * What a descriptor must match: this app, repository and platform, signed by a
 * key in release-config.json. Null until a verification key is configured, so
 * an unconfigured build reports updates as unavailable instead of failing.
 */
export function updateTrust(
  platform: InstallerPlatform,
  keys: Readonly<Record<string, string>> = releaseConfig.releaseSigningKeys
): Omit<ReleaseTrust, 'channel'> | null {
  const entries = Object.entries(keys)
  if (entries.length === 0) return null
  const [os, arch] = {
    'macos-arm64': ['darwin', 'arm64'],
    'windows-x64': ['win32', 'x64'],
    'linux-x64': ['linux', 'x64'],
  }[platform] as [ReleaseTrust['platform'], ReleaseTrust['arch']]
  return {
    appId: releaseConfig.appId,
    repository: REPOSITORY,
    platform: os,
    arch,
    keys: new Map(entries),
  }
}

const PHASES: Readonly<Record<ManagerState['phase'], Phase>> = {
  idle: 'idle',
  checking: 'checking',
  current: 'current',
  available: 'available',
  downloading: 'downloading',
  staging: 'installing',
  staged: 'installed',
  failed: 'failed',
}

export type DesktopUpdaterOptions = {
  currentVersion: string
  /** Null where updates cannot apply: an unsupported platform or no trusted key. */
  manager: Manager | null
  /**
   * Hand off to the post-exit helper and quit. Called after a successful
   * install when the user asked to restart.
   */
  restart(version: string): Promise<void>
  /** Aborts the download in flight; see `createDesktopUpdater`. */
  abortDownload(): void
}

/** The six update commands over a framework channel update manager. */
export function createUpdater(options: DesktopUpdaterOptions) {
  const { manager, currentVersion } = options
  let cancelRequested = false
  let lastTag: string | null = null
  const snapshot = (): UpdateSnapshot => {
    const state = manager?.status()
    const available = state?.availableVersion ?? null
    if (available) lastTag = `v${available}`
    // An aborted download fails in the manager; report it as cancelled.
    const phase: Phase = !state
      ? 'unavailable'
      : cancelRequested && state.phase === 'downloading'
        ? 'cancelling'
        : cancelRequested && state.phase === 'failed'
          ? 'cancelled'
          : PHASES[state.phase]
    return {
      current_version: currentVersion,
      available_version: available,
      release_date: null,
      release_notes: null,
      changelog,
      github_url: lastTag ? `${RELEASES_URL}/tag/${lastTag}` : RELEASES_URL,
      phase,
      downloaded_bytes: 0,
      total_bytes: null,
      error: phase === 'cancelled' ? null : (state?.error ?? null),
      restart_required: state?.phase === 'staged',
    }
  }
  const active = (): Manager => {
    if (!manager)
      throw new ServiceError(
        'unsupported',
        'Signed updates are not available for this Cortana Desktop build'
      )
    return manager
  }
  return {
    status: snapshot,
    async channel(): Promise<UpdateChannel> {
      return manager ? manager.readChannel() : 'stable'
    },
    async saveChannel(channel: UpdateChannel): Promise<UpdateChannel> {
      return active().saveChannel(channel)
    },
    async check(): Promise<UpdateSnapshot> {
      if (!manager) return snapshot()
      cancelRequested = false
      await manager.check()
      return snapshot()
    },
    async install(request: {
      expectedVersion: string
      approved: boolean
      restart: boolean
    }): Promise<UpdateSnapshot> {
      const updates = active()
      if (!request.approved)
        throw new ServiceError('command_failed', 'update installation requires explicit approval')
      cancelRequested = false
      const state = await updates.install({
        approved: true,
        expectedVersion: request.expectedVersion,
      })
      if (state.phase === 'staged' && request.restart)
        await options.restart(state.availableVersion!)
      return snapshot()
    },
    async cancel(): Promise<UpdateSnapshot> {
      // Only a download can stop; staging and a staged update finish.
      if (manager?.status().phase === 'downloading') {
        cancelRequested = true
        options.abortDownload()
      }
      return snapshot()
    },
  }
}

export type Updater = ReturnType<typeof createUpdater>

/**
 * The updater for the packaged app at `entryDirectory`. Clears downloads left
 * by an earlier run and reports what an earlier helper did.
 */
export async function createDesktopUpdater(options: {
  entryDirectory: string
  dataDirectory: string
  currentVersion: string
  quit(): void
  log(line: string): void
}): Promise<Updater> {
  const platform = updatePlatform()
  const trust = platform && updateTrust(platform)
  let controller = new AbortController()
  const abortDownload = () => {
    controller.abort()
    controller = new AbortController()
  }
  if (!platform || !trust)
    return createUpdater({
      currentVersion: options.currentVersion,
      manager: null,
      restart: async () => {},
      abortDownload,
    })
  const target = installTarget(options.entryDirectory, platform)
  const resumed = await resumeUpdate({ target }).catch((error: unknown) => {
    options.log(`update resume failed: ${String(error)}`)
    return null
  })
  if (resumed?.status === 'updated') options.log(`updated to Cortana ${resumed.version}`)
  const downloads = join(options.dataDirectory, 'updates')
  await rm(downloads, { recursive: true, force: true })
  await mkdir(downloads, { recursive: true, mode: 0o700 })
  const manager = createChannelUpdateManager({
    store: createUpdateChannelStore(options.dataDirectory),
    trust,
    discoveryNames: discoveryNames(platform),
    allowReleasePlease: releaseConfig.releaseOrigin === 'release-please',
    currentVersion: options.currentVersion,
    directory: downloads,
    maxBytes: MAX_DOWNLOAD_BYTES,
    fetch: ((input: RequestInfo | URL, init?: RequestInit) =>
      fetch(input, {
        ...init,
        signal: init?.signal
          ? AbortSignal.any([init.signal, controller.signal])
          : controller.signal,
      })) as typeof fetch,
    async stage({ descriptor, path, directory }) {
      try {
        await stageUpdateSwap({
          descriptor,
          trust: { ...trust, channel: descriptor.channel },
          currentVersion: options.currentVersion,
          approved: true,
          approvedVersion: descriptor.version,
          target,
          appName: appConfig.name,
          platform,
          renderer: appConfig.renderer,
          archive: path,
          maxCompressedBytes: MAX_DOWNLOAD_BYTES,
          maxExpandedBytes: MAX_EXPANDED_BYTES,
          sidecars: releaseConfig.sidecars,
        })
      } finally {
        await rm(directory, { recursive: true, force: true })
      }
    },
  })
  return createUpdater({
    currentVersion: options.currentVersion,
    manager,
    abortDownload,
    async restart(version) {
      await scheduleUpdateShutdown({
        reserve: () => ({}),
        cancelReservation: () => {},
        arm: () =>
          armUpdateHelper({
            target,
            platform,
            version,
            helperScript: join(options.entryDirectory, '..', UPDATE_HELPER),
          }),
        quit: () => {
          setTimeout(options.quit, QUIT_DELAY_MS)
          return true
        },
      })
    },
  })
}

type Services<Principal> = ReturnType<typeof createServiceRegistry<Principal>>

function parseNone(value: unknown): null {
  if (
    value !== undefined &&
    value !== null &&
    (typeof value !== 'object' || Array.isArray(value) || Object.keys(value).length > 0)
  )
    throw new Error('Invalid input')
  return null
}

function parseChannel(value: unknown): UpdateChannel {
  const channel = (value as { channel?: unknown } | null)?.channel
  if (
    typeof value !== 'object' ||
    value === null ||
    Object.keys(value).length !== 1 ||
    !isUpdateChannel(channel)
  )
    throw new Error('Invalid input')
  return channel
}

function parseInstall(value: unknown) {
  const request = value as { expectedVersion?: unknown; approved?: unknown; restart?: unknown }
  if (
    typeof value !== 'object' ||
    value === null ||
    Object.keys(value).length !== 3 ||
    typeof request.expectedVersion !== 'string' ||
    request.expectedVersion.length > 64 ||
    typeof request.approved !== 'boolean' ||
    typeof request.restart !== 'boolean'
  )
    throw new Error('Invalid input')
  return request as { expectedVersion: string; approved: boolean; restart: boolean }
}

/** Pass a service error through; give any other failure the update error code. */
function failure(error: unknown): never {
  if (error instanceof ServiceError) throw error
  throw new ServiceError('update_failed', error instanceof Error ? error.message : String(error))
}

/** Register `desktop_update_*` with the Tauri commands' names and arguments. */
export function registerUpdateServices<Principal>(options: {
  services: Services<Principal>
  updater: Updater
  authorize(principal: Principal): boolean
}): () => void {
  const { services, updater } = options
  const authorize = (principal: Principal) => options.authorize(principal)

  const unregister = [
    services.register('desktop_update_status', {
      parse: parseNone,
      authorize,
      run: () => updater.status(),
    }),
    services.register('desktop_update_channel', {
      parse: parseNone,
      authorize,
      run: () => updater.channel().catch(failure),
    }),
    services.register('desktop_update_channel_save', {
      parse: parseChannel,
      authorize,
      run: (_principal, channel) => updater.saveChannel(channel).catch(failure),
    }),
    services.register('desktop_update_check', {
      parse: parseNone,
      authorize,
      run: () => updater.check().catch(failure),
    }),
    services.register('desktop_update_install', {
      parse: parseInstall,
      authorize,
      run: (_principal, request) => updater.install(request).catch(failure),
    }),
    services.register('desktop_update_cancel', {
      parse: parseNone,
      authorize,
      run: () => updater.cancel(),
    }),
  ]
  return () => {
    for (const remove of unregister) remove()
  }
}
