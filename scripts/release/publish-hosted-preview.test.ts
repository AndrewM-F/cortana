import assert from 'node:assert/strict'
import { createHash, generateKeyPairSync } from 'node:crypto'
import { watch } from 'node:fs'
import { mkdtemp, readFile, readdir, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'bun:test'
import config from '../../apps/desktop-electrobun/release-config.json'
import { assetNames, platforms } from './hosted-desktop-build.ts'
import {
  admitPreview,
  previewDescriptors,
  stageRuntimeArchiveTool,
  verifyIntake,
} from './publish-hosted-preview.ts'
import { mirrorPublish } from './github-installer-publish.ts'
import { commandEffect } from '../../tools/host/publish-hosted-preview.ts'
import { runHostOperation } from '../../tools/host/operation-effect.ts'

test('publication commands bound output and suppress child diagnostics', async () => {
  const result = await runHostOperation(
    commandEffect('fixture', process.execPath, ['-e', "process.stdout.write('ok')"], process.env, 8)
  )
  assert.equal(result.toString(), 'ok')
  await assert.rejects(
    runHostOperation(
      commandEffect(
        'fixture',
        process.execPath,
        ['-e', "process.stderr.write('private-data'); process.stdout.write('too long')"],
        process.env,
        4
      )
    ),
    (error) =>
      /output limit exceeded/.test(error.message) && !error.message.includes('private-data')
  )
})

test('interrupting a publication command stops its descendant and waits for closure', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'cortana-publisher-command-'))
  const ready = Promise.withResolvers()
  const watcher = watch(dir, (_event, name) => {
    if (String(name) === 'ready') ready.resolve()
  })
  const controller = new AbortController()
  try {
    const code = `const {spawn}=require('node:child_process'); const child=spawn(process.execPath,['-e', ${JSON.stringify("const fs=require('node:fs'); process.on('SIGTERM',()=>{fs.writeFileSync(process.argv[2], 'stopped'); process.exit(0)}); fs.writeFileSync(process.argv[1], 'ready'); setInterval(()=>{},1000)")}, process.argv[1], process.argv[2]],{stdio:'inherit'}); setInterval(()=>{},1000)`
    const running = runHostOperation(
      commandEffect(
        'fixture',
        process.execPath,
        ['-e', code, join(dir, 'ready'), join(dir, 'stopped')],
        process.env,
        1024
      ),
      { signal: controller.signal }
    )
    await ready.promise
    controller.abort()
    await assert.rejects(running)
    assert.deepEqual((await readdir(dir)).toSorted(), ['ready', 'stopped'])
  } finally {
    watcher.close()
    await rm(dir, { recursive: true, force: true })
  }
})

test('interruption kills a descendant that closes its pipes and ignores termination', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'cortana-publisher-group-'))
  const ready = Promise.withResolvers()
  const watcher = watch(dir, (_event, name) => {
    if (String(name) === 'ready') ready.resolve()
  })
  const controller = new AbortController()
  try {
    const child =
      "const fs=require('node:fs'); process.on('SIGTERM',()=>{}); fs.writeFileSync(process.argv[1],String(process.pid)); setInterval(()=>{},1000)"
    const code = `require('node:child_process').spawn(process.execPath,['-e',${JSON.stringify(child)},process.argv[1]],{stdio:'ignore'}); setInterval(()=>{},1000)`
    const running = runHostOperation(
      commandEffect(
        'fixture',
        process.execPath,
        ['-e', code, join(dir, 'ready')],
        process.env,
        1024
      ),
      { signal: controller.signal }
    )
    await ready.promise
    const pid = Number(await readFile(join(dir, 'ready'), 'utf8'))
    controller.abort()
    await assert.rejects(running)
    try {
      process.kill(pid, 0)
      assert.equal(process.platform, 'linux')
      const stat = await readFile(`/proc/${pid}/stat`, 'utf8')
      assert.equal(stat.slice(stat.lastIndexOf(')') + 2, stat.lastIndexOf(')') + 3), 'Z')
    } catch (error) {
      if (error.code !== 'ESRCH' && error.code !== 'ENOENT') throw error
    }
  } finally {
    watcher.close()
    await rm(dir, { recursive: true, force: true })
  }
})

function fixture() {
  const tag = 'v0.94.2'
  const sourceSha = 'a'.repeat(40)
  const env = {
    GITLAB_CI: 'true',
    CI_PROJECT_ID: '88668306',
    CI_JOB_NAME: 'desktop-github-publish',
    DESKTOP_GITHUB_UNSIGNED_PREVIEW: '1',
    DESKTOP_GITHUB_RELEASE_ENABLED: '1',
    CI_COMMIT_TAG: tag,
    CI_COMMIT_SHA: sourceSha,
    CI_COMMIT_REF_PROTECTED: 'true',
    CI_PIPELINE_ID: '5',
  }
  const admission = {
    schema: 'adea/hosted-desktop-admission/v1',
    app: 'cortana',
    projectId: 88668306,
    tag,
    sourceSha,
    pipelineId: 5,
    jobId: 8,
    qualification: 'passed',
    qualificationPipelineId: 12,
    releasePolicy: 'github-unsigned-preview',
    artifactRecipient: 'age1pq1' + 'q'.repeat(1952),
  }
  const receipt = {
    schema: 'adea/hosted-desktop-intake/v1',
    app: 'cortana',
    tag,
    sourceSha,
    gitlabPipelineId: 5,
    gitlabAdmissionJobId: 8,
    githubRunId: 9,
    githubRunAttempt: 1,
    releaseAuthorized: false,
    artifacts: Object.fromEntries(
      Object.keys(platforms).map((name, i) => [
        name,
        { id: i + 1, jobId: i + 50, size: 1, digest: 'sha256:' + 'b'.repeat(64) },
      ])
    ),
    assets: Object.keys(platforms)
      .flatMap((platform) => assetNames(tag, platform))
      .map((name) => ({ name, size: 1, sha256: 'b'.repeat(64) })),
  }
  return { env, admission, receipt }
}

test('pins the exact protected preview job, admission and cohort on any day', () => {
  const original = fixture()
  assert.equal(admitPreview(original).tag, 'v0.94.2')
  for (const change of [
    (f) => {
      f.env.CI_JOB_NAME = 'release'
    },
    (f) => {
      f.env.DESKTOP_RELEASE_DRY_RUN = '1'
    },
    (f) => {
      delete f.env.DESKTOP_GITHUB_UNSIGNED_PREVIEW
    },
    (f) => {
      f.admission.releasePolicy = 'stable'
    },
    (f) => {
      f.admission.qualification = 'skipped'
    },
    (f) => {
      f.admission.jobId++
    },
    (f) => {
      f.admission.previewExpiresAt = '2026-12-11T22:00:00Z'
    },
    (f) => {
      f.receipt.githubRunAttempt = 3
    },
    (f) => {
      f.receipt.releaseAuthorized = true
    },
    (f) => {
      f.receipt.artifacts['linux-x64'].id = f.receipt.artifacts['linux-arm64'].id
    },
    (f) => {
      f.receipt.assets.pop()
    },
  ]) {
    const f = fixture()
    change(f)
    assert.throws(() => admitPreview(f))
  }
})

test('signs under the attempt that intake accepted, and only the first or the second', () => {
  for (const attempt of [1, 2]) {
    const f = fixture()
    f.receipt.githubRunAttempt = attempt
    assert.equal(admitPreview(f).runAttempt, attempt)
  }
  for (const attempt of [0, 3, '2', undefined]) {
    const f = { ...fixture() }
    f.receipt = { ...f.receipt, githubRunAttempt: attempt as number }
    assert.throws(() => admitPreview(f), /five-platform cohort/)
  }
})

test('insists on exact hashed private bytes and rejects extra files and symlinks', async () => {
  const path = await mkdtemp(join(tmpdir(), 'cortana-test-intake-'))
  const content = 'ab'
  const assets = [
    { name: 'installer', size: 2, sha256: createHash('sha256').update(content).digest('hex') },
  ]
  try {
    await writeFile(join(path, 'hosted-intake.json'), '{}')
    await writeFile(join(path, 'installer'), content)
    await verifyIntake(path, assets)
    await writeFile(join(path, 'extra'), '')
    await assert.rejects(verifyIntake(path, assets), /inventory/)
    await rm(join(path, 'extra'))
    await writeFile(join(path, 'installer'), 'ba')
    await assert.rejects(verifyIntake(path, assets), /integrity/)
    await rm(join(path, 'installer'))
    await symlink('hosted-intake.json', join(path, 'installer'))
    await assert.rejects(verifyIntake(path, assets))
  } finally {
    await rm(path, { force: true, recursive: true })
  }
})

const fakeArchiveDownload =
  (body, status = 200) =>
  async (url, options) => {
    assert.equal(new URL(url).origin, 'https://security.debian.org')
    assert.equal(options.redirect, 'error')
    assert.equal(options.headers, undefined)
    return new Response(body, { status })
  }

test('fails before writing any archive tool bytes unless the public package matches its size and digest', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'cortana-test-archive-tool-'))
  try {
    for (const [result, pattern] of [
      [fakeArchiveDownload('not a package', 503), /download failed/],
      [fakeArchiveDownload(new Uint8Array(756597)), /exceeded its size/],
      [fakeArchiveDownload(new Uint8Array(756596)), /integrity verification/],
      [fakeArchiveDownload(new Uint8Array(16)), /integrity verification/],
    ]) {
      await assert.rejects(stageRuntimeArchiveTool(dir, {}, result), pattern)
      assert.deepEqual(await readdir(dir), [])
    }
  } finally {
    await rm(dir, { force: true, recursive: true })
  }
})

test('signs and self-verifies exactly five Daily descriptors, never Stable', () => {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519')
  const trusted = {
    ...config,
    releaseSigningKeys: {
      fixture: publicKey.export({ format: 'der', type: 'spki' }).subarray(-32).toString('base64'),
    },
  }
  const f = fixture()
  const identity = admitPreview(f)
  const result = previewDescriptors({
    config: trusted,
    assets: f.receipt.assets,
    identity,
    privateKey,
  })
  assert.equal(result.length, 5)
  for (const { name, bytes } of result) {
    const d = JSON.parse(bytes)
    assert.match(name, /^daily-/)
    assert.match(bytes, /https:\/\/adea\.dev\/releases\/cortana\//)
    assert.match(bytes, new RegExp(identity.sourceSha))
    assert.notEqual(d.signature, undefined)
  }
  assert.throws(
    () => previewDescriptors({ config, assets: f.receipt.assets, identity, privateKey }),
    /configured trust/
  )
})

test('refused preview stops at draft creation boundary before any remote mutation', async () => {
  const f = fixture()
  const identity = admitPreview(f)
  const calls = []
  const gh = async (method, path) => {
    calls.push(method)
    if (path.startsWith('/commits/')) return { sha: identity.sourceSha }
    if (path.startsWith('/git/ref/')) return { ref: 'refs/tags/' + identity.tag }
    if (path.startsWith('/releases/tags/')) return null
    return []
  }
  await assert.rejects(
    mirrorPublish({
      tag: identity.tag,
      source: identity.sourceSha,
      assets: f.receipt.assets,
      gh,
      preview: {
        runId: '9',
        runAttempt: 1,
        authorize: () => {
          throw new Error('refused')
        },
      },
    }),
    /refused/
  )
  assert(calls.every((method) => method === 'GET'))
})
