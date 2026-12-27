import { dirname, join } from 'node:path'
import type { Plugin } from 'vite'

export const LUCIDE_ICON_RENDERER = 'virtual:cortana-lucide-renderer'
const LUCIDE_ICON_MODULE = /[\\/]@lucide[\\/]solid[\\/]dist[\\/]esm[\\/]icons[\\/][^\\/]+\.mjs$/
const ELEMENT_TEMPLATE = /template\(`<svg>(<[^`]+>)<\/svg>`, 2\)/g
const FLAT_SVG_ELEMENT = /^<[a-zA-Z][a-zA-Z0-9-]*(?:\s+[^<>]*)?>$/
const ICON_DATA = /const iconData = (\{[\s\S]*?\});/
const DEFAULT_EXPORT = /export \{ ([A-Za-z0-9_$]+) as default \};/
const VECTOR_EFFECT_SET = /setAttribute\(_el\$\d*, "vector-effect", _v\$\);/g

function selfCloseSvgElement(element: string): string {
  // In HTML5 foreign-content parsing, an unquoted attribute right before "/>" swallows "/".
  return /["'\s]>$/.test(element) ? element.replace(/>$/, '/>') : element.replace(/>$/, ' />')
}

// Only the generated name, size and optional aliases form can safely omit size.
// Other dimensions can override the default, and "size: 24" may be part of a string.
const DEFAULT_ICON_DATA =
  /^\{\s*name:\s*('[a-z0-9-]+'),\s*size:\s*24(,\s*aliases:\s*\['[a-z0-9-]+'(?:,\s*'[a-z0-9-]+')*\])?\s*\}$/

function compactIconData(objectLiteral: string): string | null {
  const match = DEFAULT_ICON_DATA.exec(objectLiteral)
  if (!match) return null
  return match[2] ? objectLiteral.replace(/,\s*size:\s*24/, '') : match[1]
}

export function transformLucideIconModule(code: string): string | null {
  if (
    !code.includes("import useLucideIcon from '../useLucideIcon.mjs';") ||
    !code.includes('useLucideIcon(props, iconData)')
  ) {
    return null
  }
  const iconDataMatch = ICON_DATA.exec(code)
  const exportMatch = DEFAULT_EXPORT.exec(code)
  if (!iconDataMatch || !exportMatch) return null

  const templates = [...code.matchAll(ELEMENT_TEMPLATE)].map((match) => match[1])
  const vectorEffectCount = [...code.matchAll(VECTOR_EFFECT_SET)].length
  if (!templates.length || templates.length !== vectorEffectCount) return null
  if (templates.some((element) => !FLAT_SVG_ELEMENT.test(element))) return null

  const markup = templates.map(selfCloseSvgElement).join('')
  const iconArg = compactIconData(iconDataMatch[1])
  if (!iconArg) return null
  const componentName = exportMatch[1]

  return [
    `import { createIcon } from '${LUCIDE_ICON_RENDERER}';`,
    `const ${componentName} = /*#__PURE__*/ createIcon(${iconArg}, ${JSON.stringify(markup)});`,
    `export { ${componentName} as default };`,
    '',
  ].join('\n')
}

/**
 * Each @lucide/solid v1.92+ icon module repeats per-element `template()`, `effect()`,
 * `spread()`, and `insert()` wiring plus default `size: 24`. Compiling each icon's static SVG
 * children into a single shared `createIcon()` factory preserves identical DOM, reactivity,
 * `vector-effect`, and `props.children` behaviour while removing the per-glyph boilerplate.
 */
export function lucideIconData(lucideSolidModule: string): Plugin {
  return {
    name: 'cortana-lucide-icon-data',
    apply: 'build',
    enforce: 'pre',
    resolveId(id) {
      if (id === LUCIDE_ICON_RENDERER) return '\0' + id
    },
    load(id) {
      if (id !== '\0' + LUCIDE_ICON_RENDERER) return
      const useLucideIcon = JSON.stringify(join(dirname(lucideSolidModule), 'useLucideIcon.mjs'))
      return `
        import { effect, insert, mergeProps, setAttribute, spread, template } from '@solidjs/web';
        import useLucideIcon from ${useLucideIcon};
        export const createIcon = (data, markup) => {
          const iconData = typeof data === 'string' ? { name: data } : data;
          const tmpl = template('<svg>' + markup + '</svg>');
          return (props) => {
            const icon = useLucideIcon(props, iconData);
            const svg = tmpl();
            const children = [...svg.childNodes];
            effect(() => icon.vectorEffect(), (value) => {
              for (const el of children) setAttribute(el, 'vector-effect', value);
            });
            spread(svg, mergeProps(() => icon.attributes()), true);
            if ('children' in props) insert(svg, () => props.children, null);
            return svg;
          };
        };
      `
    },
    transform: {
      filter: { id: LUCIDE_ICON_MODULE },
      handler(code) {
        const transformed = transformLucideIconModule(code)
        return transformed ? { code: transformed, map: null } : null
      },
    },
  }
}
