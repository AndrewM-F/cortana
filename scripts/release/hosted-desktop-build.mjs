import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { constants, createReadStream, readFileSync } from 'node:fs'
import { copyFile, lstat, mkdir, mkdtemp, readdir, rename, rm, writeFile } from 'node:fs/promises'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const repository = 'AndrewM-F/cortana'
const positive = /^[1-9]\d{0,19}$/
export const platforms = {
  'linux-x64': ['linux', 'x64', 'Setup.tar.gz', 'tar.zst', 'AppImage', 'deb'],
  'linux-arm64': ['linux', 'arm64', 'Setup.tar.gz', 'tar.zst', 'AppImage', 'deb'],
  'macos-x64': ['darwin', 'x64', 'dmg', 'tar.zst'],
  'macos-arm64': ['darwin', 'arm64', 'dmg', 'tar.zst'],
  'windows-x64': ['win32', 'x64', 'Setup.zip', 'tar.zst', 'Setup.exe'],
}

export function hostedDesktopIdentity(env, host = process) {
  const tag = env.DESKTOP_RELEASE_TAG
  const sourceSha = env.DESKTOP_SOURCE_SHA
  const platform = env.DESKTOP_PLATFORM
  const target = Object.hasOwn(platforms, platform ?? '') && platforms[platform]
  if (
    env.GITHUB_ACTIONS !== 'true' ||
    env.GITHUB_EVENT_NAME !== 'workflow_dispatch' ||
    env.GITHUB_REPOSITORY !== repository ||
    !/^v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/.test(tag ?? '') ||
    tag.length > 63 ||
    !/^[a-f0-9]{40}$/.test(sourceSha ?? '') ||
    env.GITHUB_REF !== `refs/tags/${tag}` ||
    env.GITHUB_WORKFLOW_REF !==
      `${repository}/.github/workflows/desktop-release.yml@refs/tags/${tag}` ||
    env.GITHUB_SHA !== sourceSha ||
    !positive.test(env.DESKTOP_GITLAB_PIPELINE_ID ?? '') ||
    !positive.test(env.GITHUB_RUN_ID ?? '') ||
    !positive.test(env.GITHUB_RUN_ATTEMPT ?? '') ||
    !target ||
    target[0] !== host.platform ||
    target[1] !== host.arch
  )
    throw new Error('Expected an exact native Cortana desktop release dispatch')
  return {
    app: 'cortana',
    tag,
    sourceSha,
    platform,
    gitlabPipelineId: env.DESKTOP_GITLAB_PIPELINE_ID,
    githubRunId: env.GITHUB_RUN_ID,
    githubRunAttempt: env.GITHUB_RUN_ATTEMPT,
  }
}

function run(args, cwd, env, capture = false) {
  const result = spawnSync(args[0], args.slice(1), {
    cwd,
    env,
    encoding: 'utf8',
    stdio: capture ? ['ignore', 'pipe', 'inherit'] : 'inherit',
  })
  if (result.error || result.status !== 0) throw new Error(`Hosted desktop step failed: ${args[0]}`)
  return capture ? result.stdout.trim() : ''
}

export function assetNames(tag, platform) {
  return platforms[platform]
    .slice(2)
    .map((suffix) => `Cortana-${tag}-${platform}${suffix.startsWith('Setup') ? '-' : '.'}${suffix}`)
}

async function asset(directory, name) {
  const path = join(directory, name)
  const before = await lstat(path)
  if (!before.isFile() || before.size < 1 || before.size >= 2 ** 31)
    throw new Error('Invalid hosted desktop asset')
  const hash = createHash('sha256')
  let size = 0
  for await (const chunk of createReadStream(path)) {
    size += chunk.length
    if (size > before.size) throw new Error('Desktop asset grew during hashing')
    hash.update(chunk)
  }
  const after = await lstat(path)
  if (
    !after.isFile() ||
    size !== before.size ||
    after.size !== size ||
    after.ino !== before.ino ||
    after.mtimeMs !== before.mtimeMs ||
    after.ctimeMs !== before.ctimeMs
  )
    throw new Error('Desktop asset changed during hashing')
  return { name, size, sha256: hash.digest('hex') }
}

async function stageLinuxFormats({ id, root, appRoot, staged, version, env }) {
  const arch = id.platform === 'linux-arm64' ? 'arm64' : 'x64'
  const imageArch = arch === 'arm64' ? 'aarch64' : 'x86_64'
  const config = JSON.parse(
    readFileSync(join(root, 'packaging/linux-candidate', arch + '.json'), 'utf8')
  )
  const appConfig = JSON.parse(readFileSync(join(appRoot, 'release-config.json'), 'utf8'))
  if (config.schema !== 'linux-format-build-policy/v1' || config.renderer !== 'native')
    throw new Error('Unexpected Linux format build policy')
  const [, archiveName] = assetNames(id.tag, id.platform)
  const archive = await asset(staged, archiveName)
  const work = await mkdtemp(join(dirname(staged), 'cortana-linux-formats-'))
  try {
    const tool = join(work, 'appimagetool')
    const runtime = join(work, 'runtime')
    for (const [path, url] of [
      [
        tool,
        'https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-' +
          imageArch +
          '.AppImage',
      ],
      [
        runtime,
        'https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-' +
          imageArch,
      ],
    ]) {
      run(
        [
          'curl',
          '--disable',
          '--fail',
          '--silent',
          '--show-error',
          '--location',
          '--proto',
          '=https',
          '--proto-redir',
          '=https',
          '--max-time',
          '120',
          '--max-filesize',
          '20000000',
          '--output',
          path,
          url,
        ],
        root,
        env
      )
    }
    const { buildLinuxFormats } = await import(
      Bun.resolveSync('@adea-ai/app-framework-release-tools', appRoot)
    )
    const { extractPrivateLinuxBuildArchive } = await import(
      Bun.resolveSync('@adea-ai/app-framework/update-extraction', appRoot)
    )
    const sourceDateEpoch = Number(
      run(['git', 'show', '-s', '--format=%ct', 'HEAD'], root, env, true)
    )
    const output = join(work, 'output')
    const formats = await buildLinuxFormats(
      {
        architecture: arch,
        tag: id.tag,
        sourceSha: id.sourceSha,
        expectedSourceSha: id.sourceSha,
        sourceDateEpoch,
        archive: { path: join(staged, archive.name), sha256: archive.sha256 },
        tool: { path: tool, sha256: config.appimagetoolSha256 },
        runtime: { path: runtime, sha256: config.runtimeSha256 },
        privateCandidate: {
          appName: appConfig.appName,
          archiveName: archive.name,
          archiveSize: archive.size,
        },
        policy: config.policy,
        output,
      },
      {
        os: process.platform,
        arch: process.arch,
        inspectAppArchive: async () => {
          throw new Error('Requires bounded native archive extraction')
        },
        extractVerifiedAppArchive: async (copy, destination) => {
          const unpacked = await extractPrivateLinuxBuildArchive({
            archive: copy,
            directory: dirname(destination),
            platform: id.platform,
            renderer: 'native',
            appName: appConfig.appName,
            sidecars: appConfig.sidecars,
            version,
            asset: archive,
            maxCompressedBytes: 1024 ** 3,
            maxExpandedBytes: 8 * 1024 ** 3,
          })
          try {
            await rename(unpacked.payload, join(destination, config.policy.bundleRoot))
          } finally {
            await rm(unpacked.directory, { recursive: true, force: true })
          }
        },
        run: async (command, args, options) => {
          const binary =
            command === 'dpkg-deb'
              ? '/usr/bin/dpkg-deb'
              : command === 'appimagetool'
                ? options.executable
                : undefined
          if (!binary) throw new Error('Unexpected Linux package builder')
          run([binary, ...args], root, {
            PATH: '/usr/bin:/bin',
            HOME: work,
            TMPDIR: work,
            ...options.env,
          })
        },
      }
    )
    const expected = assetNames(id.tag, id.platform).slice(2)
    if (
      formats.releaseAuthorized !== false ||
      formats.artifacts.length !== expected.length ||
      expected.some((name) => !formats.artifacts.some((item) => item.name === name))
    )
      throw new Error('Linux packaging produced the wrong format pair')
    for (const name of expected) {
      await copyFile(join(output, name), join(staged, name), constants.COPYFILE_EXCL)
    }
  } finally {
    await rm(work, { recursive: true, force: true })
  }
}

const secretNames = [
  'ADEA_GITHUB_RELEASE_TOKEN',
  'GH_TOKEN',
  'GITHUB_TOKEN',
  'DESKTOP_UPDATE_SIGNING_KEY_B64',
  'CORTANA_ADDON_SIGNING_KEY_B64',
  'MACOS_SIGNING_P12_B64',
  'INTEL_VOICE_AGE_IDENTITY',
  'MACOS_NOTARY_TEAM_ID',
  'R2_ACCESS_KEY_ID',
  'R2_SECRET_ACCESS_KEY',
  'AWS_ACCESS_KEY_ID',
  'AWS_SECRET_ACCESS_KEY',
]

async function main() {
  const id = hostedDesktopIdentity(process.env)
  const root = fileURLToPath(new URL('../../', import.meta.url))
  if (secretNames.some((key) => process.env[key] !== undefined))
    throw new Error('Desktop build must not receive publication or signing credentials')
  const env = { ...process.env, GIT_TERMINAL_PROMPT: '0' }
  if (
    run(['git', 'rev-parse', 'HEAD'], root, env, true) !== id.sourceSha ||
    run(['git', 'status', '--porcelain', '--untracked-files=all'], root, env, true)
  )
    throw new Error('Desktop build source is not the clean admitted commit')
  const version = JSON.parse(readFileSync(join(root, 'apps/web/package.json'), 'utf8')).version
  if ('v' + version !== id.tag) throw new Error('Release tag does not match the source version')
  const envBuild = {
    ...env,
    RELEASE_TAG: id.tag,
    SOURCE_SHA: id.sourceSha,
    ADEA_APP_RENDERER: 'native',
    ADEA_APP_RELEASE_VERSION: version,
    ...(id.platform === 'macos-arm64' ? { CORTANA_MLX_PINNED_MACRO_APPROVAL: '1' } : {}),
  }
  if (!env.RUNNER_TEMP) throw new Error('Missing hosted temporary directory')
  const staged = resolve(env.RUNNER_TEMP, 'cortana-desktop')
  await mkdir(staged, { mode: 0o700 })
  const appRoot = join(root, 'apps/desktop-electrobun')
  // Electrobun fetches its paired Hutch once with no retry; cache it first, retrying transient
  // failures, under Node as Electrobun's own launcher runs it.
  run(
    ['node', join(root, 'scripts/release/provision-electrobun-hutch.mjs'), appRoot],
    root,
    envBuild
  )
  run(['bun', 'run', 'build:release'], appRoot, envBuild)
  run(['bun', 'run', 'release:stage-build', id.platform, staged], appRoot, envBuild)
  run(['bun', 'run', 'release:inspect', '--local', id.platform, staged], appRoot, envBuild)
  if (id.platform === 'windows-x64') {
    const cli = join(appRoot, 'node_modules/@adea-ai/app-framework-release-tools/dist/cli.js')
    run(
      [
        'bun',
        cli,
        'stage-windows-standalone',
        join(appRoot, 'release-config.json'),
        id.tag,
        staged,
      ],
      appRoot,
      envBuild
    )
  }
  if (id.platform.startsWith('linux-')) {
    await stageLinuxFormats({ id, root, appRoot, staged, version, env: envBuild })
  }
  const names = assetNames(id.tag, id.platform)
  const actual = await readdir(staged)
  if (actual.length !== names.length || actual.some((name) => !names.includes(name)))
    throw new Error('Unexpected hosted desktop staging inventory')
  const assets = await Promise.all(names.map((name) => asset(staged, name)))
  await writeFile(
    join(staged, 'desktop-build.json'),
    JSON.stringify({
      schema: 'adea/hosted-desktop-build/v1',
      ...id,
      releaseAuthorized: false,
      assets,
    }) + '\n',
    { flag: 'wx', mode: 0o600 }
  )
}

if (import.meta.main) await main()
