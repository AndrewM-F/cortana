import { parse } from '@babel/parser'
import { extname } from 'node:path'

/** Parse source without depending on the TypeScript compiler's JavaScript API. */
export function parseSource(file, source) {
  const extension = extname(file).toLowerCase()
  const typed = ['.ts', '.tsx', '.mts', '.cts'].includes(extension)
  const jsx = ['.jsx', '.tsx'].includes(extension)
  const ast = parse(source, {
    sourceFilename: file,
    sourceType: 'unambiguous',
    allowUndeclaredExports: true,
    allowReturnOutsideFunction: extension === '.cjs',
    allowNewTargetOutsideFunction: extension === '.cjs',
    plugins: [...(typed ? ['typescript'] : []), ...(jsx ? ['jsx'] : [])],
  })
  Object.defineProperty(ast, 'sourceText', { value: source })
  return ast
}

/** Visit syntax nodes with their actual parent, without traversing location metadata. */
export function visitSource(node, visit, parent = null) {
  if (!node || typeof node !== 'object' || typeof node.type !== 'string') return
  visit(node, parent)
  for (const [key, value] of Object.entries(node)) {
    if (key === 'loc' || key === 'tokens' || key === 'comments' || key === 'errors') continue
    if (Array.isArray(value)) {
      for (const child of value) visitSource(child, visit, node)
    } else visitSource(value, visit, node)
  }
}

/** Describe statically imported runtime bindings without treating type imports as runtime edges. */
export function staticRuntimeImports(ast) {
  const imports = []
  for (const declaration of ast.program.body) {
    if (declaration.type !== 'ImportDeclaration' || declaration.importKind === 'type') continue
    if (declaration.specifiers.length === 0) {
      const prefix = ast.sourceText
        .slice(declaration.start, declaration.source.start)
        .replace(/\/\*[\s\S]*?\*\/|\/\/[^\n\r]*/g, '')
        .trim()
      // Preserve the existing collector's distinction between bare imports and `import {}`.
      if (prefix === 'import')
        imports.push({ specifier: declaration.source.value, kind: 'side-effect', bindings: [] })
      continue
    }
    const bindings = []
    for (const binding of declaration.specifiers) {
      if (binding.importKind === 'type') continue
      const imported =
        binding.type === 'ImportDefaultSpecifier'
          ? 'default'
          : binding.type === 'ImportNamespaceSpecifier'
            ? '*'
            : (binding.imported.name ?? binding.imported.value)
      bindings.push({ imported, local: binding.local.name })
    }
    if (bindings.length)
      imports.push({ specifier: declaration.source.value, kind: 'bindings', bindings })
  }
  return imports
}

/** Conservatively select members used through a namespace import. */
export function selectNamespace(ast, local, ignoredBinding = null) {
  const names = new Set()
  let used = false
  let opaque = false
  let shadowed = false
  visitSource(ast, (node, parent) => {
    if (
      !parent ||
      node === ignoredBinding ||
      !['Identifier', 'JSXIdentifier'].includes(node.type) ||
      node.name !== local
    )
      return
    if (parent.type.startsWith('Import')) return
    const binding =
      (parent.type === 'VariableDeclarator' && parent.id === node) ||
      (parent.type === 'CatchClause' && parent.param === node) ||
      (/^(?:Function|Class|TSInterface|TSTypeAlias|TSEnum|TSModule)/.test(parent.type) &&
        (parent.id === node || parent.params?.includes(node)))
    if (binding) {
      shadowed = true
      return
    }
    if (['MemberExpression', 'OptionalMemberExpression'].includes(parent.type)) {
      if (parent.property === node && !parent.computed) return
      if (parent.object === node) {
        used = true
        if (!parent.computed && parent.property.type === 'Identifier')
          names.add(parent.property.name)
        else if (parent.computed && parent.property.type === 'StringLiteral')
          names.add(String(parent.property.value))
        else if (
          parent.computed &&
          parent.property.type === 'TemplateLiteral' &&
          parent.property.expressions.length === 0 &&
          typeof parent.property.quasis[0].value.cooked === 'string'
        )
          names.add(parent.property.quasis[0].value.cooked)
        else opaque = true
        return
      }
    }
    if (parent.type === 'JSXMemberExpression') {
      if (parent.property === node) return
      if (parent.object === node) {
        used = true
        names.add(parent.property.name)
        return
      }
    }
    if (parent.type === 'JSXAttribute' && parent.name === node) return
    used = true
    opaque = true
  })
  if (!used) return undefined
  return shadowed || opaque ? { kind: 'all' } : { kind: 'named', names: [...names].toSorted() }
}

/** Collect literal dynamic imports and require edges, rejecting opaque dynamic paths. */
export function dynamicRuntimeImports(ast, file) {
  const parents = new WeakMap()
  const nodes = []
  visitSource(ast, (node, parent) => {
    if (parent) parents.set(node, parent)
    if (['ImportExpression', 'CallExpression', 'OptionalCallExpression'].includes(node.type))
      nodes.push(node)
  })
  const result = []
  for (const node of nodes) {
    if (node.type === 'ImportExpression') {
      const argument = node.source
      const specifier =
        argument.type === 'StringLiteral'
          ? argument.value
          : argument.type === 'TemplateLiteral' && argument.expressions.length === 0
            ? argument.quasis[0].value.cooked
            : undefined
      if (specifier == null)
        throw new Error(
          `[cortana-ui-tailwind-sources] non-literal runtime import in ${file}; use a literal import path so shared UI sources remain discoverable`
        )
      let selection = { kind: 'all' }
      let current = node
      while (parents.has(current)) {
        current = parents.get(current)
        if (
          ['CallExpression', 'OptionalCallExpression'].includes(current.type) &&
          ['MemberExpression', 'OptionalMemberExpression'].includes(current.callee.type) &&
          !current.callee.computed &&
          current.callee.property.name === 'then'
        ) {
          const callback = current.arguments[0]
          const parameter = ['ArrowFunctionExpression', 'FunctionExpression'].includes(
            callback?.type
          )
            ? callback.params[0]
            : undefined
          if (parameter?.type === 'Identifier')
            selection = selectNamespace(callback, parameter.name, parameter) ?? selection
          else if (parameter?.type === 'ObjectPattern') {
            const names = []
            let valid = true
            for (const property of parameter.properties) {
              if (
                property.type !== 'ObjectProperty' ||
                property.computed ||
                (property.value.type !== 'Identifier' &&
                  !(
                    property.value.type === 'AssignmentPattern' &&
                    property.value.left.type === 'Identifier'
                  )) ||
                !['Identifier', 'StringLiteral', 'NumericLiteral'].includes(property.key.type)
              ) {
                valid = false
                break
              }
              names.push(String(property.key.name ?? property.key.value))
            }
            if (valid && names.length) selection = { kind: 'named', names: names.toSorted() }
          }
          break
        }
        if (current.type.endsWith('Statement') || current.type === 'Program') break
      }
      result.push({ specifier, selection })
    } else if (
      node.callee?.type === 'Identifier' &&
      node.callee.name === 'require' &&
      node.arguments[0]?.type === 'StringLiteral'
    ) {
      result.push({ specifier: node.arguments[0].value, selection: { kind: 'all' } })
    }
  }
  return result
}

function bindingNames(node) {
  if (!node) return []
  if (node.type === 'Identifier') return [node.name]
  if (node.type === 'RestElement') return bindingNames(node.argument)
  if (node.type === 'AssignmentPattern') return bindingNames(node.left)
  if (node.type === 'ArrayPattern') return node.elements.flatMap(bindingNames)
  if (node.type === 'ObjectPattern')
    return node.properties.flatMap((property) =>
      bindingNames(property.type === 'RestElement' ? property.argument : property.value)
    )
  return []
}

function declarationNames(declaration, includeModule = true) {
  if (!declaration || declaration.declare) return []
  if (declaration.type === 'VariableDeclaration')
    return declaration.declarations.flatMap((item) => bindingNames(item.id))
  if (
    [
      'FunctionDeclaration',
      'ClassDeclaration',
      'TSEnumDeclaration',
      ...(includeModule ? ['TSModuleDeclaration'] : []),
    ].includes(declaration.type)
  )
    return declaration.id?.type === 'Identifier' ? [declaration.id.name] : []
  return []
}

/** Runtime declarations exported directly with a modifier or default export. */
export function directRuntimeExports(ast) {
  const names = []
  for (const statement of ast.program.body) {
    if (statement.type === 'ExportDefaultDeclaration') {
      if (
        ['TSInterfaceDeclaration', 'TSTypeAliasDeclaration'].includes(statement.declaration.type) ||
        statement.declaration.declare
      )
        continue
      names.push(...declarationNames(statement.declaration), 'default')
    } else if (
      statement.type === 'ExportNamedDeclaration' &&
      statement.exportKind !== 'type' &&
      statement.declaration
    ) {
      names.push(...declarationNames(statement.declaration))
    } else if (statement.type === 'TSExportAssignment') names.push('default')
  }
  return names
}

/** Runtime declarations local to this module, excluding type-only declarations. */
export function hasRuntimeDeclaration(ast, name) {
  return ast.program.body.some((statement) => {
    const declaration = ['ExportDefaultDeclaration', 'ExportNamedDeclaration'].includes(
      statement.type
    )
      ? statement.declaration
      : statement
    return declarationNames(declaration, false).includes(name)
  })
}

/** Runtime re-exports, preserving aliases and type-only exclusions. */
export function runtimeReexports(ast) {
  const entries = []
  for (const statement of ast.program.body) {
    if (statement.exportKind === 'type') continue
    if (statement.type === 'ExportAllDeclaration') {
      entries.push({ kind: 'star', source: statement.source.value })
    } else if (statement.type === 'ExportNamedDeclaration' && !statement.declaration) {
      const first = entries.length
      for (const specifier of statement.specifiers) {
        if (specifier.exportKind === 'type') continue
        const exported = specifier.exported.name ?? specifier.exported.value
        if (specifier.type === 'ExportNamespaceSpecifier') {
          entries.push({ kind: 'namespace', source: statement.source?.value, exported })
        } else if (specifier.type === 'ExportSpecifier') {
          entries.push({
            kind: 'named',
            source: statement.source?.value,
            exported,
            imported: specifier.local.name ?? specifier.local.value,
          })
        }
      }
      if (statement.source && entries.length === first)
        entries.push({ kind: 'empty', source: statement.source.value })
    }
  }
  return entries
}

export function defaultExport(ast) {
  const statement = ast.program.body.find(
    (item) => item.type === 'ExportDefaultDeclaration' || item.type === 'TSExportAssignment'
  )
  if (!statement) return undefined
  if (statement.type === 'TSExportAssignment') return { kind: 'expression' }
  if (
    ['TSInterfaceDeclaration', 'TSTypeAliasDeclaration'].includes(statement.declaration.type) ||
    statement.declaration.declare
  )
    return undefined
  return statement.declaration.type === 'Identifier'
    ? { kind: 'identifier', name: statement.declaration.name }
    : { kind: 'expression' }
}
