import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { delimiter, join, resolve } from 'node:path'
import test from 'node:test'

const root = resolve(import.meta.dirname, '../..')
const read = (path: string) => readFileSync(join(root, path), 'utf8')
const { archPackage } = JSON.parse(read('apps/desktop-electrobun/release-config.json'))
const pin = '431084ABEA8904CC1C1D7DF7F9A273D84502D12D'

/** Runs the publisher with stand-ins for the feed, the bucket and the packaging key. */
function publish(options: { key?: false; signer?: string; served?: string; stable?: string }) {
  const dir = mkdtempSync(join(tmpdir(), 'pacman-repository-'))
  const bin = join(dir, 'bin')
  const calls = join(dir, 'calls')
  mkdirSync(bin)
  writeFileSync(calls, '')
  const index = join(dir, 'index')
  if (options.served) {
    const name = `cortana-bin-${options.served}`
    const entry = join(dir, 'db', name)
    mkdirSync(entry, { recursive: true })
    writeFileSync(join(entry, 'desc'), `%NAME%\ncortana-bin\n\n%VERSION%\n${options.served}\n`)
    const packed = spawnSync('tar', ['-czf', index, '-C', join(dir, 'db'), name])
    assert.equal(packed.status, 0)
  }
  const tools = {
    gpg: `echo sec:; echo "fpr:::::::::${options.signer ?? pin}:"`,
    curl: `while [ "$1" != -o ]; do shift; done; echo '{"tag":"${options.stable ?? 'v0.96.5'}"}' > "$2"`,
    aws: `echo "$2" >> '${calls}'
[ "$2" = get-object ] && [ -f '${index}' ] && exec cp '${index}' "$5"
echo 'An error occurred (404) when calling the operation: Not Found' >&2; exit 254`,
  }
  for (const [name, body] of Object.entries(tools)) {
    writeFileSync(join(bin, name), `#!/usr/bin/env bash\n${body}\n`)
    chmodSync(join(bin, name), 0o755)
  }
  const result = spawnSync('bash', [join(root, 'scripts/release/pacman-repository.sh')], {
    encoding: 'utf8',
    env: {
      PATH: `${bin}${delimiter}${process.env.PATH}`,
      HOME: dir,
      CLOUDFLARE_ACCOUNT_ID: 'x',
      R2_ACCESS_KEY_ID: 'x',
      R2_SECRET_ACCESS_KEY: 'x',
      ...(options.key === false ? {} : { CORTANA_PACKAGING_GPG_KEY_B64: 'eA==' }),
    },
  })
  return { ...result, calls: readFileSync(calls, 'utf8').trim().split('\n').filter(Boolean) }
}

test('without the packaging key nothing is read or published and the job succeeds', () => {
  const result = publish({ key: false })
  assert.equal(result.status, 0, result.stderr)
  assert.match(result.stdout, /^skipped: CORTANA_PACKAGING_GPG_KEY_B64 is not set/)
  assert.deepEqual(result.calls, [])
})

test('a key other than the pinned one is refused before the bucket is touched', () => {
  const result = publish({ signer: 'A'.repeat(40) })
  assert.equal(result.status, 1)
  assert.match(result.stderr, new RegExp(`not the pinned ${pin}`))
  assert.deepEqual(result.calls, [])
})

test('the repository never goes back to an older version', () => {
  for (const served of ['0.96.10-1', '0.97.0-1', '1.0.0-1', '0.96.5-2']) {
    const result = publish({ served })
    assert.equal(result.status, 1)
    assert.match(
      result.stderr,
      new RegExp(`Stable is 0\\.96\\.5-1 but the pacman repository already serves ${served}`)
    )
    assert.deepEqual(result.calls, ['get-object'])
  }
})

test('a rerun for the version already served changes nothing', () => {
  const result = publish({ served: '0.96.5-1' })
  assert.equal(result.status, 0, result.stderr)
  assert.match(result.stdout, /already serves 0\.96\.5-1/)
  assert.deepEqual(result.calls, ['get-object'])
})

test('the package follows Stable and installed users keep their repository and key', () => {
  assert.equal(archPackage.channel, 'stable')
  assert.equal(archPackage.pkgname, 'cortana-bin')
  assert.deepEqual(archPackage.repository, {
    name: 'cortana',
    base: 'https://adea.dev/releases/arch/cortana/',
    publicKey: 'https://adea.dev/releases/arch/cortana/x86_64/adea.gpg',
    keyFingerprint: pin,
  })
})

test('the channel rollout agrees with the release configuration', () => {
  const app = join(root, 'apps/desktop-electrobun')
  const cli = join(app, 'node_modules/@adea-ai/app-framework-release-tools/dist/cli.js')
  assert.ok(existsSync(cli))
  const rollout = join(app, 'release-policy/channel-rollout.json')
  const result = spawnSync('bun', [cli, 'channel-rollout', rollout, 'check'], { encoding: 'utf8' })
  assert.equal(result.status, 0, result.stdout + result.stderr)
  const { channels } = JSON.parse(readFileSync(rollout, 'utf8'))
  const pacman = channels.find((channel: { id: string }) => channel.id === 'pacman')
  assert.equal(pacman.keyFingerprint, pin)
})

test('the job publishes only from protected main, after the promotion, in the framework image', () => {
  const job = /^pacman-repository:\n((?:(?:[ \t]+[^\n]*)?\n)+)/m.exec(read('.gitlab-ci.yml'))?.[1]
  assert.ok(job)
  const framework = read('node_modules/@adea-ai/app-framework/ci/pacman-repo.sh')
  const image = /^default_image='([^']+)'$/m.exec(framework)?.[1]
  assert.ok(image && job.includes(`name: ${image}\n`))
  assert.match(job, /name: github-public-installers/)
  assert.match(job, /resource_group: cortana-github-stable/)
  assert.match(job, /job: desktop-github-stable\n\s+artifacts: false\n\s+optional: true/)
  const rules = [...job.matchAll(/- if: ([^\n]*)\n\s+when: (\w+)/g)]
  assert.deepEqual(
    rules.map((rule) => rule[2]),
    ['never', 'on_success', 'manual']
  )
  for (const [, condition] of rules.slice(1))
    assert.match(
      condition,
      /\$CI_COMMIT_REF_PROTECTED == "true" && \$CI_COMMIT_BRANCH == \$CI_DEFAULT_BRANCH/
    )
})
