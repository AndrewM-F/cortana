import { parse, parseExpression } from '@babel/parser'
import { extname } from 'node:path'

/** Parse contract inputs without depending on the TypeScript compiler API. */
export function parseContractSource(path, source) {
  const extension = extname(path).toLowerCase()
  const typed = ['.ts', '.tsx', '.mts', '.cts'].includes(extension)
  const jsx = ['.jsx', '.tsx'].includes(extension)
  return parse(source, {
    sourceFilename: path,
    sourceType: 'unambiguous',
    allowUndeclaredExports: true,
    allowReturnOutsideFunction: true,
    allowNewTargetOutsideFunction: true,
    plugins: [...(typed ? ['typescript'] : []), ...(jsx ? ['jsx'] : [])],
  })
}

export function visitContractAst(node, visit, parent = null) {
  if (!node || typeof node !== 'object' || typeof node.type !== 'string') return
  visit(node, parent)
  for (const [key, value] of Object.entries(node)) {
    if (
      [
        'loc',
        'tokens',
        'comments',
        'errors',
        'leadingComments',
        'trailingComments',
        'innerComments',
      ].includes(key)
    )
      continue
    if (Array.isArray(value)) {
      for (const child of value) visitContractAst(child, visit, node)
    } else visitContractAst(value, visit, node)
  }
}

/** Return actual comments, never comment-like text embedded in strings or templates. */
export function contractComments(path, source) {
  if (extname(path).toLowerCase() !== '.css') {
    const ast = parseContractSource(path, source)
    return ast.comments.map((comment) => ({ text: comment.value, offset: comment.start }))
  }
  const comments = []
  for (let offset = 0; offset < source.length; offset++) {
    const character = source[offset]
    if (character === '"' || character === "'") {
      const quote = character
      let closed = false
      for (offset++; offset < source.length; offset++) {
        if (source[offset] === '\\') offset++
        else if (source[offset] === quote) {
          closed = true
          break
        }
      }
      if (!closed) throw new SyntaxError('Unterminated CSS string')
    } else if (character === '/' && source[offset + 1] === '*') {
      const end = source.indexOf('*/', offset + 2)
      if (end < 0) throw new SyntaxError('Unterminated CSS comment')
      comments.push({ text: source.slice(offset + 2, end), offset })
      offset = end + 1
    }
  }
  return comments
}

/** Parse JSONC as data only: reject JavaScript expressions and executable object members. */
function jsoncValue(node) {
  if (node.extra?.parenthesized) throw new SyntaxError('Parenthesized expressions are not JSONC')
  if (node.type === 'StringLiteral' && node.extra.raw.startsWith('"'))
    return JSON.parse(node.extra.raw)
  if (
    node.type === 'NumericLiteral' &&
    /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/.test(node.extra.raw)
  )
    return node.value
  if (node.type === 'BooleanLiteral') return node.value
  if (node.type === 'NullLiteral') return null
  if (
    node.type === 'UnaryExpression' &&
    node.operator === '-' &&
    node.argument.type === 'NumericLiteral'
  )
    return -jsoncValue(node.argument)
  if (node.type === 'ArrayExpression')
    return node.elements.map((item) => {
      if (!item) throw new SyntaxError('Array holes are not JSONC')
      return jsoncValue(item)
    })
  if (node.type === 'ObjectExpression') {
    const object = Object.create(null)
    for (const property of node.properties) {
      if (
        property.type !== 'ObjectProperty' ||
        property.computed ||
        property.shorthand ||
        property.key.type !== 'StringLiteral' ||
        !property.key.extra.raw.startsWith('"')
      )
        throw new SyntaxError('Expected a quoted JSONC property')
      object[JSON.parse(property.key.extra.raw)] = jsoncValue(property.value)
    }
    return object
  }
  throw new SyntaxError('Expected a JSONC value')
}

export function parseContractJsonc(source) {
  return jsoncValue(parseExpression(source))
}

function patternBindings(node) {
  if (!node) return []
  if (node.type === 'Identifier') return [node.name]
  if (node.type === 'RestElement') return patternBindings(node.argument)
  if (node.type === 'AssignmentPattern') return patternBindings(node.left)
  if (node.type === 'ArrayPattern') return node.elements.flatMap(patternBindings)
  if (node.type === 'ObjectPattern')
    return node.properties.flatMap((item) =>
      patternBindings(item.type === 'RestElement' ? item.argument : item.value)
    )
  if (node.type === 'TSParameterProperty') return patternBindings(node.parameter)
  return []
}

function visitChildren(node, callback) {
  for (const [key, value] of Object.entries(node)) {
    if (
      [
        'loc',
        'tokens',
        'comments',
        'errors',
        'leadingComments',
        'trailingComments',
        'innerComments',
      ].includes(key)
    )
      continue
    if (Array.isArray(value)) for (const child of value) callback(child)
    else callback(value)
  }
}

/** Model the checker's lexical shadowing and conservative initializer lookup. */
export function contractInitializers(ast, { includeMutable = false } = {}) {
  const shadowed = Symbol('shadowed')
  const scopes = new WeakMap()
  const scopeAt = new WeakMap()
  const functionTypes = new Set([
    'FunctionDeclaration',
    'FunctionExpression',
    'ArrowFunctionExpression',
    'ObjectMethod',
    'ClassMethod',
    'ClassPrivateMethod',
  ])
  const scopeTypes = new Set([
    'Program',
    'BlockStatement',
    'StaticBlock',
    'ForStatement',
    'ForInStatement',
    'ForOfStatement',
    'CatchClause',
    'ClassDeclaration',
    'ClassExpression',
    ...functionTypes,
  ])
  const add = (scope, name, initializer = shadowed) => {
    const bindings = scopes.get(scope).bindings
    bindings.set(name, bindings.has(name) ? shadowed : (initializer ?? shadowed))
  }
  const walk = (node, parent, scope) => {
    if (!node || typeof node !== 'object' || typeof node.type !== 'string') return
    if (node.type === 'SwitchStatement') {
      // The discriminant is evaluated outside the switch's case-block scope.
      scopeAt.set(node, scope)
      walk(node.discriminant, node, scope)
      scopes.set(node, { parent: scope, bindings: new Map() })
      for (const item of node.cases) walk(item, node, node)
      return
    }
    if (scopeTypes.has(node.type)) {
      if (node.type === 'FunctionDeclaration' && node.id) add(scope, node.id.name)
      if (node.type === 'ClassDeclaration' && node.id) add(scope, node.id.name)
      const previous = scope
      scope = node
      scopes.set(node, { parent: previous, bindings: new Map() })
      if (functionTypes.has(node.type)) {
        if (node.type === 'FunctionExpression' && node.id) add(scope, node.id.name)
        for (const parameter of node.params ?? [])
          for (const name of patternBindings(parameter)) add(scope, name)
      } else if (node.type === 'CatchClause') {
        for (const name of patternBindings(node.param)) add(scope, name)
      } else if (['ClassDeclaration', 'ClassExpression'].includes(node.type) && node.id)
        add(scope, node.id.name)
    }
    scopeAt.set(node, scope)
    if (node.type === 'VariableDeclarator' && parent?.type === 'VariableDeclaration') {
      let owner = scope
      if (parent.kind === 'var')
        while (owner && owner.type !== 'Program' && !functionTypes.has(owner.type))
          owner = scopes.get(owner)?.parent
      for (const name of patternBindings(node.id))
        add(
          owner,
          name,
          (parent.kind === 'const' || includeMutable) && node.id.type === 'Identifier'
            ? node.init
            : shadowed
        )
    } else if (node.type === 'ImportDeclaration') {
      for (const specifier of node.specifiers) add(scope, specifier.local.name)
    }
    visitChildren(node, (child) => walk(child, node, scope))
  }
  walk(ast.program, null, null)
  return (identifier) => {
    let scope = scopeAt.get(identifier)
    while (scope) {
      const info = scopes.get(scope)
      const binding = info.bindings.get(identifier.name)
      if (binding !== undefined) return binding === shadowed ? undefined : binding
      scope = info.parent
    }
    return undefined
  }
}
