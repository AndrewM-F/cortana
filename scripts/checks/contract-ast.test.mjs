import { expect, test } from 'bun:test'
import {
  contractComments,
  contractInitializers,
  parseContractJsonc,
  parseContractSource,
  visitContractAst,
} from './contract-ast.mjs'

test('resolves lexical bindings while respecting parameter and destructuring shadowing', () => {
  const ast = parseContractSource(
    'scope.ts',
    `
const tag = 'button'
function f(tag: string) { return tag }
function g({ tag }: { tag: string }) { return tag }
const use = tag
`
  )
  const lookup = contractInitializers(ast)
  const references = []
  visitContractAst(ast, (node) => {
    if (node.type === 'ReturnStatement') references.push(node.argument)
    if (node.type === 'VariableDeclarator' && node.id.name === 'use') references.push(node.init)
  })
  expect(lookup(references[0])).toBeUndefined()
  expect(lookup(references[1])).toBeUndefined()
  expect(lookup(references[2]).value).toBe('button')
})

test('reads commented and trailing-comma JSONC without evaluating expressions', () => {
  const config = parseContractJsonc(`{
    // Comments and trailing commas are valid in tsconfig files.
    "compilerOptions": { "paths": { "@adea-ai/ui/*": ["./local/*",], }, },
  }`)
  expect(config.compilerOptions.paths['@adea-ai/ui/*']).toEqual(['./local/*'])
  for (const source of [
    '{"x": dangerous()}',
    '{"x": undefined}',
    '{unquoted: 1}',
    "{'x': 1}",
    '{"x": [1,,2]}',
    '{"x": "\\x61"}',
    '({"compilerOptions":{}})',
    '{"compilerOptions":{"x":(1)}}',
  ])
    expect(() => parseContractJsonc(source)).toThrow()
})

test('parses TSX with undeclared exports and retains source locations', () => {
  const source = 'export { Missing }\nexport const View = () => <UI.Button />'
  const ast = parseContractSource('fixture.tsx', source)
  const names = []
  visitContractAst(ast, (node) => {
    if (node.type === 'JSXIdentifier') names.push([node.name, node.loc.start.line])
  })
  expect(names).toEqual([
    ['UI', 2],
    ['Button', 2],
  ])
  expect(() => parseContractSource('bad.tsx', 'const x = <UI.Button>')).toThrow()
})

test('accepts CommonJS wrapper syntax without interpreting string literals as comments', () => {
  const ast = parseContractSource(
    'wrapper.cjs',
    'if (new.target) return; module.exports = "// safe"'
  )
  expect(ast.program.body).toHaveLength(2)
  expect(contractComments('wrapper.cjs', 'return "// not a directive"')).toEqual([])
})

test('collects comments without mistaking string, template, regexp or CSS content for comments', () => {
  const js = `const a = '// eslint-disable adea/no-class-list'
const b = \`/* oxlint-disable */\`
const c = /\\/\\*not-a-comment/
// eslint-disable-next-line adea/no-class-list
export const X = <div />`
  const comments = contractComments('fixture.tsx', js)
  expect(comments).toHaveLength(1)
  expect(js.slice(0, comments[0].offset).split('\n')).toHaveLength(4)
  const css = `a::before { content: "/* oxlint-disable */" }\n/* eslint-disable adea/no-class-list */`
  expect(contractComments('fixture.css', css)).toEqual([
    { text: ' eslint-disable adea/no-class-list ', offset: css.indexOf('\n') + 1 },
  ])
  expect(() => contractComments('broken.css', '/* unfinished')).toThrow()
  expect(() => contractComments('broken.css', 'a { content: "unfinished')).toThrow()
})
