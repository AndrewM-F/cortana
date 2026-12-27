import type { Plugin } from 'vite'

export const THEME_SYNTAX_UNPACKER = 'virtual:cortana-theme-syntax'
const THEME_MODULE =
  /[\\/]@adea-ai[\\/]themes[\\/]dist[\\/]generated[\\/]themes[\\/][a-z0-9-]+\.js$/
const PALETTE_IMPORT = /^import \{[^}]*\} from '[^']*packed-palette\.js';$/m
const THEME_LITERAL = /^const theme = (\{\n[\s\S]*?\n\});\nexport default theme;/m
const HEX_COLOUR = /^#[0-9a-f]{6}$/

/** The order the generator writes a theme's syntax colours in. */
export const SYNTAX_KEYS = [
  'keyword',
  'storage',
  'string',
  'number',
  'comment',
  'function',
  'variable',
  'parameter',
  'property',
  'field',
  'member',
  'type',
  'tag',
  'attribute',
  'operator',
  'heading',
  'link',
  'constant',
  'punctuation',
  'diffAdd',
  'diffDelete',
  'diffHunk',
]

type ThemeData = {
  colors: string
  ansi: string
  syntax?: Record<string, string>
  provenance: Record<string, unknown>
  [key: string]: unknown
}

function parseTheme(literal: string): ThemeData | null {
  const json = literal
    .replace(/^( {4}"colors": )unpackThemeColors\(("[^"\n]*")\)/m, '$1$2')
    .replace(/^( {4}"ansi": )unpackAnsi\(("[^"\n]*")\)/m, '$1$2')
  try {
    const theme = JSON.parse(json) as ThemeData
    const complete =
      typeof theme.colors === 'string' &&
      typeof theme.ansi === 'string' &&
      typeof theme.provenance === 'object' &&
      theme.provenance !== null &&
      !Array.isArray(theme.provenance)
    return complete ? theme : null
  } catch {
    return null
  }
}

/** `#81a1c1,#81a1c1,…` as one run of digits, or null when a theme does not fit that shape. */
function packSyntax(syntax: Record<string, string>): string | null {
  const keys = Object.keys(syntax)
  if (keys.length !== SYNTAX_KEYS.length || keys.some((key, i) => key !== SYNTAX_KEYS[i]))
    return null
  const colours = Object.values(syntax)
  if (!colours.every((colour) => typeof colour === 'string' && HEX_COLOUR.test(colour))) return null
  return colours.map((colour) => colour.slice(1)).join('')
}

// Generated OKLCH roles repeat the decimal points, leading zeroes and separators.
// Pack lightness, chroma and hue in 5, 4 and 5 digits respectively. Only emit
// this form when decoding restores every character of the original palette.
function paletteSource(value: string) {
  const roles = value.split('|')
  const packed = roles
    .map((role) => {
      const [lightness, chroma, hue] = role.split(' ').map(Number)
      return [
        String(Math.round(lightness * 10000)).padStart(5, '0'),
        String(Math.round(chroma * 10000)).padStart(4, '0'),
        String(Math.round(hue * 100)).padStart(5, '0'),
      ].join('')
    })
    .join('')
  if (
    !/^\d+$/.test(packed) ||
    packed.length !== roles.length * 14 ||
    expandPalette(packed) !== value
  ) {
    return JSON.stringify(value)
  }
  return `expandPalette('${packed}')`
}

export function expandPalette(packed: string) {
  const roles: string[] = []
  for (let i = 0; i < packed.length; i += 14) {
    const lightness = Number(packed.slice(i, i + 5)) / 10000
    const chroma = Number(packed.slice(i + 5, i + 9)) / 10000
    const hue = Number(packed.slice(i + 9, i + 14)) / 100
    roles.push(`${lightness} ${chroma} ${hue}`)
  }
  return roles.join('|')
}

export function transformThemeModule(code: string): string | null {
  const paletteImport = PALETTE_IMPORT.exec(code)?.[0]
  const literal = THEME_LITERAL.exec(code)?.[1]
  const theme = literal && parseTheme(literal)
  if (!paletteImport || !theme) return null

  // Build records of the theme's origin that only the generator and its checks read. The credit
  // the theme picker shows (project, url, license) stays.
  const { tags: _tags, syntaxProvenance: _syntaxProvenance, provenance, ...data } = theme
  const { bootstrappedFrom: _bootstrappedFrom, revision: _revision, ...credit } = provenance

  const fields = Object.entries({ ...data, provenance: credit }).map(([key, value]) => {
    const source = JSON.stringify(value)
    if (key === 'colors') return `colors: unpackThemeColors(${paletteSource(theme.colors)})`
    if (key === 'ansi') return `ansi: unpackAnsi(${paletteSource(theme.ansi)})`
    const syntax = key === 'syntax' && theme.syntax ? packSyntax(theme.syntax) : null
    return syntax ? `syntax: unpackSyntax('${syntax}')` : `${JSON.stringify(key)}: ${source}`
  })
  return [
    paletteImport,
    `import { expandPalette, unpackSyntax } from '${THEME_SYNTAX_UNPACKER}';`,
    `export default { ${fields.join(', ')} };`,
    '',
  ].join('\n')
}

export function unpackSyntax(packed: string): Record<string, string> {
  return Object.fromEntries(
    SYNTAX_KEYS.map((key, index) => [key, `#${packed.slice(index * 6, index * 6 + 6)}`])
  )
}

/**
 * Every generated @adea-ai/themes module repeats its 22 syntax colour names and carries origin
 * records (source revisions, digests, tags) that nothing in the browser reads. The colours are
 * packed as the package already packs its palettes and rebuilt when the catalogue loads.
 */
export function themeCatalogueData(): Plugin {
  return {
    name: 'cortana-theme-catalogue-data',
    apply: 'build',
    enforce: 'pre',
    resolveId(id) {
      if (id === THEME_SYNTAX_UNPACKER) return '\0' + id
    },
    load(id) {
      if (id !== '\0' + THEME_SYNTAX_UNPACKER) return
      return `
        const SYNTAX_KEYS = ${JSON.stringify(SYNTAX_KEYS.join())}.split(',');
        export ${expandPalette.toString()}
        export ${unpackSyntax.toString()}
      `
    },
    transform: {
      filter: { id: THEME_MODULE },
      handler(code) {
        const transformed = transformThemeModule(code)
        return transformed ? { code: transformed, map: null } : null
      },
    },
  }
}
