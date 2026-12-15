// Run only after protected GitLab intake. This command never builds installers or promotes Stable.
// After the GitHub publication it moves the adea.dev Daily feed (github-daily-feed.mjs).
import { spawnSync } from 'node:child_process'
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
import { verifySignedModelCatalogFile } from '../../tools/host/check-model-catalog.mjs'
import { advanceGithubDaily, publicFeed, r2Store } from './github-daily-feed.mjs'
import { mirrorPublish } from './github-installer-publish.mjs'
import { feed, repository } from './github-installer-plan.mjs'
import { assetNames, platforms } from './hosted-desktop-build.mjs'

const project = 88668306
const root = fileURLToPath(new URL('../../', import.meta.url))
const sha = /^[0-9a-f]{40}$/
const digestPattern = /^[0-9a-f]{64}$/
const tagPattern = /^v(?:0|[1-9][0-9]{0,9})\.(?:0|[1-9][0-9]{0,9})\.(?:0|[1-9][0-9]{0,9})$/
const positive = (value) => Number.isSafeInteger(value) && value > 0
const require = (test, message) => {
  if (!test) throw new Error(message)
}
const launchPlatforms = Object.keys(platforms).toSorted()

export function admitPreview({ env, receipt, admission }) {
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
    receipt.githubRunAttempt === 1 &&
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
    tag,
    sourceSha: source,
    workflowSha: source,
    runId: String(receipt.githubRunId),
    runAttempt: 1,
  }
}

async function measure(path, limit) {
  const file = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW)
  try {
    const before = await file.stat()
    require(before.isFile() && before.size > 0 && before.size <= limit, 'Unsafe preview asset')
    const hash = createHash('sha256')
    let size = 0
    for await (const chunk of file.createReadStream({ autoClose: false })) {
      size += chunk.length
      require(size <= limit, 'Preview asset exceeded its byte limit')
      hash.update(chunk)
    }
    const after = await file.stat()
    require(after.size === size &&
      size === before.size &&
      after.mtimeMs === before.mtimeMs &&
      after.ctimeMs === before.ctimeMs, 'Preview asset changed while hashing')
    return { size, sha256: hash.digest('hex') }
  } finally {
    await file.close()
  }
}

async function smallJson(path) {
  const state = await lstat(path)
  require(state.isFile() &&
    state.size > 0 &&
    state.size <= 128 * 1024, 'Invalid release evidence file')
  const file = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW)
  try {
    const bytes = Buffer.alloc(128 * 1024 + 1)
    const { bytesRead } = await file.read(bytes, 0, bytes.length, 0)
    require(bytesRead === state.size, 'Release evidence changed during read')
    return JSON.parse(bytes.subarray(0, bytesRead))
  } finally {
    await file.close()
  }
}

export async function verifyIntake(directory, assets) {
  const state = await lstat(directory)
  require(state.isDirectory() && (state.mode & 0o077) === 0, 'Intake must be a private directory')
  const expected = new Set(['hosted-intake.json', ...assets.map((asset) => asset.name)])
  const rows = await readdir(directory)
  require(rows.length === expected.size &&
    rows.every((name) => expected.has(name)), 'Unexpected intake inventory')
  for (const asset of assets) {
    const actual = await measure(join(directory, asset.name), asset.size)
    require(actual.size === asset.size &&
      actual.sha256 === asset.sha256, 'Intake byte integrity mismatch')
  }
}

export function previewDescriptors({ config, assets, identity, privateKey }) {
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

const command = (label, tool, args, env, maxBuffer, input) => {
  const run = spawnSync(tool, args, { cwd: root, env, maxBuffer, input, timeout: 900_000 })
  // The signer can see key material; only report fixed stage names and bounded status codes.
  const outcome = Number.isInteger(run.status)
    ? `exit ${run.status}`
    : run.error?.code === 'ETIMEDOUT'
      ? 'timed out'
      : run.error?.code === 'ENOBUFS'
        ? 'output limit exceeded'
        : 'could not run'
  require(!run.error &&
    run.status === 0 &&
    run.stdout, `Cortana preview ${label} failed (${outcome})`)
  return run.stdout
}

const runtimeZstd = {
  // Debian Trixie's protected publisher image has GNU tar but not its zstd executable.
  url: 'https://security.debian.org/debian-security/pool/updates/main/libz/libzstd/zstd_1.5.7%2Bdfsg-1%2Bdeb13u1_amd64.deb',
  size: 756596,
  digest: 'eec2690bbe69b317ae9adda028e87e44b60e11b39aeca44b83e325a765cc4a0a',
}

export async function stageRuntimeArchiveTool(staged, env, download = fetch) {
  const response = await download(runtimeZstd.url, {
    redirect: 'error',
    signal: AbortSignal.timeout(45_000),
  })
  require(response.status === 200 && response.body, 'Pinned Cortana archive tool download failed')
  const chunks = []
  let total = 0
  for await (const bytes of response.body) {
    total += bytes.length
    require(total <= runtimeZstd.size, 'Pinned Cortana archive tool exceeded its size')
    chunks.push(bytes)
  }
  const payload = Buffer.concat(chunks, total)
  require(total === runtimeZstd.size &&
    createHash('sha256').update(payload).digest('hex') ===
      runtimeZstd.digest, 'Pinned Cortana archive tool failed integrity verification')
  const tools = join(staged, 'runtime-archive-tools')
  await mkdir(tools, { mode: 0o700 })
  const archive = join(tools, 'zstd.deb')
  await writeFile(archive, payload, { mode: 0o600, flag: 'wx' })
  // No package install, maintainer scripts, symlinks or other package entries.
  const files = command(
    'archive tool package read',
    '/usr/bin/dpkg-deb',
    ['--fsys-tarfile', archive],
    env,
    4 * 1024 * 1024
  )
  const executable = command(
    'archive tool extraction',
    '/usr/bin/tar',
    ['-xOf', '-', '--', './usr/bin/zstd'],
    env,
    4 * 1024 * 1024,
    files
  )
  require(executable.length > 0, 'Pinned Cortana archive tool is empty')
  await writeFile(join(tools, 'zstd'), executable, { mode: 0o700, flag: 'wx' })
  return { ...env, PATH: tools + ':' + (env.PATH ?? '/usr/bin:/bin') }
}

async function stageRuntimeMetadata(staged, directory, identity, env) {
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
  const archiveEnv = await stageRuntimeArchiveTool(staged, protectedEnv)
  const keyConfig = join(root, 'packaging/app-library/signing-key.json')
  const target = join(staged, 'verified-signer-target')
  command(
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
  const cargo = (binary, args) =>
    command(binary, join(target, 'debug', binary), [keyConfig, ...args], signerEnv, 1024 * 1024)
  const names = []
  for (const platform of launchPlatforms) {
    const windows = platform === 'windows-x64'
    const archiveName = assetNames(identity.tag, platform)[1]
    const archive = join(directory, archiveName)
    const entries = command(
      `Runtime archive listing (${platform})`,
      '/usr/bin/tar',
      ['--zstd', '-tf', archive],
      archiveEnv,
      4 * 1024 * 1024
    )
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
    const runtime = command(
      `Runtime archive extraction (${platform})`,
      '/usr/bin/tar',
      ['--zstd', '-xOf', archive, '--', entries[0]],
      archiveEnv,
      256 * 1024 * 1024
    )
    require(runtime.length > 0, 'Empty Cortana Runtime payload')
    await writeFile(artifact, runtime, { flag: 'wx', mode: 0o600 })
    cargo('sign-addon-manifest', [artifact, identity.tag.slice(1), artifact + '.addon.json'])
    names.push(name, name + '.addon.json')
  }
  const catalog = 'model-catalog-v1.json'
  const output = join(staged, catalog)
  cargo('sign-model-catalog', [join(root, 'packaging/models/catalog-v1.json'), output])
  await verifySignedModelCatalogFile(output)
  names.push(catalog)
  return names
}

async function main(args, env) {
  require(process.platform === 'linux' &&
    args.length === 2, 'Expected protected Linux publication and exact intake/admission paths')
  const [directory, approvalPath] = args
  const receipt = await smallJson(join(directory, 'hosted-intake.json'))
  const admission = await smallJson(approvalPath)
  const authorize = () => admitPreview({ env, receipt, admission })
  const identity = authorize()
  // The controller's protected job must validate the ordinary fleet before delivering
  // the receipt; bind that exact admission independently to this protected checkout.
  require(command('checkout revision check', 'git', ['rev-parse', 'HEAD'], { PATH: env.PATH }, 4096)
    .toString()
    .trim() === identity.sourceSha, 'Preview publication checkout does not match admission')
  // Independently follow the exact protected tag, pipeline and required job
  // in GitLab before any signing. No credential is needed for this metadata.
  const publicAdmission = JSON.parse(
    command(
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
        env.CI_PIPELINE_ID,
      ],
      { PATH: env.PATH, PYTHONDONTWRITEBYTECODE: '1' },
      128 * 1024
    ).toString('utf8')
  )
  admitPreview({ env, receipt, admission: publicAdmission })
  require(['jobId', 'qualificationPipelineId', 'artifactRecipient'].every(
    (field) => publicAdmission[field] === admission[field]
  ), 'Protected job proof changed before publication')
  const source = await realpath(directory)
  require(source === directory, 'Intake directory must be absolute and resolved')
  await verifyIntake(source, receipt.assets)
  const config = await smallJson(join(root, 'apps/desktop-electrobun/release-config.json'))
  const version = (await smallJson(join(root, 'apps/web/package.json'))).version
  require(identity.tag === 'v' + version, 'The checkout version differs from the protected tag')
  const staging = await mkdtemp(join(tmpdir(), 'cortana-protected-preview-'))
  try {
    const privateKey = createPrivateKey(
      Buffer.from(env.DESKTOP_UPDATE_SIGNING_KEY_B64 ?? '', 'base64')
    )
    const signed = previewDescriptors({ config, assets: receipt.assets, identity, privateKey })
    for (const { name, bytes } of signed)
      await writeFile(join(staging, name), bytes, { flag: 'wx', mode: 0o600 })
    const extras = [
      ...signed.map(({ name }) => name),
      ...(await stageRuntimeMetadata(staging, source, identity, env)),
    ]
    const assets = [...receipt.assets]
    for (const name of extras)
      assets.push({ name, ...(await measure(join(staging, name), 2 ** 31 - 1)) })
    await verifyIntake(source, receipt.assets)
    await publishToGitHub({
      identity,
      assets,
      source,
      staging,
      authorize,
      token: env.ADEA_GITHUB_RELEASE_TOKEN,
    })
    // The protected publication is the qualified Daily: point adea.dev at it.
    await advanceGithubDaily({
      app: 'cortana',
      tag: identity.tag,
      sourceSha: identity.sourceSha,
      publishedAt: new Date().toISOString(),
      assets,
      store: r2Store(env),
      readPublic: publicFeed(),
    })
  } finally {
    await rm(staging, { recursive: true, force: true })
  }
}

const request = (url, options = {}) =>
  fetch(url, { redirect: 'error', signal: AbortSignal.timeout(600_000), ...options })

async function publishToGitHub({ identity, assets, source, staging, authorize, token }) {
  require(typeof token === 'string' &&
    token.length > 0, 'Missing protected Cortana GitHub release configuration')
  const api = `https://api.github.com/repos/${repository}`

  const headers = {
    authorization: `Bearer ${token}`,
    accept: 'application/vnd.github+json',
    'x-github-api-version': '2022-11-28',
  }
  const sourceNames = new Set(await readdir(source))
  await mirrorPublish({
    tag: identity.tag,
    source: identity.sourceSha,
    assets,
    preview: { runId: identity.runId, runAttempt: identity.runAttempt, authorize },
    gh: async (method, path, body, optional = false) => {
      const response = await request(api + path, {
        method,
        headers: { ...headers, 'content-type': 'application/json' },
        body: body == null ? undefined : JSON.stringify(body),
      })
      if (optional && response.status === 404) return null
      require(response.ok, `GitHub preview operation failed with HTTP ${response.status}`)
      return response.json()
    },
    readPublic: async (path) => {
      for (let attempt = 0; attempt < 3; attempt++) {
        const response = await request(api + path, { cache: 'no-store' })
        if (response.ok) return response.json()
        await response.body?.cancel()
        if (response.status !== 404 || attempt === 2) return null
        await new Promise((done) => setTimeout(done, 2000))
      }
    },
    prepare: async (asset) => {
      const path = join(sourceNames.has(asset.name) ? source : staging, asset.name)
      const actual = await measure(path, asset.size)
      require(actual.size === asset.size &&
        actual.sha256 === asset.sha256, 'The preview changed before upload')
      return path
    },
    upload: async (id, asset, path) => {
      authorize()
      const url = `https://uploads.github.com/repos/${repository}/releases/${id}/assets?name=${encodeURIComponent(asset.name)}`
      const response = await request(url, {
        method: 'POST',
        headers: {
          ...headers,
          'content-type': 'application/octet-stream',
          'content-length': String(asset.size),
        },
        body: Bun.file(path),
      })
      require(response.status === 201, `GitHub preview upload failed with HTTP ${response.status}`)
      await response.body?.cancel()
    },
  })
}

if (import.meta.main) {
  try {
    await main(process.argv.slice(2), process.env)
    console.log(
      'Verified Cortana GitHub unsigned prerelease and Daily feed; no Stable channel change'
    )
  } catch (error) {
    console.error(error instanceof Error ? error.message : 'Cortana preview publication refused')
    process.exitCode = 1
  }
}
