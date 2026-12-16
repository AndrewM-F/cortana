/**
 * Launch smoke test for a dev or stable build: start the packaged
 * launcher with CORTANA_DESKTOP_SMOKE=1 and isolated user directories, wait
 * for the host to report that the bridge answered `desktop_info`
 * (src/bun/smoke.ts), and kill the whole process tree on exit or timeout.
 *
 * Linux needs a display: run it under `xvfb-run -a dbus-run-session --`.
 *
 * Usage: bun scripts/smoke.ts [--environment=dev|stable] [--timeout-ms=180000]
 */
import { runDesktopSmoke, runDesktopSmokeCli } from '../../../tools/host/desktop-smoke.mjs'
import { runSmokeDiscovery } from '../../../tools/host/desktop-smoke-discovery.mjs'
import {
  macInstallerOpenScript,
  resolveHostedMacBundle,
} from '../../../tools/host/mac-installer-handoff.mjs'
import { copyFileSync, mkdirSync, readdirSync, writeFileSync } from 'node:fs'
import { delimiter, join, resolve } from 'node:path'
import {
  SMOKE_ENV,
  SMOKE_RENDERER_PREFIX,
  SMOKE_RESULT_FILE_ENV,
  SMOKE_RESULT_PREFIX,
} from '../src/bun/smoke'

/** Electrobun's selected build directory, e.g. `stable-win-x64`. */
export function buildDirectoryName(
  platform: string,
  arch: string,
  environment: 'dev' | 'stable' = 'dev'
): string {
  const os =
    platform === 'darwin'
      ? 'macos'
      : platform === 'win32'
        ? 'win'
        : platform === 'linux'
          ? 'linux'
          : ''
  if (!os) throw new Error(`Unsupported smoke platform ${platform}`)
  return `${environment}-${os}-${arch}`
}

/** Every file below `directory`, depth first. */
export function listFiles(directory: string): string[] {
  const found: string[] = []
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name)
    if (entry.isDirectory()) found.push(...listFiles(path))
    else found.push(path)
  }
  return found
}

/** The single native launcher in a build tree. */
export function findLauncher(paths: readonly string[]): string {
  const launchers = paths.filter((path) => /(?:^|[\\/])launcher(?:\.exe)?$/i.test(path))
  if (launchers.length !== 1)
    throw new Error(`Expected one native launcher, found ${launchers.length}`)
  return launchers[0]!
}

/** The smoke verdict in the app's output: `pass`, `fail`, `timeout`, or undefined. */
export function smokeVerdict(output: string): string | undefined {
  for (const line of output.split(/\r?\n/)) {
    const index = line.indexOf(SMOKE_RESULT_PREFIX)
    if (index !== -1) return line.slice(index + SMOKE_RESULT_PREFIX.length).split(' ')[0]
  }
  return undefined
}

export function parseSmokeOptions(argv: readonly string[]): {
  environment: 'dev' | 'stable'
  timeoutMs: number
} {
  let timeoutMs = 180_000
  let environment: 'dev' | 'stable' = 'dev'
  for (const argument of argv) {
    const selectedEnvironment = /^--environment=(dev|stable)$/.exec(argument)
    if (selectedEnvironment) {
      environment = selectedEnvironment[1] as 'dev' | 'stable'
      continue
    }
    const match = /^--timeout-ms=(\d+)$/.exec(argument)
    if (!match) throw new Error(`Unknown argument: ${argument}`)
    timeoutMs = Number(match[1])
  }
  if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 1000 || timeoutMs > 600_000)
    throw new Error('--timeout-ms must be between 1000 and 600000')
  return { environment, timeoutMs }
}

async function main(signal?: AbortSignal) {
  const { environment, timeoutMs } = parseSmokeOptions(process.argv.slice(2))
  if (process.platform === 'linux' && !process.env.DISPLAY)
    throw new Error('The Linux smoke test needs a display; run it under xvfb-run')
  const packageRoot = resolve(import.meta.dir, '..')
  const buildDirectory = buildDirectoryName(process.platform, process.arch, environment)
  await runSmokeDiscovery({
    packageRoot,
    buildDirectory,
    environment,
    timeoutMs,
    signal,
    findLauncher,
    run: (launcher, timeout, reportToFile, childSignal) =>
      runSmoke(launcher, timeout, reportToFile, undefined, undefined, childSignal),
  })
}

/**
 * The stock macOS DMG extractor installs in place, then calls `open -n`.
 * Launch Services does not preserve the isolated HOME, receipt path, or stdio
 * of the GitHub smoke session. Intercept only that exact handoff and run the
 * real executable the installer just placed in the copied bundle. Do not
 * substitute a tarball or run a launcher outside that bundle.
 *
 * After a successful install the extractor keeps its progress window open
 * until the user presses Close, so on an unattended runner it never exits and
 * the smoke times out after the app has passed. Electrobun's own installer
 * tests set ELECTROBUN_INSTALLER_UI_AUTOCLOSE=1, which closes that window as
 * soon as installation completes; the handoff unsets it for the installed app.
 */
export function hostedMacInstallerHandoff(home: string, bundle: string) {
  const bin = join(home, 'hosted-installer-bin')
  mkdirSync(bin, { mode: 0o700 })
  const exitFile = join(home, 'installed-launch-exit')
  const extractor = join(home, 'original-extractor')
  copyFileSync(join(bundle, 'Contents', 'MacOS', 'launcher'), extractor)
  const open = join(bin, 'open')
  writeFileSync(open, macInstallerOpenScript, { mode: 0o700, flag: 'wx' })
  return {
    open,
    exitFile,
    env: {
      PATH: [bin, process.env.PATH ?? '/usr/bin:/bin'].join(delimiter),
      ELECTROBUN_INSTALLER_UI_AUTOCLOSE: '1',
      CORTANA_SMOKE_INSTALLER_BUNDLE: bundle,
      CORTANA_SMOKE_ORIGINAL_EXTRACTOR: extractor,
      CORTANA_SMOKE_INSTALLER_EXIT: exitFile,
    },
  }
}

export async function runHostedMacInstallerSmoke(
  bundle: string,
  timeoutMs: number,
  version: string,
  signal?: AbortSignal
) {
  if (process.platform !== 'darwin') throw new Error('Mac installer smoke requires macOS')
  const physical = await resolveHostedMacBundle(bundle, signal)
  const launcher = join(physical, 'Contents', 'MacOS', 'launcher')
  await runSmoke(launcher, timeoutMs, true, version, physical, signal)
}

export async function runSmoke(
  launcher: string,
  timeoutMs: number,
  reportToFile: boolean,
  expectedVersion?: string,
  hostedMacBundle?: string,
  signal?: AbortSignal
) {
  await runDesktopSmoke({
    launcher,
    timeoutMs,
    reportToFile,
    expectedVersion,
    hostedMacBundle,
    signal,
    smokeEnv: SMOKE_ENV,
    resultFileEnv: SMOKE_RESULT_FILE_ENV,
    resultPrefix: SMOKE_RESULT_PREFIX,
    rendererPrefix: SMOKE_RENDERER_PREFIX,
    verdict: smokeVerdict,
  })
}

if (import.meta.main) await runDesktopSmokeCli(main)
