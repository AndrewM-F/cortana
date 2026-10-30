import { BrowserWindow, Utils } from 'electrobun/bun'
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'
import { readPackagedVersion } from '@adea-ai/app-framework/app-bundle'
import { startDesktopHostWithRetry } from '@adea-ai/app-framework/desktop-host'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import { registerNativeUtilities } from '@adea-ai/app-framework/native-utilities'
import {
  createDesktopUpdater,
  registerUpdateServices,
} from '@adea-ai/app-framework/desktop-updater'
import changelog from '../../../../CHANGELOG.md' with { type: 'text' }
import releaseConfig from '../../release-config.json' with { type: 'json' }
import { RELEASE_REPOSITORY, UPDATE_HELPER, appConfig } from '../app-config'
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
const dataDirectory = Utils.paths.userData
mkdirSync(dataDirectory, { recursive: true, mode: 0o700 })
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
  clientRoot: join(appDirectory, 'client'),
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
