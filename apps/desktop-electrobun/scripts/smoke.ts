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
import { spawn, spawnSync } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { delimiter, dirname, join, resolve } from 'node:path'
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

/** Give the smoke profile a real native credential store under its own home. */
function prepareMacSmokeKeychain(home: string): void {
  // Security.framework writes the user domain preferences here. With no
  // Preferences directory, setting a default can succeed without persisting it.
  const preferences = join(home, 'Library', 'Preferences')
  const keychains = join(home, 'Library', 'Keychains')
  for (const directory of [preferences, keychains])
    mkdirSync(directory, { recursive: true, mode: 0o700 })

  const env = { ...process.env, HOME: home }
  const security = (args: string[]) =>
    spawnSync('/usr/bin/security', args, {
      env,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
      timeout: 5_000,
    })
  const defaultArgs = ['default-keychain', '-d', 'user']
  if (security(defaultArgs).status !== 1)
    throw new Error('Expected the macOS smoke profile to have no default Keychain')

  const keychain = join(keychains, 'cortana-smoke.keychain-db')
  const password = randomBytes(24).toString('hex')
  for (const args of [
    ['create-keychain', '-p', password, keychain],
    ['list-keychains', '-d', 'user', '-s', keychain],
    [...defaultArgs, '-s', keychain],
    ['unlock-keychain', '-p', password, keychain],
  ]) {
    if (security(args).status !== 0) throw new Error('Could not provision the macOS smoke Keychain')
  }
  const result = security(defaultArgs)
  if (result.status !== 0 || result.stdout.trim() !== `"${keychain}"`)
    throw new Error('The macOS smoke profile did not select its disposable Keychain')
}

function killTree(pid: number, home: string): void {
  if (process.platform === 'win32') {
    spawnSync('taskkill', ['/PID', String(pid), '/T', '/F'], { stdio: 'ignore', windowsHide: true })
    // Once the launcher has exited, /T no longer reaches its orphans: WebView2
    // helpers keep running from their user-data folder inside the smoke home.
    const pattern = `*${home.replaceAll("'", "''")}*`
    spawnSync(
      'powershell.exe',
      [
        '-NoProfile',
        '-NonInteractive',
        '-Command',
        `Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -like '${pattern}' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }`,
      ],
      { stdio: 'ignore', windowsHide: true }
    )
    return
  }
  // The launcher leads its own process group (detached), so this reaches the
  // Bun worker, the webview helpers and the bridge too.
  try {
    process.kill(-pid, 'SIGKILL')
  } catch {
    /* the group already exited */
  }
}

async function main() {
  const { environment, timeoutMs } = parseSmokeOptions(process.argv.slice(2))
  if (process.platform === 'linux' && !process.env.DISPLAY)
    throw new Error('The Linux smoke test needs a display; run it under xvfb-run')
  const packageRoot = resolve(import.meta.dir, '..')
  const buildDirectory = buildDirectoryName(process.platform, process.arch, environment)
  const mac = process.platform === 'darwin'
  const windows = process.platform === 'win32'
  const packagePayload =
    (mac || windows) && environment === 'stable'
      ? mkdtempSync(join(tmpdir(), 'cortana-stable-payload-'))
      : undefined
  const buildRoot = packagePayload ?? join(packageRoot, 'build', buildDirectory)
  try {
    if (packagePayload) {
      const filename = mac
        ? `${buildDirectory}-Cortana.app.tar.zst`
        : `${buildDirectory}-Cortana.tar.zst`
      const archive = join(packageRoot, 'artifacts', filename)
      let tarInput = archive
      if (mac) {
        // The stable build tree holds the self-extractor. It hands off through
        // Launch Services, which is unavailable in the test runner's session.
        tarInput = join(packagePayload, 'Cortana.tar')
        await Bun.write(tarInput, Bun.zstdDecompressSync(await Bun.file(archive).bytes()))
      }
      const systemTar = mac
        ? '/usr/bin/tar'
        : join(process.env.SystemRoot ?? 'C:\\Windows', 'System32', 'tar.exe')
      const extraction = spawnSync(systemTar, ['-xf', tarInput, '-C', packagePayload], {
        encoding: 'utf8',
        timeout: 120_000,
        windowsHide: true,
      })
      if (extraction.status !== 0) {
        throw new Error(`Could not extract ${archive}: ${extraction.error ?? extraction.stderr}`)
      }
    }
    let paths: string[]
    try {
      paths = listFiles(buildRoot)
    } catch {
      throw new Error(`Missing ${buildRoot}; build the ${environment} desktop payload first`)
    }
    await runSmoke(findLauncher(paths), timeoutMs, windows && packagePayload !== undefined)
  } finally {
    if (packagePayload) rmSync(packagePayload, { recursive: true, force: true, maxRetries: 20 })
  }
}

/** Query only the default's presence; never print its path or alter keychain state. */
function macDefaultKeychain(env: NodeJS.ProcessEnv): 'available' | 'unavailable' | 'inconclusive' {
  const result = spawnSync('/usr/bin/security', ['default-keychain', '-d', 'user'], {
    env,
    stdio: 'ignore',
    timeout: 2000,
  })
  if (result.error || result.status === null) return 'inconclusive'
  return result.status === 0 ? 'available' : 'unavailable'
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
  writeFileSync(
    open,
    `#!/bin/sh
set -eu
[ "$#" -eq 2 ] && [ "$1" = "-n" ] && [ "$2" = "$CORTANA_SMOKE_INSTALLER_BUNDLE" ] || exit 64
unset ELECTROBUN_INSTALLER_UI_AUTOCLOSE
cd "$2/Contents/MacOS"
[ -f launcher ] && [ ! -L launcher ] && [ -x launcher ] || exit 65
if /usr/bin/cmp -s "$CORTANA_SMOKE_ORIGINAL_EXTRACTOR" launcher; then exit 66; fi
code=0
./launcher || code=$?
printf '%s\\n' "$code" > "$CORTANA_SMOKE_INSTALLER_EXIT"
exit "$code"
`,
    { mode: 0o700, flag: 'wx' }
  )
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
  version: string
) {
  if (process.platform !== 'darwin') throw new Error('Mac installer smoke requires macOS')
  const physical = realpathSync(bundle)
  const launcher = join(physical, 'Contents', 'MacOS', 'launcher')
  await runSmoke(launcher, timeoutMs, true, version, physical)
}

export async function runSmoke(
  launcher: string,
  timeoutMs: number,
  reportToFile: boolean,
  expectedVersion?: string,
  hostedMacBundle?: string
) {
  const mac = process.platform === 'darwin'
  const home = mkdtempSync(
    join(mac ? realpathSync(tmpdir()) : tmpdir(), 'cortana-electrobun-smoke-')
  )
  if (mac) {
    try {
      prepareMacSmokeKeychain(home)
    } catch (error) {
      rmSync(home, { recursive: true, force: true })
      throw error
    }
  }
  // The stable Windows launcher deliberately starts its worker without inherited I/O.
  const resultFile = reportToFile ? join(home, 'desktop-smoke-result.txt') : undefined
  for (const directory of ['local', 'roaming', 'data', 'config', 'cache'])
    mkdirSync(join(home, directory), { recursive: true })
  let handoff: ReturnType<typeof hostedMacInstallerHandoff> | undefined
  try {
    if (hostedMacBundle) handoff = hostedMacInstallerHandoff(home, hostedMacBundle)
  } catch (error) {
    rmSync(home, { recursive: true, force: true })
    throw error
  }
  const env = {
    ...process.env,
    ...handoff?.env,
    [SMOKE_ENV]: '1',
    [SMOKE_RESULT_FILE_ENV]: resultFile,
    HOME: home,
    USERPROFILE: home,
    LOCALAPPDATA: join(home, 'local'),
    APPDATA: join(home, 'roaming'),
    XDG_DATA_HOME: join(home, 'data'),
    XDG_CONFIG_HOME: join(home, 'config'),
    XDG_CACHE_HOME: join(home, 'cache'),
    CORTANA_CONFIG: join(home, 'config', 'cortana', 'config.toml'),
  }
  if (process.platform === 'darwin') {
    // A scratch HOME does not guarantee that the per-user login keychain exists.
    const runner = macDefaultKeychain(process.env)
    const scratch = macDefaultKeychain(env)
    console.log(`macOS smoke default user keychain: runner=${runner} scratch=${scratch}`)
  }
  console.log(`Launching ${launcher} (timeout ${timeoutMs} ms)`)
  const child = spawn(launcher, [], {
    cwd: dirname(launcher),
    detached: process.platform !== 'win32',
    windowsHide: false,
    stdio: ['ignore', 'pipe', 'pipe'],
    env,
  })
  let output = ''
  const capture = (stream: NodeJS.ReadableStream, sink: NodeJS.WriteStream) =>
    stream.on('data', (chunk: Buffer) => {
      const text = chunk.toString('utf8')
      if (output.length < 4 * 1024 * 1024) output += text
      sink.write(text)
    })
  capture(child.stdout!, process.stdout)
  capture(child.stderr!, process.stderr)

  let timedOut = false
  const exit = new Promise<{ code: number | null; signal: NodeJS.Signals | null }>((done) => {
    // The extractor can exit while its installed launcher still owns the stdio pipes.
    child.on(handoff ? 'close' : 'exit', (code, signal) => done({ code, signal }))
    child.on('error', (error) => {
      output += `\nspawn failed: ${String(error)}`
      done({ code: null, signal: null })
    })
  })
  const timer = setTimeout(() => {
    timedOut = true
    if (child.pid) killTree(child.pid, home)
  }, timeoutMs)
  let result: { code: number | null; signal: NodeJS.Signals | null }
  let installedExit: string | undefined
  try {
    result = await exit
    if (handoff && existsSync(handoff.exitFile))
      installedExit = readFileSync(handoff.exitFile, 'utf8').trim()
    if (resultFile && existsSync(resultFile)) {
      const report = readFileSync(resultFile, 'utf8')
      output += `\n${report}`
      process.stdout.write(report)
    }
  } finally {
    clearTimeout(timer)
    // The launcher can exit before its children; never leave them behind.
    if (child.pid) killTree(child.pid, home)
    rmSync(home, { recursive: true, force: true, maxRetries: 20, retryDelay: 500 })
  }
  const verdict = smokeVerdict(output)
  if (timedOut) throw new Error(`Smoke test timed out after ${timeoutMs} ms (verdict: ${verdict})`)
  if (handoff && installedExit !== '0')
    throw new Error('The macOS installer did not complete the exact installed-app handoff')
  if (verdict !== 'pass')
    throw new Error(
      `The app did not report a passing smoke result (verdict: ${verdict}, exit ${result.code ?? result.signal})`
    )
  if (result.code !== 0)
    throw new Error(`The app reported a pass but exited with ${result.code ?? result.signal}`)
  if (expectedVersion !== undefined) {
    const lines = output.split(/\r?\n/)
    const receipt = lines.find((line) => line.startsWith(SMOKE_RESULT_PREFIX + 'pass '))
    const actual = receipt && JSON.parse(receipt.slice((SMOKE_RESULT_PREFIX + 'pass ').length))
    if (
      actual?.desktop_version !== expectedVersion ||
      !lines.includes(SMOKE_RENDERER_PREFIX + 'loaded')
    )
      throw new Error('Installed release did not load its renderer and report the exact version')
  }
  console.log('Electrobun launch smoke passed: the bridge answered desktop_info')
}

if (import.meta.main) await main()
