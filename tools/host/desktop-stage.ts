import { access, chmod, copyFile, cp, mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { basename, join } from 'node:path'
import { Cause, Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.ts'
import {
  HostOperationFailure,
  hostNative,
  hostSync,
  runHostCli,
  runHostOperation,
} from './operation-effect.ts'
import { stageNativeRuntimeEffect } from './stage-native-runtime.ts'
import { importMlxWorkspaceEffect } from './mlx-handoff.ts'
import { hostedIntelVoiceInputsEffect } from './hosted-intel-voice.ts'
import { prepareBundledResourcesEffect } from './prepare-desktop-resources.ts'

type ArchivePin = { name: string; url: string; size_bytes: number; sha256: string }
type DesktopStageOptions = {
  repositoryRoot: string
  packageRoot: string
  release: boolean
  importStagedMlx: boolean
  mlxWorkspace?: string
  bridgeName: string
  cliName: string
  pin?: () => ArchivePin
  builtExecutable: (messages: string, name: string) => string
  recentChangelog: (text: string) => string
  updateHelperSource?: string
  stageUpdateHelper?: (path: string) => string
  stageNativeRuntime?: (path: string, signal: AbortSignal) => Promise<string>
  stageConnectors?: (signal: AbortSignal) => Promise<unknown>
  importMlxWorkspace?: (options: { root: string; workspace: string; sidecars: string }) => void
  stageVoice: (
    options: {
      mode: 'release' | 'development'
      intel: { appRoot: string; cacheDir: string } | undefined
    },
    signal: AbortSignal
  ) => Promise<{ status: string; reason?: string }>
  signal?: AbortSignal
  env?: NodeJS.ProcessEnv
}

function ownedPort<A>(
  operation: (signal: AbortSignal) => Promise<A>
): Effect.Effect<A, HostOperationFailure> {
  return Effect.callback(
    (resume: (effect: Effect.Effect<A, HostOperationFailure>) => void, signal) => {
      let pending
      try {
        pending = operation(signal)
      } catch (error) {
        resume(Effect.fail(new HostOperationFailure(error)))
        return
      }
      void pending.then(
        (value) => resume(Effect.succeed(value)),
        (error) => resume(Effect.fail(new HostOperationFailure(error)))
      )
      return Effect.promise(async () => {
        try {
          await pending
        } catch (error) {
          if (
            !(error instanceof Error) ||
            (error.name !== 'AbortError' &&
              ![
                'aborted',
                'Native runtime staging interrupted',
                'Host operation interrupted',
              ].includes(error.message))
          )
            throw error
        }
      })
    }
  )
}

function commandEffect(cmd: string[], failure: string, capture: boolean, env: NodeJS.ProcessEnv) {
  return Effect.gen(function* () {
    let stdout = ''
    const result = yield* runCiProcessEffect({
      command: cmd[0],
      args: cmd.slice(1),
      env,
      timeoutMs: Infinity,
      onChunk: (stream, chunk) => {
        if (stream === 'stdout' && capture) stdout += chunk
        else if (stream === 'stdout') process.stdout.write(chunk)
        else process.stderr.write(chunk)
      },
    })
    return yield* hostSync(() => {
      if (result.error) throw result.error
      if (result.code !== 0) throw new Error(failure)
      return stdout
    })
  })
}

function desktopStageEffect(options: DesktopStageOptions) {
  const { repositoryRoot, packageRoot, release } = options
  const webDist = join(repositoryRoot, 'apps/web/dist')
  const env = options.env ?? process.env
  const mlxWorkspace = options.mlxWorkspace ?? ''
  const { stageConnectors, stageNativeRuntime, stageUpdateHelper, updateHelperSource } = options
  const buildRoot = join(packageRoot, 'build')
  const clientDirectory = join(buildRoot, 'client')
  const sidecarDirectory = join(buildRoot, 'sidecars')
  const connectorDirectory = join(buildRoot, 'cortana-connectors')
  const build = (manifest: string, crate: string, name: string) =>
    Effect.gen(function* () {
      const messages = yield* commandEffect(
        [
          'cargo',
          'build',
          '--locked',
          '--message-format=json-render-diagnostics',
          '--manifest-path',
          manifest,
          '-p',
          crate,
          '--bin',
          name,
          ...(release ? ['--release'] : []),
        ],
        `${name} build failed`,
        true,
        env
      )
      return yield* hostSync(() => options.builtExecutable(messages, name))
    })
  return Effect.gen(function* () {
    if (options.importStagedMlx && !mlxWorkspace)
      return yield* hostSync(() => {
        throw new Error('Apple Silicon release requires the verified MLX workspace; no rebuild')
      })
    const exists = yield* hostNative(() => access(join(webDist, 'index.html'))).pipe(
      Effect.as(true),
      Effect.catch(() => Effect.succeed(false))
    )
    if (!exists)
      return yield* hostSync(() => {
        throw new Error('apps/web/dist is missing; run `bun run --cwd ../web build` first')
      })
    const [binaries] = yield* Effect.all(
      [
        Effect.all(
          [
            build(
              join(repositoryRoot, 'apps/desktop/core/Cargo.toml'),
              'cortana-desktop-core',
              options.bridgeName
            ),
            build(join(repositoryRoot, 'Cargo.toml'), 'cortana', options.cliName),
          ],
          { concurrency: 2 }
        ),
        stageConnectors
          ? ownedPort((signal) => stageConnectors(signal))
          : prepareBundledResourcesEffect(repositoryRoot).pipe(
              Effect.catchCause((cause) =>
                Cause.hasInterrupts(cause)
                  ? Effect.failCause(Cause.map(cause, (error) => new HostOperationFailure(error)))
                  : Effect.fail(
                      new HostOperationFailure(
                        new Error('connector workspace preparation failed', { cause })
                      )
                    )
              )
            ),
        Effect.gen(function* () {
          if (stageNativeRuntime)
            return yield* ownedPort((signal) =>
              stageNativeRuntime(join(buildRoot, 'native-runtimes'), signal)
            )
          const pin = yield* hostSync(() => {
            if (!options.pin) throw new Error('Missing native runtime pin')
            return options.pin()
          })
          return yield* stageNativeRuntimeEffect(join(buildRoot, 'native-runtimes'), pin)
        }),
      ],
      { concurrency: 3 }
    )
    const updateHelper = yield* Effect.gen(function* () {
      yield* hostNative(() => rm(clientDirectory, { recursive: true, force: true }))
      yield* hostNative(() => rm(sidecarDirectory, { recursive: true, force: true }))
      yield* hostNative(() => cp(webDist, clientDirectory, { recursive: true }))
      yield* hostNative(() => mkdir(buildRoot, { recursive: true }))
      const helper = stageUpdateHelper
        ? yield* hostSync(() => stageUpdateHelper(buildRoot))
        : join(buildRoot, 'update-helper.js')
      if (!stageUpdateHelper) {
        if (!updateHelperSource)
          return yield* hostSync(() => {
            throw new Error('Missing update helper source')
          })
        yield* hostNative(() => copyFile(updateHelperSource, helper))
      }
      const changelog = yield* hostNative(() =>
        readFile(join(repositoryRoot, 'CHANGELOG.md'), 'utf8')
      )
      const recent = yield* hostSync(() => options.recentChangelog(changelog))
      yield* hostNative(() => writeFile(join(buildRoot, 'CHANGELOG.md'), recent))
      yield* hostNative(() => mkdir(sidecarDirectory, { recursive: true }))
      for (const binary of binaries) {
        const staged = join(sidecarDirectory, basename(binary))
        yield* hostNative(() => copyFile(binary, staged))
        yield* hostNative(() => chmod(staged, 0o755))
      }
      return helper
    }).pipe(Effect.uninterruptible)
    if (options.importStagedMlx)
      yield* options.importMlxWorkspace
        ? hostSync(() =>
            options.importMlxWorkspace?.({
              root: repositoryRoot,
              workspace: mlxWorkspace,
              sidecars: sidecarDirectory,
            })
          )
        : importMlxWorkspaceEffect({
            root: repositoryRoot,
            workspace: mlxWorkspace,
            sidecars: sidecarDirectory,
          })
    else
      yield* commandEffect(
        [
          'node',
          join(repositoryRoot, 'scripts/release/stage-mlx-runtime.ts'),
          'build',
          repositoryRoot,
          sidecarDirectory,
        ],
        'MLX runtime preparation failed',
        false,
        env
      )
    const intel = yield* hostedIntelVoiceInputsEffect({ release, env })
    const voice = yield* ownedPort((signal) =>
      options.stageVoice({ intel, mode: release ? 'release' : 'development' }, signal)
    )
    yield* hostNative(() => mkdir(join(buildRoot, 'voice-helpers'), { recursive: true }))
    yield* Effect.sync(() => {
      console.log(`Voice helpers: ${voice.status}${'reason' in voice ? ` (${voice.reason})` : ''}`)
      console.log(
        `Staged ${clientDirectory}, ${sidecarDirectory}, ${connectorDirectory} and ${updateHelper}`
      )
    })
  })
}

export async function stageDesktop(options: DesktopStageOptions, signal = options.signal) {
  try {
    return await runHostOperation(desktopStageEffect(options), { signal })
  } catch (error) {
    if (signal?.aborted && error instanceof Error && error.message === 'Host operation interrupted')
      throw new Error('Desktop staging interrupted', { cause: error })
    throw error
  }
}

export function runDesktopStageCli(options: Omit<DesktopStageOptions, 'signal'>) {
  return runHostCli(async (signal) => {
    try {
      await stageDesktop(options, signal)
    } catch (error) {
      if (
        signal.aborted &&
        (!(error instanceof Error) || error.message !== 'Desktop staging interrupted')
      ) {
        console.error(error)
        process.exitCode = 1
        return
      }
      throw error
    }
  })
}
