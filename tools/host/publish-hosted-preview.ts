import { spawn } from 'node:child_process'
import { createHash, createPrivateKey } from 'node:crypto'
import { constants } from 'node:fs'
import { lstat, mkdir, mkdtemp, open, readdir, realpath, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { discoveryPolicies } from '@adea-ai/app-framework/release-config'
import {
  configuredSigningKey,
  signDiscoveryDescriptors,
} from '@adea-ai/app-framework/release-descriptor-staging'
import { Effect } from 'effect'
import { verifySignedModelCatalogFileEffect } from './check-model-catalog.ts'
import { mirrorPublishEffect } from './github-installer-publish.ts'
import { r2Store } from '../../scripts/release/github-daily-feed.ts'
import { advanceGithubDailyEffect, publicFeedEffect } from './github-daily-feed.ts'
import { feed, repository } from '../../scripts/release/github-installer-plan.ts'
import { assetNames, platforms } from '../../scripts/release/hosted-desktop-build.ts'
import { hostIo, hostNative, hostResource, hostSync, runHostOperation } from './operation-effect.ts'
import { groupHasLiveMembersEffect } from './process-group.ts'
import { publicationJson, publicationReader, withPublicationResponse } from './publication-http.ts'
import type { InstallerAsset } from '../../scripts/release/github-installer-plan.ts'
import type { HostedDesktopPlatform } from '../../scripts/release/hosted-desktop-build.ts'
import type { PublicationFetch } from './publication-http.ts'
import type { KeyObject } from 'node:crypto'

type PreviewIdentity = {
  tag: string
  sourceSha: string
  workflowSha: string
  runId: string
  runAttempt: number
}
type PreviewAdmission = {
  schema: string
  app: string
  projectId: number
  tag: string
  sourceSha: string
  pipelineId: number
  jobId: number
  qualification: string
  qualificationPipelineId: number
  releasePolicy: string
  artifactRecipient: string
}
type IntakeReceipt = {
  schema: string
  app: string
  tag: string
  sourceSha: string
  gitlabPipelineId: number
  gitlabAdmissionJobId: number
  githubRunId: number
  githubRunAttempt: number
  releaseAuthorized: boolean
  artifacts: Record<string, { id: number; jobId: number; size: number; digest: string }>
  assets: InstallerAsset[]
}
type ReleaseConfiguration = {
  releaseSigningKeys: Record<string, string>
  repository: string
  [key: string]: unknown
}
const project = 88668306
const root = fileURLToPath(new URL('../../', import.meta.url))
const sha = /^[0-9a-f]{40}$/
const digestPattern = /^[0-9a-f]{64}$/
const tagPattern = /^v(?:0|[1-9][0-9]{0,9})\.(?:0|[1-9][0-9]{0,9})\.(?:0|[1-9][0-9]{0,9})$/
const positive = (value: unknown) => Number.isSafeInteger(value) && (value as number) > 0
const require: (test: unknown, message: string) => asserts test = (test, message): asserts test => {
  if (!test) throw new Error(message)
}
const launchPlatforms = Object.keys(platforms).toSorted() as HostedDesktopPlatform[]

function measureEffect(path: string, limit: number) {
  return hostResource(
    hostNative(() => open(path, constants.O_RDONLY | constants.O_NOFOLLOW)),
    (file) =>
      Effect.gen(function* () {
        const before = yield* hostNative(() => file.stat())
        require(before.isFile() && before.size > 0 && before.size <= limit, 'Unsafe preview asset')
        const hash = createHash('sha256')
        let size = 0
        const chunks = yield* Effect.acquireRelease(
          hostSync(() => file.createReadStream({ autoClose: false })[Symbol.asyncIterator]()),
          (iterator) =>
            Effect.promise(() => Promise.resolve(iterator.return?.())).pipe(Effect.asVoid)
        )
        for (;;) {
          const next = yield* hostNative(() => chunks.next())
          if (next.done) break
          const chunk = next.value
          size += chunk.length
          require(size <= limit, 'Preview asset exceeded its byte limit')
          hash.update(chunk)
        }
        const after = yield* hostNative(() => file.stat())
        require(after.size === size &&
          size === before.size &&
          after.mtimeMs === before.mtimeMs &&
          after.ctimeMs === before.ctimeMs, 'Preview asset changed while hashing')
        return { size, sha256: hash.digest('hex') }
      }).pipe(Effect.scoped),
    (file) => Effect.promise(() => file.close())
  )
}

function smallJsonEffect(path: string) {
  return Effect.gen(function* () {
    const state = yield* hostNative(() => lstat(path))
    require(state.isFile() &&
      state.size > 0 &&
      state.size <= 128 * 1024, 'Invalid release evidence file')
    return yield* hostResource(
      hostNative(() => open(path, constants.O_RDONLY | constants.O_NOFOLLOW)),
      (file) =>
        Effect.gen(function* () {
          const bytes = Buffer.alloc(128 * 1024 + 1)
          const { bytesRead } = yield* hostNative(() => file.read(bytes, 0, bytes.length, 0))
          require(bytesRead === state.size, 'Release evidence changed during read')
          return JSON.parse(bytes.subarray(0, bytesRead).toString('utf8')) as unknown
        }),
      (file) => Effect.promise(() => file.close())
    )
  })
}

export function admitPreview({
  env,
  receipt,
  admission,
}: {
  env: NodeJS.ProcessEnv
  receipt: IntakeReceipt
  admission: PreviewAdmission
}) {
  const tag = env.CI_COMMIT_TAG
  const source = env.CI_COMMIT_SHA
  const pipeline = Number(env.CI_PIPELINE_ID)
  require(env.GITLAB_CI === 'true' &&
    env.CI_PROJECT_ID === String(project) &&
    env.CI_JOB_NAME === 'desktop-github-publish' &&
    env.DESKTOP_GITHUB_UNSIGNED_PREVIEW === '1' &&
    env.DESKTOP_GITHUB_RELEASE_ENABLED === '1' &&
    env.CI_COMMIT_REF_PROTECTED === 'true' &&
    env.DESKTOP_RELEASE_DRY_RUN !== '1' &&
    !env.SHADOW_EXPECTED_SHA &&
    env.ADEA_QUALIFICATION !== '1' &&
    tagPattern.test(tag ?? '') &&
    sha.test(source ?? '') &&
    positive(pipeline) &&
    String(pipeline) ===
      env.CI_PIPELINE_ID, 'Requires the protected Cortana preview publication tag job')
  require(admission?.schema === 'adea/hosted-desktop-admission/v1' &&
    admission.app === 'cortana' &&
    admission.projectId === project &&
    admission.tag === tag &&
    admission.sourceSha === source &&
    admission.pipelineId === pipeline &&
    positive(admission.jobId) &&
    admission.qualification === 'passed' &&
    positive(admission.qualificationPipelineId) &&
    admission.releasePolicy === 'github-unsigned-preview' &&
    !Object.hasOwn(admission, 'previewExpiresAt') &&
    /^age1pq1[023456789acdefghjklmnpqrstuvwxyz]{1952}$/.test(
      admission.artifactRecipient ?? ''
    ), 'Missing exact Cortana preview admission')
  require(receipt?.schema === 'adea/hosted-desktop-intake/v1' &&
    receipt.app === 'cortana' &&
    receipt.tag === tag &&
    receipt.sourceSha === source &&
    receipt.gitlabPipelineId === pipeline &&
    receipt.gitlabAdmissionJobId === admission.jobId &&
    positive(receipt.githubRunId) &&
    // Intake accepts a second attempt only after GitHub lost a hosted runner in the first.
    (receipt.githubRunAttempt === 1 || receipt.githubRunAttempt === 2) &&
    receipt.releaseAuthorized === false &&
    JSON.stringify(Object.keys(receipt.artifacts ?? {}).toSorted()) ===
      JSON.stringify(launchPlatforms), 'Hosted intake is not the exact five-platform cohort')
  const ids = new Set(),
    jobs = new Set()
  for (const artifact of Object.values(receipt.artifacts)) {
    require(positive(artifact?.id) &&
      positive(artifact?.jobId) &&
      positive(artifact?.size) &&
      /^sha256:[0-9a-f]{64}$/.test(artifact?.digest ?? '') &&
      !ids.has(artifact.id) &&
      !jobs.has(artifact.jobId), 'Unexpected hosted artifact lineage')
    ids.add(artifact.id)
    jobs.add(artifact.jobId)
  }
  const expected = new Set(launchPlatforms.flatMap((platform) => assetNames(tag, platform)))
  require(Array.isArray(receipt.assets) &&
    receipt.assets.length === expected.size, 'Incomplete preview assets')
  for (const asset of receipt.assets) {
    require(expected.delete(asset?.name) &&
      positive(asset.size) &&
      asset.size < 2 ** 31 &&
      digestPattern.test(asset.sha256 ?? ''), 'Unexpected preview asset')
  }
  return {
    tag: tag as string,
    sourceSha: source as string,
    workflowSha: source as string,
    runId: String(receipt.githubRunId),
    runAttempt: receipt.githubRunAttempt,
  }
}

export function previewDescriptors({
  config,
  assets,
  identity,
  privateKey,
}: {
  config: ReleaseConfiguration
  assets: InstallerAsset[]
  identity: PreviewIdentity
  privateKey: KeyObject
}) {
  const keys = Object.keys(config.releaseSigningKeys)
  require(keys.length === 1, 'Requires one configured release signing key')
  const policies = discoveryPolicies(config, identity.tag).filter(
    (policy) => policy.channel === 'daily'
  )
  require(JSON.stringify(policies.map((policy) => policy.platform).toSorted()) ===
    JSON.stringify(launchPlatforms), 'Missing exact five-platform preview descriptor policies')
  return signDiscoveryDescriptors({
    policies,
    assets: assets.map(({ name, size, sha256 }) => ({ name, size, digest: 'sha256:' + sha256 })),
    identity,
    repository: config.repository,
    feed,
    keyId: keys[0],
    publicKey: configuredSigningKey(config, keys[0], privateKey),
    privateKey,
  })
}

export function commandEffect(
  label: string,
  tool: string,
  args: string[],
  env: NodeJS.ProcessEnv,
  maxBuffer: number,
  input?: Buffer
) {
  return hostNative(
    (signal) =>
      new Promise((resolve, reject) => {
        const child = spawn(tool, args, {
          cwd: root,
          env,
          detached: true,
          stdio: ['pipe', 'pipe', 'pipe'],
        })
        const stdout: Buffer[] = []
        let stdoutSize = 0,
          stderrSize = 0
        let failure: string | undefined
        let escalation: NodeJS.Timeout | undefined
        let closed = false
        let forced = false
        let checking = false
        let settled = false
        let exitCode: number | null = null
        const finish = () => {
          if (settled) return
          settled = true
          clearTimeout(deadline)
          if (escalation) clearTimeout(escalation)
          signal.removeEventListener('abort', abort)
          if (failure || exitCode !== 0)
            reject(new Error(`Cortana preview ${label} failed (${failure ?? `exit ${exitCode}`})`))
          else resolve(Buffer.concat(stdout))
        }
        const kill = (kind: NodeJS.Signals) => {
          if (!child.pid) return
          try {
            process.kill(-child.pid, kind)
          } catch (error) {
            if ((error as NodeJS.ErrnoException).code !== 'ESRCH') child.kill(kind)
          }
        }
        const waitForGroup = async () => {
          if (!closed || checking || settled) return
          checking = true
          const exists = child.pid
            ? await Effect.runPromise(groupHasLiveMembersEffect(child.pid))
            : false
          checking = false
          if (settled) return
          if (!failure && exists) stop('left child processes')
          if (!failure || !exists) return finish()
          if (forced) escalation = setTimeout(() => void waitForGroup(), 20)
        }
        const stop = (why: string) => {
          if (failure) return
          failure = why
          kill('SIGTERM')
          escalation = setTimeout(() => {
            kill('SIGKILL')
            escalation = undefined
            forced = true
            void waitForGroup()
          }, 2000)
        }
        const deadline = setTimeout(() => stop('timed out'), 900_000)
        const abort = () => stop('interrupted')
        signal.addEventListener('abort', abort, { once: true })
        if (signal.aborted) abort()
        child.stdout.on('data', (chunk: Buffer) => {
          stdoutSize += chunk.length
          if (stdoutSize > maxBuffer) stop('output limit exceeded')
          else stdout.push(chunk)
        })
        child.stderr.on('data', (chunk: Buffer) => {
          stderrSize += chunk.length
          if (stderrSize > maxBuffer) stop('output limit exceeded')
        })
        child.stdin.on('error', () => {})
        child.on('error', () => {
          stop('could not run')
        })
        child.on('close', (code) => {
          closed = true
          exitCode = code
          // Descendants can close their inherited pipes and outlive the leader. Keep the
          // escalation timer until the entire group has had the forced-stop signal.
          void waitForGroup()
        })
        child.stdin.end(input)
      }) as Promise<Buffer>
  )
}
const runtimeZstd = {
  // Debian Trixie's protected publisher image has GNU tar but not its zstd executable.
  url: 'https://security.debian.org/debian-security/pool/updates/main/libz/libzstd/zstd_1.5.7%2Bdfsg-1%2Bdeb13u1_amd64.deb',
  size: 756596,
  digest: 'eec2690bbe69b317ae9adda028e87e44b60e11b39aeca44b83e325a765cc4a0a',
}

function verifyIntakeEffect(directory: string, assets: InstallerAsset[]) {
  return Effect.gen(function* () {
    const state = yield* hostNative(() => lstat(directory))
    require(state.isDirectory() && (state.mode & 0o077) === 0, 'Intake must be a private directory')
    const expected = new Set(['hosted-intake.json', ...assets.map((asset) => asset.name)])
    const rows = yield* hostNative(() => readdir(directory))
    require(rows.length === expected.size &&
      rows.every((name) => expected.has(name)), 'Unexpected intake inventory')
    for (const asset of assets) {
      const actual = yield* measureEffect(join(directory, asset.name), asset.size)
      require(actual.size === asset.size &&
        actual.sha256 === asset.sha256, 'Intake byte integrity mismatch')
    }
  })
}
export function verifyIntake(directory: string, assets: InstallerAsset[]) {
  return runHostOperation(verifyIntakeEffect(directory, assets))
}

function stageRuntimeMetadataEffect(
  staged: string,
  directory: string,
  identity: PreviewIdentity,
  env: NodeJS.ProcessEnv
) {
  return Effect.gen(function* () {
    const protectedEnv = Object.fromEntries(
      ['PATH', 'HOME', 'CARGO_HOME', 'RUSTUP_HOME', 'RUSTUP_TOOLCHAIN', 'CARGO_TARGET_DIR'].flatMap(
        (key) => (env[key] === undefined ? [] : [[key, env[key]]])
      )
    )
    require(typeof env.CORTANA_ADDON_SIGNING_KEY_B64 === 'string' &&
      env.CORTANA_ADDON_SIGNING_KEY_B64.length > 0, 'Missing protected Runtime signing key')
    const signerEnv = {
      ...protectedEnv,
      CORTANA_ADDON_SIGNING_KEY: Buffer.from(env.CORTANA_ADDON_SIGNING_KEY_B64, 'base64').toString(
        'utf8'
      ),
    }
    const archiveEnv = yield* stageRuntimeArchiveToolEffect(staged, protectedEnv)
    const keyConfig = join(root, 'packaging/app-library/signing-key.json')
    const target = join(staged, 'verified-signer-target')
    yield* commandEffect(
      'Runtime signer build',
      'cargo',
      [
        'build',
        '--locked',
        '--quiet',
        '-p',
        'cortana-core',
        '--bin',
        'sign-addon-manifest',
        '--bin',
        'sign-model-catalog',
        '--target-dir',
        target,
      ],
      protectedEnv,
      1024 * 1024
    )
    const cargo = (binary: string, args: string[]) =>
      commandEffect(
        binary,
        join(target, 'debug', binary),
        [keyConfig, ...args],
        signerEnv,
        1024 * 1024
      )
    const names = []
    for (const platform of launchPlatforms) {
      const windows = platform === 'windows-x64'
      const archiveName = assetNames(identity.tag, platform)[1]
      const archive = join(directory, archiveName)
      const entries = (yield* commandEffect(
        `Runtime archive listing (${platform})`,
        '/usr/bin/tar',
        ['--zstd', '-tf', archive],
        archiveEnv,
        4 * 1024 * 1024
      ))
        .toString('utf8')
        .split('\n')
        .filter((name) => /(?:^|\/)sidecars\/cortana(?:\.exe)?$/.test(name))
      require(entries.length === 1 &&
        entries[0].endsWith(windows ? '/cortana.exe' : '/cortana') &&
        /^(?:\.\/)?[A-Za-z0-9][A-Za-z0-9 ./_-]*$/.test(entries[0]) &&
        !entries[0]
          .split('/')
          .includes('..'), 'Missing unique Runtime binary in admitted app archive')
      const name = `cortana-addon-${identity.tag}-${platform}${windows ? '.exe' : ''}`
      const artifact = join(staged, name)
      const runtime = yield* commandEffect(
        `Runtime archive extraction (${platform})`,
        '/usr/bin/tar',
        ['--zstd', '-xOf', archive, '--', entries[0]],
        archiveEnv,
        256 * 1024 * 1024
      )
      require(runtime.length > 0, 'Empty Cortana Runtime payload')
      yield* hostNative(() => writeFile(artifact, runtime, { flag: 'wx', mode: 0o600 }))
      yield* cargo('sign-addon-manifest', [
        artifact,
        identity.tag.slice(1),
        artifact + '.addon.json',
      ])
      names.push(name, name + '.addon.json')
    }
    const catalog = 'model-catalog-v1.json'
    const output = join(staged, catalog)
    yield* cargo('sign-model-catalog', [join(root, 'packaging/models/catalog-v1.json'), output])
    yield* verifySignedModelCatalogFileEffect(output)
    names.push(catalog)
    return names
  })
}

function hostedPreviewPublicationEffect(args: string[], env: NodeJS.ProcessEnv) {
  return Effect.gen(function* () {
    require(process.platform === 'linux' &&
      args.length === 2, 'Expected protected Linux publication and exact intake/admission paths')
    const [directory, approvalPath] = args
    const receipt = (yield* smallJsonEffect(join(directory, 'hosted-intake.json'))) as IntakeReceipt
    const admission = (yield* smallJsonEffect(approvalPath)) as PreviewAdmission
    const authorize = () => admitPreview({ env, receipt, admission })
    const identity = authorize()
    // The controller's protected job must validate the ordinary fleet before delivering
    // the receipt; bind that exact admission independently to this protected checkout.
    const checkout = yield* commandEffect(
      'checkout revision check',
      'git',
      ['rev-parse', 'HEAD'],
      { PATH: env.PATH },
      4096
    )
    require(checkout.toString().trim() ===
      identity.sourceSha, 'Preview publication checkout does not match admission')
    // Independently follow the exact protected tag, pipeline and required job
    // in GitLab before any signing. No credential is needed for this metadata.
    const publicAdmissionBytes = yield* commandEffect(
      'anonymous GitLab admission check',
      'python3',
      [
        '-c',
        [
          'import json, sys',
          'sys.path.insert(0, sys.argv[1])',
          'from cortana_admission import Candidate, admitted_recipient, read_json',
          'candidate = Candidate("cortana", sys.argv[2], sys.argv[3], int(sys.argv[4]))',
          'proof = []',
          'def get(path):',
          '    value = read_json(path)',
          '    if path.endswith("/artifacts/desktop-release-admission.json"): proof.append(value)',
          '    return value',
          'admitted_recipient(candidate, get)',
          'assert len(proof) == 1',
          'print(json.dumps(proof[0]))',
        ].join('\n'),
        join(root, 'scripts/release/hosted-envelope'),
        identity.tag,
        identity.sourceSha,
        env.CI_PIPELINE_ID as string,
      ],
      { PATH: env.PATH, PYTHONDONTWRITEBYTECODE: '1' },
      128 * 1024
    )
    const publicAdmission = JSON.parse(publicAdmissionBytes.toString('utf8'))
    admitPreview({ env, receipt, admission: publicAdmission })
    require((
      ['jobId', 'qualificationPipelineId', 'artifactRecipient'] as (keyof PreviewAdmission)[]
    ).every(
      (field) => publicAdmission[field] === admission[field]
    ), 'Protected job proof changed before publication')
    const source = yield* hostNative(() => realpath(directory))
    require(source === directory, 'Intake directory must be absolute and resolved')
    yield* verifyIntakeEffect(source, receipt.assets)
    const config = (yield* smallJsonEffect(
      join(root, 'apps/desktop-electrobun/release-config.json')
    )) as ReleaseConfiguration
    const version = (
      (yield* smallJsonEffect(join(root, 'apps/web/package.json'))) as { version: string }
    ).version
    require(identity.tag === 'v' + version, 'The checkout version differs from the protected tag')
    return yield* hostResource(
      hostNative(() => mkdtemp(join(tmpdir(), 'cortana-protected-preview-'))),
      (staging) =>
        Effect.gen(function* () {
          const privateKey = createPrivateKey(
            Buffer.from(env.DESKTOP_UPDATE_SIGNING_KEY_B64 ?? '', 'base64')
          )
          const signed = previewDescriptors({
            config,
            assets: receipt.assets,
            identity,
            privateKey,
          })
          for (const { name, bytes } of signed)
            yield* hostNative(() =>
              writeFile(join(staging, name), bytes, { flag: 'wx', mode: 0o600 })
            )
          const extras = [
            ...signed.map(({ name }) => name),
            ...(yield* stageRuntimeMetadataEffect(staging, source, identity, env)),
          ]
          const assets = [...receipt.assets]
          for (const name of extras)
            assets.push({ name, ...(yield* measureEffect(join(staging, name), 2 ** 31 - 1)) })
          yield* verifyIntakeEffect(source, receipt.assets)
          const publishedAt = yield* publishToGitHubEffect({
            identity,
            assets,
            source,
            staging,
            authorize,
            token: env.ADEA_GITHUB_RELEASE_TOKEN,
          })
          yield* advanceGithubDailyEffect({
            app: 'cortana',
            tag: identity.tag,
            sourceSha: identity.sourceSha,
            publishedAt,
            assets,
            store: r2Store(env),
            readPublicEffect: publicFeedEffect(),
          })
        }),
      (staging) => Effect.promise(() => rm(staging, { recursive: true, force: true }))
    )
  })
}
export function runHostedPreviewPublication(
  args: string[],
  env: NodeJS.ProcessEnv,
  options?: { signal?: AbortSignal }
) {
  return runHostOperation(hostedPreviewPublicationEffect(args, env), options)
}

function stageRuntimeArchiveToolEffect(
  staged: string,
  env: NodeJS.ProcessEnv,
  download: PublicationFetch = fetch
) {
  return Effect.gen(function* () {
    const payload = yield* withPublicationResponse(
      runtimeZstd.url,
      {},
      (response) =>
        Effect.gen(function* () {
          require(response.status === 200 &&
            response.body, 'Pinned Cortana archive tool download failed')
          const reader = yield* publicationReader(response.body)
          const chunks: Uint8Array[] = []
          let total = 0
          for (;;) {
            const next = yield* hostIo(() => reader.read())
            if (next.done) break
            total += next.value.length
            require(total <= runtimeZstd.size, 'Pinned Cortana archive tool exceeded its size')
            chunks.push(next.value)
          }
          const bytes = Buffer.concat(chunks, total)
          require(total === runtimeZstd.size &&
            createHash('sha256').update(bytes).digest('hex') ===
              runtimeZstd.digest, 'Pinned Cortana archive tool failed integrity verification')
          return bytes
        }),
      { timeoutMs: 45_000, fetchImpl: download }
    )
    const tools = join(staged, 'runtime-archive-tools')
    yield* hostNative(() => mkdir(tools, { mode: 0o700 }))
    const archive = join(tools, 'zstd.deb')
    yield* hostNative(() => writeFile(archive, payload, { mode: 0o600, flag: 'wx' }))
    // No package install, maintainer scripts, symlinks or other package entries.
    const files = yield* commandEffect(
      'archive tool package read',
      '/usr/bin/dpkg-deb',
      ['--fsys-tarfile', archive],
      env,
      4 * 1024 * 1024
    )
    const executable = yield* commandEffect(
      'archive tool extraction',
      '/usr/bin/tar',
      ['-xOf', '-', '--', './usr/bin/zstd'],
      env,
      4 * 1024 * 1024,
      files
    )
    require(executable.length > 0, 'Pinned Cortana archive tool is empty')
    yield* hostNative(() => writeFile(join(tools, 'zstd'), executable, { mode: 0o700, flag: 'wx' }))
    return { ...env, PATH: tools + ':' + (env.PATH ?? '/usr/bin:/bin') }
  })
}

export function stageRuntimeArchiveTool(
  staged: string,
  env: NodeJS.ProcessEnv,
  download?: PublicationFetch
) {
  return runHostOperation(stageRuntimeArchiveToolEffect(staged, env, download))
}

function publishToGitHubEffect({
  identity,
  assets,
  source,
  staging,
  authorize,
  token,
}: {
  identity: PreviewIdentity
  assets: InstallerAsset[]
  source: string
  staging: string
  authorize: () => unknown
  token: string | undefined
}) {
  return Effect.gen(function* () {
    require(typeof token === 'string' &&
      token.length > 0, 'Missing protected Cortana GitHub release configuration')
    const api = `https://api.github.com/repos/${repository}`
    const headers = {
      authorization: `Bearer ${token}`,
      accept: 'application/vnd.github+json',
      'x-github-api-version': '2022-11-28',
    }
    const sourceNames = new Set(yield* hostNative(() => readdir(source)))
    return yield* mirrorPublishEffect({
      tag: identity.tag,
      source: identity.sourceSha,
      assets,
      preview: { runId: identity.runId, runAttempt: identity.runAttempt, authorize },
      gh: (method, path, body, optional = false) =>
        withPublicationResponse(
          api + path,
          {
            method,
            headers: { ...headers, 'content-type': 'application/json' },
            body: body == null ? undefined : JSON.stringify(body),
          },
          (response) =>
            Effect.gen(function* () {
              if (optional && response.status === 404) return null
              require(response.ok, `GitHub preview operation failed with HTTP ${response.status}`)
              return yield* publicationJson(response)
            }),
          { timeoutMs: 600_000 }
        ),
      readPublic: (path) =>
        Effect.gen(function* () {
          for (let attempt = 0; attempt < 3; attempt++) {
            const observed = yield* withPublicationResponse(
              api + path,
              { cache: 'no-store' },
              (response) =>
                Effect.gen(function* () {
                  return {
                    status: response.status,
                    value: response.ok ? yield* publicationJson(response) : null,
                  }
                }),
              { timeoutMs: 600_000 }
            )
            if (observed.value !== null || observed.status !== 404 || attempt === 2)
              return observed.value
            yield* Effect.sleep(2_000)
          }
        }),
      prepare: (asset) =>
        Effect.gen(function* () {
          const path = join(sourceNames.has(asset.name) ? source : staging, asset.name)
          const actual = yield* measureEffect(path, asset.size)
          require(actual.size === asset.size &&
            actual.sha256 === asset.sha256, 'The preview changed before upload')
          return path
        }),
      upload: (id, asset, path) =>
        Effect.gen(function* () {
          authorize()
          return yield* withPublicationResponse(
            `https://uploads.github.com/repos/${repository}/releases/${id}/assets?name=${encodeURIComponent(asset.name)}`,
            {
              method: 'POST',
              headers: {
                ...headers,
                'content-type': 'application/octet-stream',
                'content-length': String(asset.size),
              },
              body: Bun.file(path),
            },
            (response) =>
              hostSync(() => {
                require(response.status ===
                  201, `GitHub preview upload failed with HTTP ${response.status}`)
              }),
            { timeoutMs: 600_000 }
          )
        }),
    })
  })
}
