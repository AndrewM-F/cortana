// This exact candidate check runs only in an admitted, disposable GitHub runner VM.
import { spawnSync } from 'node:child_process'
import { chmodSync, mkdtempSync, readdirSync, rmSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { findLauncher, listFiles, runSmoke } from '../../apps/desktop-electrobun/scripts/smoke'
import { assetNames, hostedDesktopIdentity } from './hosted-desktop-build.mjs'

function command(tool: string, args: string[], overrides: { cwd?: string } = {}) {
  const result = spawnSync(tool, args, {
    ...overrides,
    stdio: 'inherit',
    timeout: 900_000,
    windowsHide: false,
  })
  if (result.error || result.status !== 0) throw new Error(`Native preview check failed: ${tool}`)
}

const [mode, launcher, launchVersion] = process.argv.slice(2)
if (mode === '--launch') {
  hostedDesktopIdentity(process.env)
  if (!launcher || !launchVersion || process.env.DESKTOP_RELEASE_TAG !== 'v' + launchVersion)
    throw new Error('Invalid native preview launch')
  await runSmoke(launcher, 180_000, false, launchVersion)
} else {
  const identity = hostedDesktopIdentity(process.env)
  const version = identity.tag.slice(1)
  const raw = resolve(process.env.RUNNER_TEMP!, 'cortana-desktop')
  const tmp = mkdtempSync(join(process.env.RUNNER_TEMP!, 'cortana-native-preview-'))
  const asset = (suffix: string) => {
    const name = assetNames(identity.tag, identity.platform).find((assetName: string) =>
      assetName.endsWith(suffix)
    )
    if (!name) throw new Error('Missing expected native preview artifact')
    return join(raw, name)
  }
  try {
    if (process.platform === 'darwin') {
      const mount = join(tmp, 'disk')
      command('/usr/bin/hdiutil', [
        'attach',
        '-readonly',
        '-nobrowse',
        '-mountpoint',
        mount,
        asset('.dmg'),
      ])
      try {
        const bundles = readdirSync(mount, { withFileTypes: true }).filter(
          (entry) => entry.isDirectory() && entry.name.endsWith('.app')
        )
        if (bundles.length !== 1 || !bundles[0]) throw new Error('Expected one Cortana DMG bundle')
        const installed = join(tmp, 'Cortana.app')
        command('/usr/bin/ditto', [join(mount, bundles[0].name), installed])
        await runSmoke(
          findLauncher(listFiles(installed + '/Contents/MacOS')),
          180_000,
          false,
          version
        )
      } finally {
        command('/usr/bin/hdiutil', ['detach', mount])
      }
    } else if (process.platform === 'linux') {
      const launch = (file: string) =>
        command('bash', [
          'scripts/desktop/run-linux-desktop-smoke-session.sh',
          process.execPath,
          'scripts/release/hosted-preview-smoke.ts',
          '--launch',
          file,
          version,
        ])
      const image = asset('.AppImage')
      chmodSync(image, 0o700)
      command(image, ['--appimage-extract'], { cwd: tmp })
      launch(join(tmp, 'squashfs-root', 'AppRun'))
      command('sudo', ['dpkg', '--install', asset('.deb')])
      try {
        launch('/usr/bin/cortana-desktop')
      } finally {
        command('sudo', ['dpkg', '--purge', 'cortana-desktop'])
      }
    } else if (process.platform === 'win32') {
      command('pwsh', [
        '-NoProfile',
        '-NonInteractive',
        '-File',
        'scripts/desktop/windows-install-check.ps1',
        '-Step',
        'all',
        '-Installer',
        asset('-Setup.exe'),
        '-ExpectVersion',
        version,
        '-HostedNativePreview',
        '-Evidence',
        join(tmp, 'windows-install-check.jsonl'),
      ])
    } else {
      throw new Error('Unsupported preview platform')
    }
    console.log('Native preview installer and application checks passed')
  } finally {
    rmSync(tmp, { recursive: true, force: true })
  }
}
