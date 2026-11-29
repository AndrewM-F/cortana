import { expect, test } from 'bun:test'
import { createHash } from 'node:crypto'
import { gzipSync } from 'node:zlib'

import {
  REGISTRY,
  readTar,
  restoreReleaseMarker,
  syncEvidence,
  tarballUrl,
  verifiedArchive,
} from './sync-dependency-evidence.mjs'

const UI = '@adea-ai/ui'
const FRAMEWORK = '@adea-ai/app-framework'
const TOOLS = '@adea-ai/app-framework-release-tools'

function tar(files) {
  const encoder = new TextEncoder()
  const blocks = []
  for (const [path, text] of Object.entries(files)) {
    const body = encoder.encode(text)
    const header = new Uint8Array(512)
    header.set(encoder.encode(path), 0)
    header.set(encoder.encode(`${body.length.toString(8).padStart(11, '0')}\0`), 124)
    header.set(encoder.encode('0'), 156)
    blocks.push(header, new Uint8Array(Math.ceil(body.length / 512) * 512).fill(0))
    blocks.at(-1).set(body)
  }
  blocks.push(new Uint8Array(1024))
  return Buffer.concat(blocks)
}

const sri = (bytes) => `sha512-${createHash('sha512').update(bytes).digest('base64')}`

function publish(name, version, files = {}) {
  const bytes = new Uint8Array(
    gzipSync(tar({ 'package/package.json': JSON.stringify({ name, version }), ...files }))
  )
  return { name, version, bytes }
}

function registry(entries, { integrity } = {}) {
  return async (url) => {
    for (const entry of entries) {
      if (url === `${REGISTRY}/${entry.name.replace('/', '%2f')}`)
        return Response.json({
          name: entry.name,
          versions: Object.fromEntries(
            entries
              .filter((other) => other.name === entry.name)
              .map((other) => [
                other.version,
                {
                  dist: {
                    tarball: tarballUrl(other.name, other.version),
                    integrity: integrity ?? sri(other.bytes),
                  },
                },
              ])
          ),
        })
      if (url === tarballUrl(entry.name, entry.version)) return new Response(entry.bytes)
    }
    return new Response('not found', { status: 404 })
  }
}

const LOCK = (marker) =>
  [
    '{',
    '  "workspaces": {',
    '    "apps/web": {',
    '      "name": "@cortana/web",',
    `      "version": "0.91.0",${marker ? ' // x-release-please-version' : ''}`,
    '    },',
    '  },',
    '}',
    '',
  ].join('\n')

const TEST_SOURCE = (toolsVersion, toolsIntegrity, frameworkIntegrity) =>
  [
    'const pins = {',
    `  '${FRAMEWORK}': {`,
    "    version: '0.55.4',",
    '    integrity:',
    `      '${frameworkIntegrity}',`,
    '  },',
    `  '${TOOLS}': {`,
    `    version: '${toolsVersion}',`,
    '    integrity:',
    `      '${toolsIntegrity}',`,
    '  },',
    '}',
    '',
  ].join('\n')

function fixture() {
  const ui = publish(UI, '0.162.23', { 'package/dist/NOTICE': 'UI notice v23\n\nline two\n' })
  const framework = publish(FRAMEWORK, '0.55.4', { 'package/NOTICE': 'Framework notice\n' })
  const tools = publish(TOOLS, '0.11.4')
  const files = {
    'package.json': JSON.stringify({ dependencies: { [FRAMEWORK]: '0.55.4' } }),
    'apps/web/package.json': JSON.stringify({
      version: '0.91.0',
      dependencies: { [UI]: '0.162.23' },
    }),
    'apps/desktop-electrobun/package.json': JSON.stringify({
      devDependencies: { [TOOLS]: '0.11.4' },
    }),
    'bun.lock': LOCK(false),
    NOTICE: [
      'Preamble.',
      '',
      `# ${UI} 0.162.22 published dist/NOTICE`,
      '',
      'UI notice v22',
      '',
      '',
      `# ${FRAMEWORK} 0.55.4 published NOTICE`,
      '',
      'Framework notice',
      '',
    ].join('\n'),
    'scripts/release-workflow.test.mjs': TEST_SOURCE(
      '0.11.3',
      `sha512-${'A'.repeat(86)}==`,
      `sha512-${'B'.repeat(86)}==`
    ),
  }
  return { files, ui, framework, tools }
}

test('restores the marker, the NOTICE and the verified pins from published bytes', async () => {
  const { files, ui, framework, tools } = fixture()
  const next = await syncEvidence((path) => files[path], registry([ui, framework, tools]))
  expect(next['bun.lock']).toBe(LOCK(true))
  expect(next.NOTICE).toBe(
    [
      'Preamble.',
      '',
      `# ${UI} 0.162.23 published dist/NOTICE`,
      '',
      'UI notice v23',
      '',
      'line two',
      '',
      '',
      `# ${FRAMEWORK} 0.55.4 published NOTICE`,
      '',
      'Framework notice',
      '',
    ].join('\n')
  )
  expect(next['scripts/release-workflow.test.mjs']).toBe(
    TEST_SOURCE('0.11.4', sri(tools.bytes), sri(framework.bytes))
  )
})

test('is idempotent on its own output', async () => {
  const { files, ui, framework, tools } = fixture()
  const fetch = registry([ui, framework, tools])
  const once = await syncEvidence((path) => files[path], fetch)
  const twice = await syncEvidence((path) => once[path] ?? files[path], fetch)
  expect(twice).toEqual(once)
})

test('never accepts bytes that differ from the registry integrity', async () => {
  const { ui } = fixture()
  await expect(
    verifiedArchive(UI, '0.162.23', registry([ui], { integrity: `sha512-${'C'.repeat(86)}==` }))
  ).rejects.toThrow('do not match the registry')
})

test('refuses an archive that names another version', async () => {
  const wrong = { ...publish(UI, '0.162.24'), version: '0.162.23' }
  await expect(verifiedArchive(UI, '0.162.23', registry([wrong]))).rejects.toThrow(
    'names another package or version'
  )
})

test('refuses a lock whose web workspace version moved away from its manifest', () => {
  expect(() => restoreReleaseMarker(LOCK(false), '0.92.0')).toThrow('package.json says 0.92.0')
  expect(restoreReleaseMarker(LOCK(true), '0.91.0')).toBe(LOCK(true))
})

test('reads regular files from a tar archive', () => {
  const files = readTar(new Uint8Array(tar({ 'package/a': 'x', 'package/b': 'yz' })))
  expect(new TextDecoder().decode(files.get('package/b'))).toBe('yz')
})
