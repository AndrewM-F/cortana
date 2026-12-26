import MagicStringEditor from 'magic-string'
import { parseAst, type Plugin } from 'vite'

type Ast = {
  type: string
  start: number
  end: number
  [key: string]: unknown
}

const identifierCharacters = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ$_'
const reserved = new Set(['do', 'if', 'in', 'of', 'as'])
const symbolCandidates = [
  ...identifierCharacters,
  ...[...identifierCharacters].flatMap((first) =>
    [...identifierCharacters].map((second) => first + second)
  ),
].filter((name) => !reserved.has(name))

function isAst(value: unknown): value is Ast {
  return !!value && typeof value === 'object' && 'type' in value && typeof value.type === 'string'
}

function poolableValue(node: Ast, parent: Ast, field: string, raw: string) {
  if (raw.length < 6 || /!~\{|[./]?[\\/]assets[\\/]|^.\.[\\/]|^.[\\/]/.test(raw)) return false
  if (
    /^(?:Import|Export|Tag|Directive|ExpressionStatement|MethodDefinition|PropertyDefinition)/.test(
      parent.type
    )
  )
    return false // Preserve directives, module dependencies and non-expression keys.
  if (parent.type === 'Property' && field === 'key') return false
  if (parent.type === 'NewExpression' && field === 'callee') return false
  return (
    (node.type === 'Literal' && typeof node.value === 'string') ||
    (node.type === 'TemplateLiteral' &&
      Array.isArray(node.expressions) &&
      node.expressions.length === 0)
  )
}

type ChunkImports = { imports: string[] }

export function poolChunkStrings(
  code: string,
  fileName: string,
  entry?: { imports: string[]; chunks: Record<string, ChunkImports | undefined> }
) {
  // An entry importing only leaf chunks cannot be called through a static
  // cycle before its constants initialize. Keep hoisted accessors elsewhere.
  const useConstants = entry?.imports.every((id) => entry.chunks[id]?.imports.length === 0)
  const tree = parseAst(code)
  const candidates = new Map<string, Ast[]>()
  const identifiers = new Set<string>()
  function collect(node: Ast, parent?: Ast, field = '') {
    if (node.type === 'Identifier' && typeof node.name === 'string') identifiers.add(node.name)
    if (parent && (node.type === 'Literal' || node.type === 'TemplateLiteral')) {
      const raw = code.slice(node.start, node.end)
      if (poolableValue(node, parent, field, raw)) {
        const entries = candidates.get(raw)
        if (entries) entries.push(node)
        else candidates.set(raw, [node])
      }
    }
    for (const [name, value] of Object.entries(node)) {
      if (Array.isArray(value)) {
        for (const child of value) if (isAst(child)) collect(child, node, name)
      } else if (isAst(value)) collect(value, node, name)
    }
  }
  if (!isAst(tree)) return null
  collect(tree)

  const available = symbolCandidates.filter((name) => !identifiers.has(name))
  const sorted = [...candidates].toSorted(
    ([a, left], [b, right]) => right.length * (b.length - 4) - left.length * (a.length - 4)
  )
  const output = new MagicStringEditor(code)
  let declarations = ''
  let index = 0
  for (const [raw, nodes] of sorted) {
    // Pooling pairs as constants saves raw bytes but grows the compressed entry.
    if (nodes.length < (useConstants ? 3 : 2)) continue
    const name = available[index]
    if (!name) break
    const declaration = useConstants
      ? `${index ? ',' : 'const '}${name}=${raw}`
      : `function ${name}(){return ${raw}}`
    const reference = useConstants ? name : `${name}()`
    const changes = nodes.map(({ start, end }) => ({
      start,
      end,
      // Quotes separate tokens on either side, e.g. return"x" and "x"in obj.
      value:
        (/[\p{ID_Continue}$]/u.test(code[start - 1] ?? '') ? ' ' : '') +
        reference +
        (useConstants && /[\p{ID_Continue}$]/u.test(code[end] ?? '') ? ' ' : ''),
    }))
    const savings =
      nodes.length * Buffer.byteLength(raw) -
      changes.reduce((bytes, { value }) => bytes + value.length, 0)
    const terminator = useConstants && !index ? 1 : 0
    if (savings <= Buffer.byteLength(declaration) + terminator) continue

    index++
    declarations += declaration
    for (const { start, end, value } of changes) output.overwrite(start, end, value)
  }
  if (!declarations) return null
  if (useConstants) declarations += ';'
  const firstStatement = tree.body.find((node) => !('directive' in node && node.directive))
  output.appendLeft(firstStatement?.start ?? code.length, `\n${declarations}`)
  return {
    code: output.toString(),
    map: output.generateMap({ hires: true, source: fileName }),
  }
}

/** Pool repeated static literals after Vite’s minifier, before chunk hashes are finalized. */
export function poolStaticStrings(): Plugin {
  return {
    name: 'cortana-pool-static-strings',
    apply: 'build',
    enforce: 'post',
    renderChunk: {
      order: 'post',
      handler(code, chunk, _options, meta) {
        return poolChunkStrings(
          code,
          chunk.fileName,
          chunk.isEntry ? { imports: chunk.imports, chunks: meta.chunks } : undefined
        )
      },
    },
  }
}
