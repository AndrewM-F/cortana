import { expect, test } from 'bun:test'
import { readFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createRoot, createSignal, flush } from 'solid-js'
import { effect, insert, mergeProps, setAttribute, spread, template } from '@solidjs/web'
import { LUCIDE_ICON_RENDERER, transformLucideIconModule } from './lucide-icon-data'

const lucideDir = dirname(fileURLToPath(import.meta.resolve('@lucide/solid')))

test('compacts @lucide/solid v1.92+ icon modules and preserves aliases and unquoted attributes', async () => {
  const searchSource = await readFile(join(lucideDir, 'icons/search.mjs'), 'utf8')
  const searchTransformed = transformLucideIconModule(searchSource)
  if (!searchTransformed) throw new Error('expected search icon to transform')
  expect(searchTransformed).toContain(`import { createIcon } from '${LUCIDE_ICON_RENDERER}';`)
  expect(searchTransformed).toContain("createIcon('search',")
  expect(searchTransformed).toContain('<circle cx=11 cy=11 r=8 />')
  expect(searchTransformed).not.toContain('size: 24')
  expect(Buffer.byteLength(searchTransformed)).toBeLessThan(Buffer.byteLength(searchSource))

  const aliasSource = await readFile(join(lucideDir, 'icons/square-arrow-left.mjs'), 'utf8')
  const aliasTransformed = transformLucideIconModule(aliasSource)
  if (!aliasTransformed) throw new Error('expected aliased icon to transform')
  expect(aliasTransformed).toContain("aliases: ['arrow-left-square']")
  expect(aliasTransformed).not.toContain('size: 24')
})

test('leaves non-icon or unexpected modules untouched', async () => {
  const indexSource = await readFile(join(lucideDir, 'icons/index.mjs'), 'utf8')
  expect(transformLucideIconModule(indexSource)).toBeNull()
  expect(transformLucideIconModule('export default function Custom() {}')).toBeNull()
})

test('rendered icon matches @lucide/solid DOM, attributes, vector-effect, and children', async () => {
  const { default: useLucideIcon } = await import(join(lucideDir, 'useLucideIcon.mjs'))
  const { default: OriginalSearch } = await import(join(lucideDir, 'icons/search.mjs'))

  const createIcon = (data: string | { name: string; aliases?: string[] }, markup: string) => {
    const iconData = typeof data === 'string' ? { name: data } : data
    const tmpl = template('<svg>' + markup + '</svg>')
    return (props: Record<string, unknown>) => {
      const icon = useLucideIcon(props, iconData)
      const svg = tmpl() as SVGSVGElement
      const children = [...svg.childNodes] as Element[]
      effect(
        () => icon.vectorEffect(),
        (value: string | undefined) => {
          for (const el of children) setAttribute(el, 'vector-effect', value as string)
        }
      )
      spread(
        svg,
        mergeProps(() => icon.attributes()),
        true
      )
      if ('children' in props) insert(svg, () => props.children, null)
      return svg
    }
  }

  const CompactSearch = createIcon(
    'search',
    '<path d="m21 21-4.34-4.34"/><circle cx=11 cy=11 r=8 />'
  )

  createRoot((dispose) => {
    const [nonScaling, setNonScaling] = createSignal(false)
    const props = {
      size: 16,
      class: 'custom',
      get nonScalingStroke() {
        return nonScaling()
      },
    }
    const orig = OriginalSearch(props) as SVGSVGElement
    const compact = CompactSearch(props)
    flush()

    expect(compact.getAttribute('viewBox')).toBe(orig.getAttribute('viewBox'))
    expect(compact.getAttribute('width')).toBe(orig.getAttribute('width'))
    expect(compact.getAttribute('height')).toBe(orig.getAttribute('height'))
    expect(compact.getAttribute('class')).toBe(orig.getAttribute('class'))
    expect(compact.children.length).toBe(2)
    expect(compact.children[0]?.tagName.toLowerCase()).toBe('path')
    expect(compact.children[0]?.getAttribute('d')).toBe('m21 21-4.34-4.34')
    expect(compact.children[1]?.tagName.toLowerCase()).toBe('circle')
    expect(compact.children[1]?.getAttribute('r')).toBe('8')
    expect(compact.children[0]?.getAttribute('vector-effect')).toBeNull()

    setNonScaling(true)
    flush()
    expect(compact.children[0]?.getAttribute('vector-effect')).toBe('non-scaling-stroke')
    expect(compact.children[1]?.getAttribute('vector-effect')).toBe('non-scaling-stroke')
    expect(orig.children[0]?.getAttribute('vector-effect')).toBe('non-scaling-stroke')

    const title = document.createElementNS('http://www.w3.org/2000/svg', 'title')
    title.textContent = 'Find'
    const withChild = CompactSearch({ children: title })
    flush()
    expect(withChild.children.length).toBe(3)
    expect(withChild.lastElementChild?.tagName.toLowerCase()).toBe('title')
    expect(withChild.lastElementChild?.textContent).toBe('Find')

    dispose()
  })
})
