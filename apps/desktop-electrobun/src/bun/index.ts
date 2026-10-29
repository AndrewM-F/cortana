import { BrowserWindow, Utils } from 'electrobun/bun'
import { mkdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { startDesktopHostWithRetry } from '@adea-ai/app-framework/desktop-host'
import { createServiceRegistry } from '@adea-ai/app-framework/service-registry'
import { registerNativeUtilities } from '@adea-ai/app-framework/native-utilities'
import { appConfig } from '../app-config'
import { createBridgeProcess } from './bridge'
import { bridgeBinaryPath } from './bridge-binary'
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
const version = JSON.parse(
  readFileSync(join(import.meta.dir, '..', '..', 'version.json'), 'utf8')
).version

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
})

// The Rust desktop logic runs in the bridge process; the host owns its life.
const bridge = createBridgeProcess({
  command: [bridgeBinaryPath(appDirectory), '--desktop-version', version],
  log: (line) => console.error(line),
})
bridge.start()
process.on('exit', () => bridge.stop())
registerBridgeServices({ services, bridge, authorize })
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
