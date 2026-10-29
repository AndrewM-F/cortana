import { expect, test } from 'bun:test'
import {
  directRuntimeExports,
  dynamicRuntimeImports,
  hasRuntimeDeclaration,
  parseSource,
  runtimeReexports,
  selectNamespace,
  staticRuntimeImports,
  visitSource,
} from './source-parser.mjs'

test('classifies re-exports, excluding types and allowing unresolved local names', () => {
  const ast = parseSource(
    'exports.ts',
    `export { missing as renamed }
export { Button as Action, type Props } from './ui'
export * from './other'
export * as Namespace from './namespace'
export { type Only } from './types'`
  )
  expect(runtimeReexports(ast)).toEqual([
    { kind: 'named', source: undefined, exported: 'renamed', imported: 'missing' },
    { kind: 'named', source: './ui', exported: 'Action', imported: 'Button' },
    { kind: 'star', source: './other' },
    { kind: 'namespace', source: './namespace', exported: 'Namespace' },
    { kind: 'empty', source: './types' },
  ])
})

test('classifies direct runtime exports and local declarations without type-only declarations', () => {
  const ast = parseSource(
    'exports.ts',
    `export interface Shape {}
export declare const ambient: number
export const { a: renamed, nested: [child] } = value
export default function Widget() {}
const local = 1
type Only = string`
  )
  expect(directRuntimeExports(ast)).toEqual(['renamed', 'child', 'Widget', 'default'])
  expect(hasRuntimeDeclaration(ast, 'local')).toBe(true)
  expect(hasRuntimeDeclaration(ast, 'Only')).toBe(false)
  expect(hasRuntimeDeclaration(ast, 'ambient')).toBe(false)
})

test('does not treat a default interface as a runtime export', () => {
  const ast = parseSource('interface.ts', 'export default interface Shape { value: string }')
  expect(directRuntimeExports(ast)).toEqual([])
})

test('tracks lazy and require edges and rejects opaque dynamic imports', () => {
  const ast = parseSource(
    'lazy.tsx',
    "const a = import('./ui').then(m => m.Button); const b = import('./other').then(({Input}) => Input); const c = require('./side')"
  )
  expect(dynamicRuntimeImports(ast, 'lazy.tsx')).toEqual([
    { specifier: './ui', selection: { kind: 'named', names: ['Button'] } },
    { specifier: './other', selection: { kind: 'named', names: ['Input'] } },
    { specifier: './side', selection: { kind: 'all' } },
  ])
  expect(() => dynamicRuntimeImports(parseSource('bad.ts', 'import(path)'), 'bad.ts')).toThrow(
    /non-literal runtime import/
  )
})

test('preserves selective lazy imports through optional calls and optional members', () => {
  for (const source of [
    "import('./ui').then?.(m => m.Button)",
    "import('./ui')?.then(m => m.Button)",
  ]) {
    expect(dynamicRuntimeImports(parseSource('lazy.ts', source), 'lazy.ts')).toEqual([
      { specifier: './ui', selection: { kind: 'named', names: ['Button'] } },
    ])
  }
})

test('preserves type-only and runtime imports alongside TSX and source locations', () => {
  const source =
    "import type { A } from './types'\nimport { type B, C } from './ui'\nexport const x = <C />\n"
  const ast = parseSource('fixture.tsx', source)
  const [typeImport, mixedImport, declaration] = ast.program.body
  expect(typeImport.importKind).toBe('type')
  expect(mixedImport.specifiers.map((item) => item.importKind)).toEqual(['type', 'value'])
  expect(declaration.loc.start.line).toBe(3)
  expect(source.slice(declaration.start, declaration.end)).toContain('<C />')
})

test('exposes nested bindings and their distinct lexical parents', () => {
  const ast = parseSource('fixture.ts', 'const ui = 1; function f(ui: number) { return ui }')
  const matches = []
  visitSource(ast, (node, parent) => {
    if (node.type === 'Identifier' && node.name === 'ui') matches.push(parent.type)
  })
  expect(matches).toEqual(['VariableDeclarator', 'FunctionDeclaration', 'ReturnStatement'])
})

test('rejects malformed TSX instead of returning a partial successful parse', () => {
  expect(() => parseSource('broken.tsx', 'export const x = <Button>')).toThrow()
})

test('distinguishes runtime edges from type-only imports and keeps aliases', () => {
  const ast = parseSource(
    'imports.tsx',
    `import type { Gone } from './gone'
import { type X, Button as Action } from './ui'
import * as Icons from './icons'
import Primary from './default'
import './effects'
import /* comment */ './other-effects'
import {} from './empty'
import { type Only } from './only'`
  )
  expect(staticRuntimeImports(ast)).toEqual([
    { specifier: './ui', kind: 'bindings', bindings: [{ imported: 'Button', local: 'Action' }] },
    { specifier: './icons', kind: 'bindings', bindings: [{ imported: '*', local: 'Icons' }] },
    {
      specifier: './default',
      kind: 'bindings',
      bindings: [{ imported: 'default', local: 'Primary' }],
    },
    { specifier: './effects', kind: 'side-effect', bindings: [] },
    { specifier: './other-effects', kind: 'side-effect', bindings: [] },
  ])
})

test('selects JSX namespace members and fails conservatively on shadowing or opaque use', () => {
  const selective = parseSource(
    'fixture.tsx',
    "import * as UI from './ui'; const x = <UI.Button />"
  )
  expect(selectNamespace(selective, 'UI')).toEqual({ kind: 'named', names: ['Button'] })
  const shadowed = parseSource(
    'fixture.tsx',
    "import * as UI from './ui'; function f(UI: unknown) { return UI }; const x = <UI.Button />"
  )
  expect(selectNamespace(shadowed, 'UI')).toEqual({ kind: 'all' })
  const computed = parseSource('fixture.tsx', "import * as UI from './ui'; const x = UI[key]")
  expect(selectNamespace(computed, 'UI')).toEqual({ kind: 'all' })
  const numeric = parseSource('fixture.tsx', "import * as UI from './ui'; const x = UI[123]")
  expect(selectNamespace(numeric, 'UI')).toEqual({ kind: 'all' })
  const optional = parseSource(
    'fixture.tsx',
    "import * as UI from './ui'; const x = UI?.['Button']"
  )
  expect(selectNamespace(optional, 'UI')).toEqual({ kind: 'named', names: ['Button'] })
  const template = parseSource('fixture.tsx', "import * as UI from './ui'; const x = UI[`Button`]")
  expect(selectNamespace(template, 'UI')).toEqual({ kind: 'named', names: ['Button'] })
  const exported = parseSource('fixture.ts', "import * as UI from './ui'; export { UI }")
  expect(selectNamespace(exported, 'UI')).toEqual({ kind: 'all' })
})
