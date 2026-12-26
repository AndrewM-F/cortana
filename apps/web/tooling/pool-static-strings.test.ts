import { expect, test } from 'bun:test'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { poolChunkStrings } from './pool-static-strings'

const repeated = 'this long text appears several times in the same emitted chunk'

test('preserves directives, expression values, keys, templates and literal asset paths', async () => {
  const raw = JSON.stringify(repeated)
  const code = [
    '"use client"',
    'const a=0;',
    `function value(){return${raw}}`,
    'const tag=(parts)=>parts.raw[0];',
    'export const actual=[value(),' +
      raw +
      ',{[' +
      raw +
      ']:' +
      raw +
      '},tag`' +
      repeated +
      '`,typeof' +
      raw +
      '];',
    'export const assets=["./assets/unchanged-file.js","./assets/unchanged-file.js"];',
    'export const assetHash=["!~{opaque-hash-placeholder}~","!~{opaque-hash-placeholder}~"];',
  ].join('\n')
  const result = poolChunkStrings(code, 'fixture.mjs')
  if (!result) throw new Error('expected pooled strings')
  expect(result.code.startsWith('"use client"')).toBe(true)
  expect(result.code).toContain('tag`' + repeated + '`')
  expect(result.code).toContain('[' + raw + ']:')
  expect(result.code).toContain('["./assets/unchanged-file.js","./assets/unchanged-file.js"]')
  expect(result.code).toContain('["!~{opaque-hash-placeholder}~","!~{opaque-hash-placeholder}~"]')
  expect(Buffer.byteLength(result.code)).toBeLessThan(Buffer.byteLength(code))
  expect(result.map.sources).toEqual(['fixture.mjs'])
  const module = await import(
    `data:text/javascript;base64,${Buffer.from(result.code).toString('base64')}`
  )
  expect(module.actual).toEqual([repeated, repeated, { [repeated]: repeated }, repeated, 'string'])
})

test('an entry with only leaf imports uses constants without joining adjacent tokens', async () => {
  const raw = JSON.stringify(repeated)
  const code = [
    '"use client";',
    `function read(a){return${raw}in a}`,
    `export const values=[read({[${raw}]:true}),typeof${raw},${raw}];`,
  ].join('')
  const result = poolChunkStrings(code, 'entry.mjs', {
    imports: ['runtime'],
    chunks: { runtime: { imports: [] } },
  })
  if (!result) throw new Error('expected pooled strings')
  expect(result.code).toStartWith('"use client";\nconst ')
  expect(result.map.sources).toEqual(['entry.mjs'])
  const module = await import(
    `data:text/javascript;base64,${Buffer.from(result.code).toString('base64')}`
  )
  expect(module.values).toEqual([true, 'string', repeated])
})

test('missing or non-leaf entry dependencies keep hoisted accessors', () => {
  const raw = JSON.stringify(repeated)
  const code = `export function get(){return[${raw},${raw},${raw}]}`
  const fallback = poolChunkStrings(code, 'entry.mjs')
  expect(fallback?.code).toContain('(){return ')
  for (const chunks of [{}, { consumer: { imports: ['entry.mjs'] } }]) {
    const result = poolChunkStrings(code, 'entry.mjs', { imports: ['consumer'], chunks })
    expect(result?.code).toBe(fallback?.code)
  }
})

test('uses hoisted accessors when an export is called before its module evaluates', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'cortana-bundle-cycle-'))
  const raw = JSON.stringify(repeated)
  const code = `import {read} from './consumer.mjs';
export function get(){return${raw}}
export const values=[read,${raw},${raw},${raw}];`
  const result = poolChunkStrings(code, 'entry.mjs')
  if (!result) throw new Error('expected pooled strings')
  try {
    await writeFile(join(dir, 'entry.mjs'), result.code)
    await writeFile(
      join(dir, 'consumer.mjs'),
      "import {get} from './entry.mjs'; export const read=get();"
    )
    const module = await import(pathToFileURL(join(dir, 'entry.mjs')).href)
    expect(module.values).toEqual([repeated, repeated, repeated, repeated])
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})

test('does not grow code or rewrite import specifiers', () => {
  const code =
    'import a from "./a-sufficiently-long-dependency.mjs";export const b=import("./another-long-dependency.mjs");'
  expect(poolChunkStrings(code, 'fixture.mjs')).toBeNull()
  expect(poolChunkStrings('export const one=["tiny","tiny"]', 'fixture.mjs')).toBeNull()
})
