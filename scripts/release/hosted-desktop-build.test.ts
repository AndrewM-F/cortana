import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import test from 'node:test'
import { assetNames, hostedDesktopIdentity, platforms } from './hosted-desktop-build.ts'

const root = new URL('../../', import.meta.url)
const read = (path) => readFileSync(new URL(path, root), 'utf8')
const sha = 'a'.repeat(40)
const tag = 'v1.2.3'
const platform = 'linux-arm64'
const host = { platform: 'linux', arch: 'arm64' }
const env = {
  DESKTOP_RELEASE_TAG: tag,
  DESKTOP_SOURCE_SHA: sha,
  DESKTOP_PLATFORM: platform,
  DESKTOP_GITLAB_PIPELINE_ID: '567',
  GITHUB_ACTIONS: 'true',
  GITHUB_REPOSITORY: 'AndrewM-F/cortana',
  GITHUB_EVENT_NAME: 'workflow_dispatch',
  GITHUB_REF: 'refs/tags/v1.2.3',
  GITHUB_WORKFLOW_REF: 'AndrewM-F/cortana/.github/workflows/desktop-release.yml@refs/tags/v1.2.3',
  GITHUB_SHA: sha,
  GITHUB_RUN_ID: '999',
  GITHUB_RUN_ATTEMPT: '1',
}

test('build identity is bound to the expected source, native architecture and exact hosted run', () => {
  assert.deepEqual(hostedDesktopIdentity(env, host), {
    app: 'cortana',
    tag,
    sourceSha: sha,
    platform,
    gitlabPipelineId: '567',
    githubRunId: '999',
    githubRunAttempt: '1',
  })
  for (const [key, value] of [
    ['GITHUB_EVENT_NAME', 'push'],
    ['GITHUB_REPOSITORY', 'foreign/cortana'],
    ['GITHUB_REF', 'refs/heads/main'],
    ['GITHUB_WORKFLOW_REF', 'stale'],
    ['DESKTOP_SOURCE_SHA', 'b'.repeat(40)],
    ['DESKTOP_PLATFORM', 'linux-x64'],
    ['DESKTOP_RELEASE_TAG', 'v01.2.3'],
    ['DESKTOP_GITLAB_PIPELINE_ID', '-1'],
    ['GITHUB_RUN_ATTEMPT', '0'],
  ])
    assert.throws(() => hostedDesktopIdentity({ ...env, [key]: value }, host), /exact native/)
  assert.throws(() => hostedDesktopIdentity(env, { ...host, arch: 'x64' }), /exact native/)
})

test('an Actions-only checkout contains exactly five dispatch-only read-only producer lanes', () => {
  assert.deepEqual(readdirSync(new URL('.github/workflows/', root)).toSorted(), [
    'desktop-release.yml',
    'intel-updater.yml',
    'windows-installer.yml',
  ])
  const workflow = Bun.YAML.parse(read('.github/workflows/desktop-release.yml'))
  assert.deepEqual(Object.keys(workflow.on), ['workflow_dispatch'])
  assert.deepEqual(Object.keys(workflow.on.workflow_dispatch.inputs).toSorted(), [
    'gitlab_pipeline_id',
    'source_sha',
    'tag',
  ])
  assert.deepEqual(workflow.permissions, { contents: 'read' })
  const lane = workflow.jobs.desktop
  assert.equal(lane.permissions, undefined)
  assert.equal(lane.environment, undefined)
  const verify = lane.steps.findIndex((step) => step.run?.endsWith('cortana_admission.py verify'))
  const build = lane.steps.findIndex((step) => step.run?.endsWith('hosted-desktop-build.ts'))
  const smoke = lane.steps.findIndex((step) => step.run?.endsWith('hosted-preview-smoke.ts'))
  const seal = lane.steps.findIndex((step) => step.run?.endsWith('cortana_admission.py seal'))
  const upload = lane.steps.filter((step) => step.uses?.startsWith('actions/upload-artifact@'))
  assert.ok(verify >= 0 && verify < build && build < smoke && smoke < seal)
  assert.equal(upload.length, 1)
  assert.ok(seal < lane.steps.indexOf(upload[0]))
  assert.equal(upload[0].with.path, '${{ runner.temp }}/cortana-desktop-ciphertext/*.age')
  const intel = workflow.jobs['desktop-intel']
  assert.equal(intel.environment, undefined)
  assert.equal(intel.name, lane.name)
  assert.equal(intel.if, lane.if)
  assert.deepEqual(intel.env, lane.env)
  assert.deepEqual(intel.steps, lane.steps)
  assert.deepEqual(intel.strategy.matrix.include, [
    { platform: 'macos-x64', runner: 'macos-26-intel' },
  ])
  assert.deepEqual(
    lane.strategy.matrix.include.map(({ platform: target, runner }) => [target, runner]),
    [
      ['linux-x64', 'ubuntu-24.04'],
      ['linux-arm64', 'ubuntu-24.04-arm'],
      ['macos-arm64', 'macos-26'],
      ['windows-x64', 'windows-2025'],
    ]
  )
  const receive = lane.steps.findIndex((step) =>
    step.run?.endsWith('receive_intel_voice.py receive')
  )
  const cleanup = lane.steps.findIndex((step) =>
    step.run?.endsWith('receive_intel_voice.py cleanup')
  )
  assert.ok(verify < receive && receive < build)
  assert.ok(seal < cleanup && cleanup < lane.steps.indexOf(upload[0]))
  assert.equal(lane.steps[receive].if, "matrix.platform == 'macos-x64'")
  assert.equal(lane.steps[receive].env, undefined)
  const text = read('.github/workflows/desktop-release.yml')
  assert.doesNotMatch(text, /secrets\.|INTEL_VOICE_CAPSULE/)
  assert.doesNotMatch(text, /id-token:|contents: write/)
})

test('all five platform payload pairs match the trusted release configuration', () => {
  const config = JSON.parse(read('apps/desktop-electrobun/release-config.json'))
  const expand = (name) => name.replace('{tag}', tag)
  assert.deepEqual(Object.keys(config.platforms).toSorted(), Object.keys(platforms).toSorted())
  for (const target of Object.keys(platforms)) {
    const names = assetNames(tag, target)
    assert.deepEqual(names.slice(0, 2), config.platforms[target].map(expand))
    for (const channel of ['daily', 'stable']) {
      const descriptor = `${channel}-${target}.json`
      assert.ok(config.releaseAssets.includes(descriptor))
      assert.ok(config[`${channel}DiscoveryAssets`].includes(descriptor))
      assert.deepEqual(config.descriptors[descriptor].allowedPayloads.map(expand), [names[1]])
    }
  }
  assert.equal(assetNames(tag, 'windows-x64')[2], 'Cortana-v1.2.3-windows-x64-Setup.exe')
})

test('the unsigned handoff includes every installer format required by the download gate', () => {
  const config = JSON.parse(read('apps/desktop-electrobun/release-config.json'))
  const assets = new Set(Object.keys(platforms).flatMap((target) => assetNames(tag, target)))
  for (const expected of config.dailyRequiredDownloadAssets)
    assert.ok(assets.has(expected.replace('{tag}', tag)), expected)
})

test('Intel acceptance is manual, isolated from publishing and pinned to a framework commit', () => {
  const text = read('.github/workflows/intel-updater.yml')
  const workflow = Bun.YAML.parse(text)
  assert.deepEqual(Object.keys(workflow.on), ['workflow_dispatch'])
  assert.deepEqual(workflow.permissions, { contents: 'read' })
  assert.deepEqual(Object.keys(workflow.jobs), ['upgrade'])
  const job = workflow.jobs.upgrade
  assert.equal(job['runs-on'], 'macos-26-intel')
  assert.equal(job.permissions, undefined)
  assert.equal(job.environment, undefined)
  assert.match(job.env.FRAMEWORK_REV, /^[a-f0-9]{40}$/)
  assert.doesNotMatch(text, /secrets\.|id-token:|contents: write/)
})

test('the Windows upgrade check only exercises pinned public installers on disposable runners', () => {
  const text = read('.github/workflows/windows-installer.yml')
  const workflow = Bun.YAML.parse(text)
  assert.deepEqual(workflow.on, { workflow_dispatch: null })
  assert.deepEqual(workflow.permissions, { contents: 'read' })
  assert.deepEqual(Object.keys(workflow.jobs), ['direct', 'winget'])
  for (const job of Object.values(workflow.jobs)) {
    assert.equal(job['runs-on'], 'windows-2025')
    assert.equal(
      job.if,
      "github.repository == 'AndrewM-F/cortana' && github.ref == 'refs/heads/main'"
    )
    assert.equal(job.permissions, undefined)
    assert.equal(job.environment, undefined)
  }
  assert.deepEqual(workflow.jobs.direct.strategy.matrix.format, ['exe', 'zip'])
  assert.equal(text.match(/[a-f0-9]{64}/g)?.length, 4)
  assert.match(
    text,
    /Get-FileHash .*SHA256[\s\S]*windows-install-check\.ps1 -Step all -HostedNativePreview/
  )
  assert.match(text, /install,launch,upgrade,launch,verify-data,uninstall/)
  assert.match(text, /windows-channels .* run v0\.96\.5 .* --previous v0\.96\.4/)
  assert.doesNotMatch(text, /secrets\.|id-token:|contents: write|upload-artifact|--execute/)
})
