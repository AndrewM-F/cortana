import { chmod, mkdtemp, readdir, rm } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { Effect } from 'effect'
import { assetNames, hostedDesktopIdentity } from './hosted-desktop-build.ts'
import { runCiProcessEffect } from './ci-process.ts'
import { hostNative, hostSync, runHostCli, runHostOperation } from './operation-effect.ts'

type PreviewOptions = {
  mode?: string
  launcher?: string
  launchVersion?: string
  env?: NodeJS.ProcessEnv
  platform?: NodeJS.Platform
  host?: { platform: string; arch: string }
  runProcess?: typeof runCiProcessEffect
  launch: (launcher: string, version: string, signal: AbortSignal) => Promise<void>
  launchMac: (bundle: string, version: string, signal: AbortSignal) => Promise<void>
  signal?: AbortSignal
}

function commandEffect(
  tool: string,
  args: string[],
  cwd: string | undefined,
  runProcess: typeof runCiProcessEffect
) {
  return Effect.gen(function* () {
    const result = yield* runProcess({
      command: tool,
      args,
      cwd,
      timeoutMs: 900_000,
      onChunk: (stream, chunk) =>
        (stream === 'stdout' ? process.stdout : process.stderr).write(chunk),
    })
    yield* hostSync(() => {
      if (result.error || result.timedOut || result.code !== 0)
        throw new Error(`Native preview check failed: ${tool}`)
    })
  })
}

/** The installer checks of one hosted build, without the process exit of the command line. */
export function previewEffect(options: PreviewOptions) {
  const env = options.env ?? process.env
  const platform = options.platform ?? process.platform
  const command = (tool: string, args: string[], cwd?: string) =>
    commandEffect(tool, args, cwd, options.runProcess ?? runCiProcessEffect)
  return Effect.gen(function* () {
    const identity = yield* hostSync(() => hostedDesktopIdentity(env, options.host))
    if (options.mode === '--launch') {
      if (
        !options.launcher ||
        !options.launchVersion ||
        env.DESKTOP_RELEASE_TAG !== 'v' + options.launchVersion
      )
        return yield* hostSync(() => {
          throw new Error('Invalid native preview launch')
        })
      yield* hostNative((signal) =>
        options.launch(options.launcher as string, options.launchVersion as string, signal)
      )
      return
    }
    const version = identity.tag.slice(1)
    const raw = yield* hostSync(() => resolve(env.RUNNER_TEMP as string, 'cortana-desktop'))
    const asset = (suffix: string) =>
      hostSync(() => {
        const name = assetNames(identity.tag, identity.platform).find((item: string) =>
          item.endsWith(suffix)
        )
        if (!name) throw new Error('Missing expected native preview artifact')
        return join(raw, name)
      })
    yield* Effect.scoped(
      Effect.gen(function* () {
        const tmp = yield* Effect.acquireRelease(
          hostNative(() => mkdtemp(join(env.RUNNER_TEMP as string, 'cortana-native-preview-'))),
          (directory) => Effect.promise(() => rm(directory, { recursive: true, force: true }))
        )
        if (platform === 'darwin') {
          const mount = join(tmp, 'disk')
          const dmg = yield* asset('.dmg')
          yield* Effect.acquireUseRelease(
            command('/usr/bin/hdiutil', [
              'attach',
              '-readonly',
              '-nobrowse',
              '-mountpoint',
              mount,
              dmg,
            ]),
            () =>
              Effect.gen(function* () {
                const bundles = (yield* hostNative(() =>
                  readdir(mount, { withFileTypes: true })
                )).filter((entry) => entry.isDirectory() && entry.name.endsWith('.app'))
                if (bundles.length !== 1 || !bundles[0])
                  return yield* hostSync(() => {
                    throw new Error('Expected one Cortana DMG bundle')
                  })
                const installed = join(tmp, 'Cortana.app')
                yield* command('/usr/bin/ditto', [join(mount, bundles[0].name), installed])
                yield* hostNative((signal) => options.launchMac(installed, version, signal))
              }),
            // The checks are over by now. macOS can still hold the read-only image for a moment.
            () =>
              command('/usr/bin/hdiutil', ['detach', mount]).pipe(
                Effect.catch(() => command('/usr/bin/hdiutil', ['detach', '-force', mount])),
                Effect.orDie
              )
          )
        } else if (platform === 'linux') {
          const launch = (file: string) =>
            command('bash', [
              'scripts/desktop/run-linux-desktop-smoke-session.sh',
              process.execPath,
              'scripts/release/hosted-preview-smoke.ts',
              '--launch',
              file,
              version,
            ])
          const image = yield* asset('.AppImage')
          yield* hostNative(() => chmod(image, 0o700))
          yield* command(image, ['--appimage-extract'], tmp)
          yield* launch(join(tmp, 'squashfs-root', 'AppRun'))
          const deb = yield* asset('.deb')
          yield* Effect.acquireUseRelease(
            command('sudo', ['dpkg', '--install', deb]),
            () => launch('/usr/bin/cortana-desktop'),
            () => command('sudo', ['dpkg', '--purge', 'cortana-desktop']).pipe(Effect.orDie)
          )
        } else if (platform === 'win32') {
          const installer = yield* asset('-Setup.exe')
          yield* command('pwsh', [
            '-NoProfile',
            '-NonInteractive',
            '-File',
            'scripts/desktop/windows-install-check.ps1',
            '-Step',
            'all',
            '-Installer',
            installer,
            '-ExpectVersion',
            version,
            '-HostedNativePreview',
            '-Evidence',
            join(tmp, 'windows-install-check.jsonl'),
          ])
        } else
          return yield* hostSync(() => {
            throw new Error('Unsupported preview platform')
          })
        yield* Effect.sync(() =>
          console.log('Native preview installer and application checks passed')
        )
      })
    )
  })
}

export function runHostedPreviewCli(options: PreviewOptions) {
  return runHostCli((signal) => runHostOperation(previewEffect({ ...options, signal }), { signal }))
}
