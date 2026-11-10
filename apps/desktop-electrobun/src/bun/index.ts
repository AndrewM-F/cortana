import { ApplicationMenu, BrowserWindow, Utils } from 'electrobun/bun'
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'
import { readPackagedVersion } from '@adea-ai/app-framework/app-bundle'
import { startDesktopHostWithRetry } from '@adea-ai/app-framework/desktop-host'
import {
  CLIENT_ASSET_MANIFEST_FILE,
  loadClientAssetManifest,
} from '@adea-ai/app-framework/client-assets'
import {
  createApplicationMenu,
  createApplicationMenuHandler,
} from '@adea-ai/app-framework/application-menu'
import { INHERITED_LAUNCH_LEASE_ENV } from '@adea-ai/app-framework/packaged-launch-admission'
import { recoverPackagedUpdateLaunchGate } from '@adea-ai/app-framework/packaged-update-startup'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import { registerNativeUtilities } from '@adea-ai/app-framework/native-utilities'
import {
  createDesktopUpdater,
  registerUpdateServices,
} from '@adea-ai/app-framework/desktop-updater'
import changelog from '../../../../CHANGELOG.md' with { type: 'text' }
import releaseConfig from '../../release-config.json' with { type: 'json' }
import { PACKAGED_IDENTITY, RELEASE_REPOSITORY, UPDATE_HELPER, appConfig } from '../app-config'
import {
  appLauncher,
  bridgeExecutable,
  cliExecutable,
  connectorWorkspace,
  createBridge,
  reconcileConnectors,
} from './bridge'
import { registerPickerServices } from './desktop-pickers'
import { registerBridgeServices } from './desktop-services'
import {
  SMOKE_RENDERER_PREFIX,
  SMOKE_RESULT_PREFIX,
  SMOKE_STAGE_PREFIX,
  createRendererWatch,
  runDesktopSmoke,
  smokeRequested,
} from './smoke'

// CI launch smoke (scripts/smoke.ts): report the bridge's desktop_info, then exit.
const smoke = smokeRequested()
if (smoke) console.log(`${SMOKE_STAGE_PREFIX}worker`)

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
const authorize = (principal: string) => principal === 'app-window'
const services = createServiceRegistry<string>()
const { version } = readPackagedVersion(import.meta.dir)

registerNativeUtilities({
  services,
  info: { name: appConfig.name, version, platform: process.platform },
  authorize,
  openExternal: (url) => Utils.openExternal(url),
  pickFolder: (startingFolder) =>
    Utils.openFileDialog({
      ...(startingFolder === undefined ? {} : { startingFolder }),
      canChooseFiles: false,
      canChooseDirectory: true,
      allowsMultipleSelection: false,
    }),
  pickFiles: ({ startingFolder, extensions, multiple }) =>
    Utils.openFileDialog({
      ...(startingFolder === undefined ? {} : { startingFolder }),
      allowedFileTypes: extensions === undefined ? '*' : extensions.join(','),
      canChooseFiles: true,
      canChooseDirectory: false,
      allowsMultipleSelection: multiple,
    }),
})

// The Rust desktop logic runs in the bridge sidecar; the host owns its life.
const bridge = createBridge({
  executable: bridgeExecutable(import.meta.dir),
  cliExecutable: cliExecutable(import.meta.dir),
  connectorWorkspace: connectorWorkspace(import.meta.dir),
  desktopVersion: version,
  autostartName: appConfig.slug,
  appLauncher: appLauncher(),
  log: (line) => console.error(line),
})
bridge.start()
void reconcileConnectors(bridge, (line) => console.error(line))
registerBridgeServices({ services, bridge, authorize })
registerPickerServices({ services, bridge, authorize })
registerUpdateServices({
  services,
  authorize,
  updater: await createDesktopUpdater({
    release: releaseConfig,
    repository: RELEASE_REPOSITORY,
    renderer: appConfig.renderer,
    entryDirectory: import.meta.dir,
    dataDirectory,
    currentVersion: version,
    changelog,
    helperScript: UPDATE_HELPER,
    quit: () => Utils.quit(),
    log: (line) => console.error(line),
  }),
})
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
    bridge.stop()
    process.exit(2)
  }, 60_000)
  console.log(`${SMOKE_STAGE_PREFIX}host`)
}
const renderer = createRendererWatch()

const host = await startDesktopHostWithRetry({
  clientRoot,
  // Electrobun copies the client into the bundle, so its hashed assets never change.
  streamClientAssets: true,
  immutableClientAssets,
  portFile: join(dataDirectory, 'desktop-origin-port'),
  initialPort: appConfig.initialPort ?? undefined,
  title: appConfig.name,
  renderer: appConfig.renderer,
  platform: process.platform,
  principal: 'app-window',
  services,
  construct: (options) => new BrowserWindow(options),
  ...(smoke ? { onRequest: (kind: string) => renderer.observe(kind) } : {}),
})
host.window.on('close', () => bridge.stop())

if (smoke) {
  console.log(`${SMOKE_STAGE_PREFIX}window`)
  const passed = await runDesktopSmoke({
    bridge,
    expectedVersion: version,
    write: (line) => console.log(line),
  })
  // Reported for diagnosis only; the bridge reply is the smoke contract.
  const loaded = await renderer.wait(10_000)
  console.log(`${SMOKE_RENDERER_PREFIX}${loaded ? 'loaded' : 'not-seen'}`)
  host.stop()
  bridge.stop()
  process.exit(passed ? 0 : 1)
}
