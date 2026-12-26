import { expect, test } from 'bun:test'
import { readdir, readFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { expandPalette, transformThemeModule, unpackSyntax } from './theme-catalogue-data'

const uiPackage = fileURLToPath(import.meta.resolve('@adea-ai/ui/package.json'))
const themesDir = join(
  dirname(Bun.resolveSync('@adea-ai/themes', dirname(uiPackage))),
  'generated/themes'
)

type Theme = Record<string, unknown> & { provenance: Record<string, unknown> }

const palette = (packed: string) => packed

function evaluate(code: string): Theme {
  const body = code.replace(/^import .*$/gm, '').replace('export default', 'return')
  return new Function('unpackThemeColors', 'unpackAnsi', 'unpackSyntax', 'expandPalette', body)(
    palette,
    palette,
    unpackSyntax,
    expandPalette
  ) as Theme
}

test('every generated theme keeps its colours, names and credit', async () => {
  const files = (await readdir(themesDir)).filter((file) => file.endsWith('.js'))
  expect(files.length).toBeGreaterThan(30)
  for (const file of files) {
    const source = await readFile(join(themesDir, file), 'utf8')
    const transformed = transformThemeModule(source)
    if (!transformed) throw new Error(`expected ${file} to transform`)

    const { tags: _tags, syntaxProvenance: _syntax, provenance, ...data } = evaluate(source)
    const { project, url, license } = provenance
    const compact = evaluate(transformed)
    expect(compact).toEqual({ ...data, provenance: { project, url, license } })
    expect(Object.keys(compact['syntax'] ?? {})).toEqual(Object.keys(data['syntax'] ?? {}))
  }
})

test('packs only palettes that round-trip with identical decimal text', async () => {
  const source = await readFile(join(themesDir, 'nord.js'), 'utf8')
  expect(transformThemeModule(source)).toContain('colors: unpackThemeColors(expandPalette(')
  for (const replacement of ['0.32441', '0.32440']) {
    const changed = source.replace(
      /unpackThemeColors\("[\d.]+ /,
      `unpackThemeColors("${replacement} `
    )
    const transformed = transformThemeModule(changed)
    if (!transformed) throw new Error('expected Nord to transform')
    expect(transformed).toContain(`colors: unpackThemeColors("${replacement} `)
    expect(evaluate(transformed)['colors']).toBe(evaluate(changed)['colors'])
  }
})

test('packs syntax colours only in the shape it can rebuild', async () => {
  const source = await readFile(join(themesDir, 'nord.js'), 'utf8')
  expect(transformThemeModule(source)).toContain("syntax: unpackSyntax('81a1c181a1c1a3be8c")
  const alpha = source.replace('"keyword": "#81a1c1"', '"keyword": "#81a1c1ff"')
  const kept = transformThemeModule(alpha)
  expect(kept).toContain('"syntax": {"keyword":"#81a1c1ff"')
  expect(kept).not.toContain('unpackSyntax(')
})

test('leaves modules it does not recognise untouched', () => {
  expect(transformThemeModule('export default {}')).toBeNull()
})
