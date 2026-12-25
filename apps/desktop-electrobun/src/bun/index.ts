import { ApplicationMenu, BrowserWindow, Utils } from 'electrobun/bun'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { packagedLauncherPath, readPackagedVersion } from '@adea-ai/app-framework/app-bundle'
import {
  startDesktopHostWithRetainedLease,
  startDesktopHostWithRetry,
} from '@adea-ai/app-framework/desktop-host'
import {
  CLIENT_ASSET_MANIFEST_FILE,
  loadClientAssetManifest,
} from '@adea-ai/app-framework/client-assets'
import {
  createApplicationMenu,
  createApplicationMenuHandler,
} from '@adea-ai/app-framework/application-menu'
import {
  acquirePackagedLaunchAdmission,
  INHERITED_LAUNCH_LEASE_ENV,
} from '@adea-ai/app-framework/packaged-launch-admission'
import {
  preparePackagedUpdateStartup,
  recoverPackagedUpdateLaunchGate,
} from '@adea-ai/app-framework/packaged-update-startup'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import {
  electrobunFileDialogs,
  registerNativeUtilities,
} from '@adea-ai/app-framework/native-utilities'
import {
  createDesktopUpdater,
  registerUpdateServices,
  type UpdateShutdownTiming,
} from '@adea-ai/app-framework/desktop-updater'
import { PACKAGED_IDENTITY, UPDATE_HELPER, appConfig, appRenderer } from '../app-config'
import {
  bridgeExecutable,
  cliExecutable,
  connectorWorkspace,
  createBridge,
  reconcileConnectors,
  refreshServices,
} from './bridge'
import { packagedChangelog } from './changelog'
import { registerPickerServices } from './desktop-pickers'
import { registerBridgeServices } from './desktop-services'
import { startVoice } from './voice'
import {
  SMOKE_RENDERER_PREFIX,
  SMOKE_RESULT_FILE_ENV,
  SMOKE_RESULT_PREFIX,
  SMOKE_STAGE_PREFIX,
  createRendererWatch,
  runDesktopSmoke,
  smokeRequested,
} from './smoke'

// CI launch smoke (scripts/smoke.ts): report the bridge's desktop_info, then exit.
const smoke = smokeRequested()
if (smoke) console.log(`${SMOKE_STAGE_PREFIX}worker`)

const HOST_DRAIN_TIMEOUT_MS = 5000
const VOICE_DISPOSE_TIMEOUT_MS = 2000
// The update helper's process fence is 30 seconds; once terminal close starts, the process
// must exit before that fence instead of reopening a stopped window.
const HOST_TERMINAL_CLOSE_FENCE_MS = 25000
const appDirectory = join(import.meta.dir, '..')
const inheritedLaunchDescriptor = process.env[INHERITED_LAUNCH_LEASE_ENV]
delete process.env[INHERITED_LAUNCH_LEASE_ENV]
const dataDirectory = Utils.paths.userData
mkdirSync(dataDirectory, { recursive: true, mode: 0o700 })
if (inheritedLaunchDescriptor === undefined) {
  // This process holds no instance lease yet, so it can reconcile a launch gate a crashed
  // update helper left behind before services start. Recovery reads only the bundled
  // release trust and never weakens the gate; a failure is logged, not fatal.
  const gateRecovery = await recoverPackagedUpdateLaunchGate({
    entryDirectory: import.meta.dir,
    dataDirectory,
    identity: PACKAGED_IDENTITY,
  }).catch((error: unknown) => `failed: ${String(error)}`)
  if (gateRecovery !== 'absent') console.error(`update launch gate recovery: ${gateRecovery}`)
}
const clientRoot = join(appDirectory, 'client')
const immutableClientAssets = await loadClientAssetManifest(
  join(clientRoot, CLIENT_ASSET_MANIFEST_FILE)
)
const launchAdmission = await acquirePackagedLaunchAdmission({
  entryDirectory: import.meta.dir,
  descriptor: inheritedLaunchDescriptor,
})
const authorize = (principal: string) => principal === 'app-window'
const services = createServiceRegistry<string>()
const { version } = readPackagedVersion(import.meta.dir)
// Every packaged launch gets the updater. Admission only decides whether startup also leases
// retained asset generations or runs unmanaged; an unavailable update is reported and skipped.
const updateStartup = await preparePackagedUpdateStartup({
  entryDirectory: import.meta.dir,
  dataDirectory,
  identity: PACKAGED_IDENTITY,
  loadManifest: (root) => loadClientAssetManifest(join(root, CLIENT_ASSET_MANIFEST_FILE)),
  admission: launchAdmission,
})
if (updateStartup.status === 'unavailable')
  console.error(`updates unavailable: ${updateStartup.reason}`)
let preparedUpdateStartup = updateStartup.status === 'ready' ? updateStartup : undefined

registerNativeUtilities({
  services,
  info: { name: appConfig.name, version, platform: process.platform },
  authorize,
  openExternal: (url) => Utils.openExternal(url),
  ...electrobunFileDialogs(Utils),
})

// The Rust desktop logic runs in the bridge sidecar; the host owns its life.
const bridge = createBridge({
  executable: bridgeExecutable(import.meta.dir),
  cliExecutable: cliExecutable(import.meta.dir),
  connectorWorkspace: connectorWorkspace(import.meta.dir),
  desktopVersion: version,
  autostartName: appConfig.slug,
  appLauncher: packagedLauncherPath(),
  log: (line) => console.error(line),
})
bridge.start()
void reconcileConnectors(bridge, (line) => console.error(line))
registerBridgeServices({ services, bridge, authorize })
registerPickerServices({ services, bridge, authorize })
// Dictation and read aloud: the framework voice host over the staged Voice helpers.
const voice = startVoice({
  entryDirectory: import.meta.dir,
  services,
  authorize,
  log: (line) => console.error(line),
})
/**
 * Stops the bridge and the voice helpers. Awaiting it bounds the voice helpers' drain, so a
 * process exit right after never leaves a helper behind or stalls the update handoff.
 */
const stopBackground = async () => {
  bridge.stop()
  let timer: ReturnType<typeof setTimeout> | undefined
  await Promise.race([
    voice.dispose().catch((error: unknown) => console.error('voice shutdown failed', error)),
    new Promise<void>((resolve) => {
      timer = setTimeout(resolve, VOICE_DISPOSE_TIMEOUT_MS)
    }),
  ])
  if (timer) clearTimeout(timer)
}
// Electrobun implements application menus on macOS and Windows; the window's own menus
// cover Linux. The web client handles no framework menu commands yet, so the menu carries
// the standard roles, the native About panel and help links.
if (process.platform !== 'linux') {
  const helpLinks = [{ label: 'Cortana on GitHub', url: appConfig.sourceUrl }]
  ApplicationMenu.setApplicationMenu(
    createApplicationMenu({
      name: appConfig.name,
      platform: process.platform,
      helpLinks,
      macOS: { about: 'native' },
    })
  )
  ApplicationMenu.on(
    'application-menu-clicked',
    createApplicationMenuHandler({
      helpLinks,
      command: () => undefined,
      openExternal: (url) => Utils.openExternal(url),
    })
  )
}
if (smoke) {
  setTimeout(() => {
    console.log(`${SMOKE_RESULT_PREFIX}timeout`)
    void stopBackground().finally(() => process.exit(2))
  }, 60_000)
  console.log(`${SMOKE_STAGE_PREFIX}host`)
}
const renderer = createRendererWatch()

let closeManagedHost: (() => Promise<void>) | undefined
let quiesceManagedHost: ((timeoutMs: number) => Promise<void>) | undefined
let resumeManagedHost: (() => void) | undefined
/** The updater's quit: close the host within the helper's fence, stop the bridge, exit. */
const quitManagedApp = async (timing: UpdateShutdownTiming) => {
  if (!closeManagedHost) throw new Error('Managed desktop host is not ready to quit')
  const closeTimeoutMs = Math.min(HOST_TERMINAL_CLOSE_FENCE_MS, timing.remainingMs())
  if (closeTimeoutMs < 1) {
    // Terminal shutdown has not started. Reject so the updater cancels the helper and resumes
    // this still-live host after gate cleanup.
    throw new Error('Insufficient helper time remains to close desktop host safely')
  }
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    await Promise.race([
      closeManagedHost(),
      new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new Error('Managed desktop host did not finish terminal shutdown')),
          closeTimeoutMs
        )
      }),
    ])
  } catch (error) {
    // Once terminal host shutdown starts there is no safe way to reopen its native window.
    // End this process so the armed helper can finish the handoff.
    console.error('managed desktop host shutdown failed; exiting for update handoff', error)
    await stopBackground()
    process.exit(1)
    return
  } finally {
    if (timer) clearTimeout(timer)
  }
  await stopBackground()
  process.exit(0)
}

let host: Awaited<ReturnType<typeof startDesktopHostWithRetry<string, BrowserWindow>>>
try {
  if (preparedUpdateStartup) {
    const updater = await createDesktopUpdater({
      release: preparedUpdateStartup.release,
      repository: preparedUpdateStartup.release.repository,
      renderer: appRenderer(),
      entryDirectory: import.meta.dir,
      dataDirectory,
      currentVersion: preparedUpdateStartup.currentVersion,
      changelog: packagedChangelog(import.meta.dir),
      helperScript: UPDATE_HELPER,
      startup: {
        savedChannel: preparedUpdateStartup.savedChannel,
        resume: preparedUpdateStartup.resume,
      },
      prepareQuit: async (timing) => {
        if (!quiesceManagedHost) throw new Error('Managed desktop host is not ready to quiesce')
        const drainTimeoutMs = Math.min(HOST_DRAIN_TIMEOUT_MS, timing.remainingMs() - 1000)
        if (drainTimeoutMs < 1)
          throw new Error('Insufficient helper time remains to quiesce desktop assets')
        await quiesceManagedHost(drainTimeoutMs)
      },
      abortPreparedQuit: () => resumeManagedHost?.(),
      quit: quitManagedApp,
      log: (line) => console.error(line),
    })
    registerUpdateServices({ services, updater, authorize })
  }

  const hostOptions = {
    clientRoot,
    // The developer app: the UI comes from the web dev server (hot reload) instead of the
    // bundled client. The framework refuses anything but a loopback dev origin.
    ...(process.env.ADEA_CLIENT_DEV_URL
      ? { clientDevOrigin: process.env.ADEA_CLIENT_DEV_URL }
      : {}),
    // Electrobun copies the client into the bundle, so its hashed assets never change.
    streamClientAssets: true,
    immutableClientAssets,
    portFile: join(dataDirectory, 'desktop-origin-port'),
    initialPort: appConfig.initialPort ?? undefined,
    title: appConfig.name,
    renderer: appRenderer(),
    platform: process.platform,
    principal: 'app-window',
    services,
    construct: (options) => new BrowserWindow(options),
    ...(smoke ? { onRequest: (kind: string) => renderer.observe(kind) } : {}),
  } satisfies Parameters<typeof startDesktopHostWithRetry<string, BrowserWindow>>[0]
  if (preparedUpdateStartup) {
    const startup = preparedUpdateStartup
    preparedUpdateStartup = undefined
    const managed = await startDesktopHostWithRetainedLease(
      { ...hostOptions, retainedClientAssets: startup.retainedClientAssets },
      startup.releaseLease
    )
    closeManagedHost = () => managed.close()
    quiesceManagedHost = (timeoutMs) => managed.quiesceClientAssets(timeoutMs)
    resumeManagedHost = () => managed.resumeClientAssetsAfterCancelledShutdown()
    host = managed
  } else {
    host = await startDesktopHostWithRetry(hostOptions)
  }
} catch (error) {
  await stopBackground()
  if (preparedUpdateStartup) {
    const release = preparedUpdateStartup.releaseLease.release.bind(
      preparedUpdateStartup.releaseLease
    )
    preparedUpdateStartup = undefined
    try {
      await release()
    } catch (releaseError) {
      throw new AggregateError([error, releaseError], 'Packaged startup and lease release failed', {
        cause: releaseError,
      })
    }
  }
  throw error
}
host.window.on('close', () => void stopBackground())
// After the window is up, so a service that restarts never delays it. A smoke
// run must leave the computer's services alone. Linux only: the definitions of
// macOS and Windows are the same as in 0.96, and replacing them there has not
// been tried on a real computer yet.
if (!smoke && process.platform === 'linux')
  void refreshServices(bridge, (line) => console.error(line))

if (smoke) {
  console.log(`${SMOKE_STAGE_PREFIX}window`)
  const report: string[] = []
  const passed = await runDesktopSmoke({
    bridge,
    expectedVersion: version,
    write: (line) => {
      report.push(line)
      console.log(line)
    },
  })
  // Reported for diagnosis only; the bridge reply is the smoke contract.
  const loaded = await renderer.wait(10_000)
  const rendererReport = `${SMOKE_RENDERER_PREFIX}${loaded ? 'loaded' : 'not-seen'}`
  console.log(rendererReport)
  const resultFile = Bun.env[SMOKE_RESULT_FILE_ENV]
  if (resultFile)
    writeFileSync(resultFile, `${[...report, rendererReport].join('\n')}\n`, { flag: 'wx' })
  host.stop()
  await stopBackground()
  process.exit(passed ? 0 : 1)
}
