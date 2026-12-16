#!/usr/bin/env node

import * as nativeFs from 'node:fs'
import { AsyncLocalStorage } from 'node:async_hooks'
import { dirname, relative, resolve, matchesGlob as pathMatchesGlob } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createRequire } from 'node:module'
import {
  contractComments,
  contractInitializers,
  parseContractJsonc,
  parseContractSource,
  visitContractAst,
} from './contract-ast.mjs'

/** @typedef {{existsSync: typeof nativeFs.existsSync, readFileSync: typeof nativeFs.readFileSync, readdirSync: typeof nativeFs.readdirSync}} ContractFileSystem */
const contractFileSystem = new AsyncLocalStorage()
/** @type {typeof nativeFs.existsSync} */
const existsSync = (...args) => (contractFileSystem.getStore() ?? nativeFs).existsSync(...args)
/** @type {typeof nativeFs.readFileSync} */
const readFileSync = (...args) => (contractFileSystem.getStore() ?? nativeFs).readFileSync(...args)
/** @type {typeof nativeFs.readdirSync} */
const readdirSync = (...args) => (contractFileSystem.getStore() ?? nativeFs).readdirSync(...args)

const defaultRoot = resolve(dirname(fileURLToPath(import.meta.url)), '../..')
const sourceRootPath = 'apps/web/src'
const rawControls = new Set([
  'a',
  'button',
  'details',
  'fieldset',
  'legend',
  'input',
  'kbd',
  'meter',
  'progress',
  'table',
  'label',
  'option',
  'select',
  'summary',
  'textarea',
])
const primitivePackages = [
  '@kobalte/core',
  '@corvu',
  'cmdk-solid',
  '@ark-ui',
  '@zag-js',
  '@radix-ui',
  'radix-ui',
  '@base-ui-components',
  '@base-ui',
  'class-variance-authority',
  'tailwind-variants',
  'cva',
  'clsx',
  'classnames',
  'tailwind-merge',
  'cn',
]
const sharedPackages = ['@adea-ai/ui', '@adea-ai/themes']
const sharedButtonModule = '@adea-ai/ui/components/ui/button'

const uiRules = [
  'adea/no-raw-interactive-elements',
  'adea/no-primitive-library-imports',
  'adea/no-interactive-wrappers',
  'adea/no-inline-styles',
  'adea/no-class-list',
  'adea/require-action-button-tooltip',
  'shadcn/no-restyle',
  'shadcn/no-raw-colors',
  'shadcn/no-arbitrary-values',
  'shadcn/no-inline-styles',
  'shadcn/no-unknown-classes',
  'shadcn/require-static-classes',
]
const restyleDenyCategories = ['color', 'typography', 'shape', 'effects', 'motion', 'spacing']

const removedFiles = [
  'LegacyRenderer.tsx',
  'ShadcnRenderer.tsx',
  'rendererMode.ts',
  'components/Navigation.tsx',
  'components/ui/Button.tsx',
  'components/ui/buttonClasses.ts',
  'components/m7/M7SurfacePrimitives.tsx',
  'components/m7/M7SurfacePrimitives.shadcn.ts',
  'components/shadcn/sidebar-context.ts',
  'components/shadcn/sidebar-variants.ts',
  'components/shadcn/sidebar.tsx',
  'components/shadcn/sidebar.test.tsx',
  'components/settings/field.tsx',
  'components/settings/label.tsx',
  'styles.css',
  'styles/buttons.css',
  'styles/context.css',
  'styles/responsive.css',
  'styles/settings.css',
  'styles/shell.css',
  'styles/tokens.css',
  'styles/utility.css',
  'styles/workspace.css',
]

const legacyTokens = new Set([
  '--amber',
  '--amber-soft',
  '--ink',
  '--panel',
  '--line',
  '--paper',
  '--paper-ink',
  '--surface-elevated',
  '--btn-chrome-size',
  '--btn-icon-size',
  '--btn-compact-height',
  '--btn-compact-padding',
  '--btn-action-height',
  '--btn-action-padding',
])

const colorFunction = /#[0-9a-f]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|hwb|lab|lch|oklab|oklch|color)\s*\(/i
const colorKeywords = new Set(
  `aliceblue antiquewhite aqua aquamarine azure beige bisque black blanchedalmond blue blueviolet brown burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk crimson cyan darkblue darkcyan darkgoldenrod darkgray darkgreen darkgrey darkkhaki darkmagenta darkolivegreen darkorange darkorchid darkred darksalmon darkseagreen darkslateblue darkslategray darkslategrey darkturquoise darkviolet deeppink deepskyblue dimgray dimgrey dodgerblue firebrick floralwhite forestgreen fuchsia gainsboro ghostwhite gold goldenrod gray green greenyellow grey honeydew hotpink indianred indigo ivory khaki lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral lightcyan lightgoldenrodyellow lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen lightskyblue lightslategray lightslategrey lightsteelblue lightyellow lime limegreen linen magenta maroon mediumaquamarine mediumblue mediumorchid mediumpurple mediumseagreen mediumslateblue mediumspringgreen mediumturquoise mediumvioletred midnightblue mintcream mistyrose moccasin navajowhite navy oldlace olive olivedrab orange orangered orchid palegoldenrod palegreen paleturquoise palevioletred papayawhip peachpuff peru pink plum powderblue purple rebeccapurple red rosybrown royalblue saddlebrown salmon sandybrown seagreen seashell sienna silver skyblue slateblue slategray slategrey snow springgreen steelblue tan teal thistle tomato turquoise violet wheat white whitesmoke yellow yellowgreen`.split(
    ' '
  )
)

function filesBelow(directory, includeTests = false) {
  if (!existsSync(directory)) return []
  return readdirSync(directory, { withFileTypes: true })
    .toSorted((left, right) => left.name.localeCompare(right.name))
    .flatMap((entry) => {
      const path = resolve(directory, entry.name)
      if (entry.isDirectory()) return filesBelow(path, includeTests)
      return /\.(?:css|jsx?|tsx?)$/.test(entry.name) &&
        (includeTests || !/\.test\./.test(entry.name))
        ? [path]
        : []
    })
}

export function normalizePathSeparators(path) {
  return path.replaceAll('\\', '/')
}

function relativeSourcePath(sourceRoot, file) {
  return normalizePathSeparators(relative(sourceRoot, file))
}

// Newline offsets of the last source asked about; lookups cluster by file.
let lineSource
let newlineOffsets = []

/** The 1-based line of `offset`: one more than the newlines before it. */
function lineAt(source, offset) {
  if (source !== lineSource) {
    lineSource = source
    newlineOffsets = []
    for (let index = source.indexOf('\n'); index !== -1; index = source.indexOf('\n', index + 1))
      newlineOffsets.push(index)
  }
  let low = 0
  let high = newlineOffsets.length
  while (low < high) {
    const middle = (low + high) >>> 1
    if (newlineOffsets[middle] < offset) low = middle + 1
    else high = middle
  }
  return low + 1
}

function resolveModule(file, specifier, scripts) {
  if (!specifier.startsWith('.')) return null
  const base = resolve(dirname(file), specifier)
  return (
    [
      base,
      ...['.tsx', '.ts', '.jsx', '.js'].map((extension) => `${base}${extension}`),
      ...['index.tsx', 'index.ts', 'index.jsx', 'index.js'].map((name) => resolve(base, name)),
    ].find((path) => scripts.has(path)) ?? null
  )
}

function babelReturnedJsxExpressions(node) {
  if (!node) return []
  if (node.type !== 'BlockStatement') return [node]
  const expressions = []
  const visit = (child) => {
    if (!child || typeof child !== 'object' || typeof child.type !== 'string') return
    if (
      [
        'FunctionDeclaration',
        'FunctionExpression',
        'ArrowFunctionExpression',
        'ObjectMethod',
        'ClassMethod',
        'ClassPrivateMethod',
      ].includes(child.type)
    )
      return
    if (child.type === 'ReturnStatement') {
      expressions.push(child.argument)
      return
    }
    for (const [key, value] of Object.entries(child)) {
      if (
        [
          'loc',
          'comments',
          'leadingComments',
          'trailingComments',
          'innerComments',
          'tokens',
          'errors',
        ].includes(key)
      )
        continue
      if (Array.isArray(value)) for (const item of value) visit(item)
      else visit(value)
    }
  }
  for (const statement of node.body) visit(statement)
  return expressions
}

function babelReturnedJsxTagName(node) {
  while (
    node &&
    [
      'ParenthesizedExpression',
      'TSAsExpression',
      'TSTypeAssertion',
      'TSNonNullExpression',
    ].includes(node.type)
  )
    node = node.expression
  return node?.type === 'JSXElement' ? babelJsxName(node.openingElement) : null
}

function sourceData(files) {
  const scripts = new Map()
  const data = new Map()

  for (const file of files.filter((path) => /\.[jt]sx?$/.test(path))) {
    const source = readFileSync(file, 'utf8')
    let syntax
    let parseError
    try {
      syntax = parseContractSource(file, source)
    } catch (error) {
      parseError = error.message
    }
    scripts.set(file, true)
    data.set(file, {
      source,
      syntax,
      parseError,
      shared: new Map(),
      exports: new Map(),
      localImports: [],
      aliases: [],
      wrappers: [],
      dynamicNames: new Set(['Dynamic']),
    })
  }

  for (const [file, item] of data) {
    if (!item.syntax) continue
    for (const statement of item.syntax.program.body) {
      if (statement.type === 'ImportDeclaration') {
        const moduleName = statement.source.value
        const bindings = statement.specifiers
          .filter((binding) => binding.type === 'ImportSpecifier')
          .map((binding) => ({
            local: binding.local.name,
            imported: binding.imported.name ?? binding.imported.value,
          }))
        if (moduleName.startsWith('@adea-ai/ui/components/')) {
          for (const binding of bindings) item.shared.set(binding.local, binding.imported)
        } else if (moduleName === '@solidjs/web' || moduleName === 'solid-js/web') {
          for (const binding of bindings)
            if (binding.imported === 'Dynamic') item.dynamicNames.add(binding.local)
        } else {
          const target = resolveModule(file, moduleName, scripts)
          if (target) for (const binding of bindings) item.localImports.push({ ...binding, target })
        }
      }
      if (statement.type === 'ExportNamedDeclaration' && !statement.declaration) {
        const moduleName = statement.source?.value ?? null
        for (const element of statement.specifiers) {
          if (element.type !== 'ExportSpecifier') continue
          item.aliases.push({
            local: element.local.name ?? element.local.value,
            exported: element.exported.name ?? element.exported.value,
            moduleName,
          })
        }
      }
      const exported = ['ExportNamedDeclaration', 'ExportDefaultDeclaration'].includes(
        statement.type
      )
      const declaration = exported ? statement.declaration : statement
      if (declaration?.type === 'FunctionDeclaration' && declaration.id) {
        item.wrappers.push({ name: declaration.id.name, node: declaration.body })
        if (exported)
          item.aliases.push({
            local: declaration.id.name,
            exported: declaration.id.name,
            moduleName: null,
          })
      }
      if (declaration?.type === 'VariableDeclaration') {
        for (const itemDeclaration of declaration.declarations) {
          if (
            itemDeclaration.id.type !== 'Identifier' ||
            !itemDeclaration.init ||
            !['ArrowFunctionExpression', 'FunctionExpression'].includes(itemDeclaration.init.type)
          )
            continue
          item.wrappers.push({ name: itemDeclaration.id.name, node: itemDeclaration.init.body })
          if (exported)
            item.aliases.push({
              local: itemDeclaration.id.name,
              exported: itemDeclaration.id.name,
              moduleName: null,
            })
        }
      }
    }
  }

  let changed = true
  while (changed) {
    changed = false
    for (const [file, item] of data) {
      for (const binding of item.localImports) {
        const targetValue = data.get(binding.target)?.exports.get(binding.imported)
        if (targetValue && item.shared.get(binding.local) !== targetValue) {
          item.shared.set(binding.local, targetValue)
          changed = true
        }
      }

      for (const wrapper of item.wrappers) {
        if (!wrapper.node || item.shared.has(wrapper.name)) continue
        const returnedPrimitives = babelReturnedJsxExpressions(wrapper.node).map((expression) => {
          const name = expression && babelReturnedJsxTagName(expression)
          return name ? item.shared.get(name) : undefined
        })
        const primitive = returnedPrimitives[0]
        if (primitive && returnedPrimitives.every((candidate) => candidate === primitive)) {
          item.shared.set(wrapper.name, primitive)
          changed = true
        }
      }

      for (const alias of item.aliases) {
        let value
        if (alias.moduleName?.startsWith('@adea-ai/ui/components/')) {
          value = alias.local
        } else if (alias.moduleName) {
          const target = resolveModule(file, alias.moduleName, scripts)
          value = target ? data.get(target)?.exports.get(alias.local) : undefined
        } else {
          value = item.shared.get(alias.local)
        }
        if (value && item.exports.get(alias.exported) !== value) {
          item.exports.set(alias.exported, value)
          item.shared.set(alias.exported, value)
          changed = true
        }
      }
    }
  }

  return data
}

function babelStaticStringParts(node) {
  const parts = []
  visitContractAst(node, (child) => {
    if (child.type === 'StringLiteral') parts.push(child.value)
    else if (child.type === 'TemplateElement') parts.push(child.value.cooked ?? child.value.raw)
  })
  return parts
}

function babelClassAttributeNames(element) {
  const names = new Set()
  for (const property of element.attributes) {
    if (
      property.type !== 'JSXAttribute' ||
      property.name.type !== 'JSXIdentifier' ||
      !['class', 'className', 'classList'].includes(property.name.name)
    )
      continue
    const initializer = property.value
    const values =
      initializer?.type === 'StringLiteral'
        ? [initializer.extra.raw.slice(1, -1)]
        : initializer?.type === 'JSXExpressionContainer'
          ? babelStaticStringParts(initializer.expression)
          : []
    for (const token of values.flatMap((value) => value.split(/\s+/)))
      if (/^[A-Za-z_][\w-]*$/.test(token)) names.add(token)
    if (
      property.name.name === 'classList' &&
      initializer?.type === 'JSXExpressionContainer' &&
      initializer.expression.type === 'ObjectExpression'
    ) {
      for (const member of initializer.expression.properties) {
        if (member.type !== 'ObjectProperty' || member.shorthand || member.computed) continue
        if (['Identifier', 'StringLiteral'].includes(member.key.type))
          names.add(member.key.name ?? member.key.value)
      }
    }
  }
  return names
}

/** Collects custom class names applied to @adea-ai/ui components and local adapters of them. */
export function collectSharedClasses(root = defaultRoot, parsed = undefined) {
  const sourceRoot = resolve(root, sourceRootPath)
  const data = parsed ?? sourceData(filesBelow(sourceRoot))
  const result = []
  for (const [file, item] of data) {
    if (!item.syntax) continue
    visitContractAst(item.syntax, (element) => {
      if (element.type !== 'JSXOpeningElement') return
      const name = babelJsxName(element)
      const sharedPrimitive = name ? item.shared.get(name) : undefined
      if (!name || !sharedPrimitive) return
      const classNames = [...babelClassAttributeNames(element)].toSorted()
      for (const className of classNames)
        result.push({
          file: relativeSourcePath(sourceRoot, file),
          line: lineAt(item.source, element.start),
          component: name,
          sharedPrimitive,
          className,
          classNames,
        })
    })
  }

  return result.toSorted(
    (left, right) =>
      left.className.localeCompare(right.className) ||
      left.file.localeCompare(right.file) ||
      left.line - right.line
  )
}

function literalTooltipHasHelp(value) {
  return /[\p{L}\p{N}]/u.test(value)
}

function babelTooltipHasHelp(node, jsxAttribute = false) {
  if (!node) return false
  const expression = node.type === 'JSXExpressionContainer' ? node.expression : node
  if (!expression || expression.type === 'JSXEmptyExpression') return false
  const value = babelUnwrap(expression)
  if (value.type === 'StringLiteral')
    return literalTooltipHasHelp(
      jsxAttribute && node.type === 'StringLiteral' ? node.extra.raw.slice(1, -1) : value.value
    )
  if (value.type === 'TemplateLiteral' && !value.expressions.length)
    return literalTooltipHasHelp(value.quasis[0].value.cooked ?? value.quasis[0].value.raw)
  if (value.type === 'ConditionalExpression')
    return babelTooltipHasHelp(value.consequent) && babelTooltipHasHelp(value.alternate)
  if (value.type === 'LogicalExpression' && value.operator === '&&') return false
  if (
    (value.type === 'Identifier' && value.name === 'undefined') ||
    ['NumericLiteral', 'NullLiteral', 'BooleanLiteral'].includes(value.type)
  )
    return false
  return true
}

function babelJsxName(opening) {
  return opening?.name?.type === 'JSXIdentifier' ? opening.name.name : null
}

function babelJsxHasAccessibleText(node) {
  if (!node) return false
  if (node.type === 'JSXText') return (node.extra?.raw ?? node.value).trim().length > 0
  if (node.type === 'JSXExpressionContainer') return babelTooltipHasHelp(node)
  if (node.type === 'JSXFragment') return node.children.some(babelJsxHasAccessibleText)
  if (node.type !== 'JSXElement') return false
  if (
    node.openingElement.attributes.some(
      (property) =>
        property.type === 'JSXAttribute' &&
        property.name.type === 'JSXIdentifier' &&
        ['aria-label', 'alt', 'title', 'children'].includes(property.name.name) &&
        babelTooltipHasHelp(property.value, true)
    )
  )
    return true
  return node.children.some(babelJsxHasAccessibleText)
}

function babelContainsFieldLegend(element, shared) {
  const hasLegend = (node) => {
    if (!node) return false
    if (node.type === 'JSXFragment') return node.children.some(hasLegend)
    if (node.type === 'JSXExpressionContainer') return hasLegend(node.expression)
    if (node.type === 'ConditionalExpression')
      return hasLegend(node.consequent) && hasLegend(node.alternate)
    if (node.type !== 'JSXElement') return false
    return (
      shared.get(babelJsxName(node.openingElement)) === 'FieldLegend' &&
      babelJsxHasAccessibleText(node)
    )
  }
  return element.children.some(hasLegend)
}

function fieldSetFailures(sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    let ast
    try {
      ast = item.syntax ?? parseContractSource(file, item.source)
    } catch (error) {
      failures.push(
        `${relativeSourcePath(sourceRoot, file)} cannot be checked for field names: ${error.message}`
      )
      continue
    }
    const ids = new Set()
    visitContractAst(ast, (element) => {
      if (element.type !== 'JSXElement' || !babelJsxHasAccessibleText(element)) return
      for (const property of element.openingElement.attributes) {
        if (
          property.type !== 'JSXAttribute' ||
          property.name.type !== 'JSXIdentifier' ||
          property.name.name !== 'id' ||
          !property.value
        )
          continue
        const raw =
          property.value.type === 'JSXExpressionContainer'
            ? property.value.expression
            : property.value
        if (!raw || raw.type === 'JSXEmptyExpression') continue
        const expression = babelUnwrap(raw)
        if (expression.type === 'StringLiteral')
          ids.add(
            `literal:${property.value.type === 'StringLiteral' ? property.value.extra.raw.slice(1, -1) : expression.value}`
          )
        else if (expression.type === 'TemplateLiteral' && !expression.expressions.length)
          ids.add(`literal:${expression.quasis[0].value.cooked ?? expression.quasis[0].value.raw}`)
        else ids.add(`expression:${item.source.slice(expression.start, expression.end)}`)
      }
    })
    visitContractAst(ast, (element) => {
      if (element.type !== 'JSXElement') return
      const opening = element.openingElement
      const name = babelJsxName(opening)
      if (!name || item.shared.get(name) !== 'FieldSet') return
      const named = opening.attributes.some((property) => {
        if (
          property.type !== 'JSXAttribute' ||
          property.name.type !== 'JSXIdentifier' ||
          !['aria-label', 'aria-labelledby'].includes(property.name.name) ||
          !property.value
        )
          return false
        const raw =
          property.value.type === 'JSXExpressionContainer'
            ? property.value.expression
            : property.value
        if (!raw || raw.type === 'JSXEmptyExpression') return false
        const expression = babelUnwrap(raw)
        const literal =
          expression.type === 'StringLiteral'
            ? property.value.type === 'StringLiteral'
              ? property.value.extra.raw.slice(1, -1)
              : expression.value
            : expression.type === 'TemplateLiteral' && !expression.expressions.length
              ? (expression.quasis[0].value.cooked ?? expression.quasis[0].value.raw)
              : undefined
        if (literal !== undefined)
          return property.name.name === 'aria-labelledby'
            ? literal.trim().length > 0 &&
                literal
                  .trim()
                  .split(/\s+/)
                  .every((id) => ids.has(`literal:${id}`))
            : literal.trim().length > 0
        if (property.name.name === 'aria-labelledby')
          return ids.has(`expression:${item.source.slice(expression.start, expression.end)}`)
        return (
          !(expression.type === 'Identifier' && expression.name === 'undefined') &&
          expression.type !== 'NullLiteral' &&
          !(expression.type === 'BooleanLiteral' && !expression.value)
        )
      })
      if (named || babelContainsFieldLegend(element, item.shared)) return
      failures.push(
        `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, opening.start)} <${name}> requires a shared FieldLegend child or explicit aria-label/aria-labelledby; use FieldGroup for layout-only grouping`
      )
    })
  }
  return failures
}

function babelResolvesActionButton(expression, shared) {
  const node = babelUnwrap(expression)
  if (!node) return false
  if (node.type === 'Identifier') return shared.get(node.name) === 'ActionButton'
  if (node.type === 'ConditionalExpression')
    return (
      babelResolvesActionButton(node.consequent, shared) ||
      babelResolvesActionButton(node.alternate, shared)
    )
  if (node.type === 'LogicalExpression' && ['&&', '||', '??'].includes(node.operator))
    return (
      babelResolvesActionButton(node.left, shared) || babelResolvesActionButton(node.right, shared)
    )
  return false
}

function babelListRowIsInteractive(opening) {
  return opening.attributes.some((property) => {
    if (property.type !== 'JSXAttribute' || property.name.type !== 'JSXIdentifier') return false
    if (property.name.name === 'onClick') return true
    if (property.name.name !== 'as' || !property.value) return false
    const expression =
      property.value.type === 'JSXExpressionContainer'
        ? babelUnwrap(property.value.expression)
        : property.value
    if (expression?.type !== 'StringLiteral') return false
    const value =
      property.value.type === 'StringLiteral'
        ? property.value.extra.raw.slice(1, -1)
        : expression.value
    return ['a', 'button'].includes(value.toLowerCase())
  })
}

function actionButtonFailures(sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    let ast
    try {
      ast = item.syntax ?? parseContractSource(file, item.source)
    } catch (error) {
      failures.push(
        `${relativeSourcePath(sourceRoot, file)} cannot be checked for action help: ${error.message}`
      )
      continue
    }
    visitContractAst(ast, (element) => {
      if (element.type !== 'JSXOpeningElement') return
      const name = babelJsxName(element)
      const renderedAsActionButton = element.attributes.some(
        (property) =>
          property.type === 'JSXAttribute' &&
          property.name.type === 'JSXIdentifier' &&
          property.name.name === 'as' &&
          property.value?.type === 'JSXExpressionContainer' &&
          babelResolvesActionButton(property.value.expression, item.shared)
      )
      const sharedPrimitive = name ? item.shared.get(name) : undefined
      const needsActionButtonHelp = sharedPrimitive === 'ActionButton' || renderedAsActionButton
      const needsListRowHelp = sharedPrimitive === 'ListRow' && babelListRowIsInteractive(element)
      if (!name || (!needsActionButtonHelp && !needsListRowHelp)) return
      const tooltip = element.attributes.find(
        (property) =>
          property.type === 'JSXAttribute' &&
          property.name.type === 'JSXIdentifier' &&
          property.name.name === 'tooltip'
      )
      if (tooltip && babelTooltipHasHelp(tooltip.value, true)) return
      failures.push(
        `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, element.start)} <${name}>${renderedAsActionButton ? ' using an ActionButton in as' : ''} requires a nonempty helpful explicit tooltip prop; prop spreads do not satisfy the help contract`
      )
    })
  }
  return failures
}

function forbiddenPackage(packageName) {
  return primitivePackages.some(
    (name) => packageName === name || packageName.startsWith(`${name}/`)
  )
}

function isPublishedVersionRange(specifier) {
  if (typeof specifier !== 'string') return false
  return /^(?:\^|~)?(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.test(
    specifier
  )
}

function sharedPackageOverrideName(key) {
  if (typeof key !== 'string') return undefined
  return sharedPackages.find((name) => {
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    // nosemgrep: javascript.lang.security.audit.detect-non-literal-regexp.detect-non-literal-regexp -- pattern built from a repo constant or escaped value, anchored; not attacker input
    return new RegExp(`(?:^|/)${escaped}(?:$|@)`).test(key)
  })
}

function overrideFailures(pkg, manifestPath) {
  const failures = []
  const sections = [
    ['overrides', pkg.overrides],
    ['resolutions', pkg.resolutions],
    ['pnpm.overrides', pkg.pnpm?.overrides],
  ]
  for (const [sectionName, section] of sections) {
    if (!section || typeof section !== 'object' || Array.isArray(section)) continue
    const visit = (entries, parentKeys = []) => {
      for (const [key, value] of Object.entries(entries)) {
        const packageName = sharedPackageOverrideName(key)
        if (packageName) {
          const specifier =
            typeof value === 'string'
              ? value
              : value && typeof value === 'object' && !Array.isArray(value)
                ? value['.']
                : undefined
          if (specifier !== undefined && !isPublishedVersionRange(specifier)) {
            const target = [...parentKeys, key].join(' > ')
            failures.push(
              `${manifestPath} ${sectionName} ${target} must use a published registry semver version`
            )
          }
        }
        if (value && typeof value === 'object' && !Array.isArray(value))
          visit(value, [...parentKeys, key])
      }
    }
    visit(section)
  }
  return failures
}

function matchesSharedPackageAlias(alias) {
  if (typeof alias !== 'string') return false
  const regexLiteral = alias.match(/^\/(.*)\/([a-z]*)$/)
  if (regexLiteral) {
    try {
      // nosemgrep: javascript.lang.security.audit.detect-non-literal-regexp.detect-non-literal-regexp -- pattern built from a repo constant or escaped value, anchored; not attacker input
      const matcher = new RegExp(regexLiteral[1], regexLiteral[2])
      return sharedPackages.some((packageName) =>
        [packageName, `${packageName}/subpath`].some((specifier) => {
          matcher.lastIndex = 0
          return matcher.test(specifier)
        })
      )
    } catch {
      return false
    }
  }
  const normalized = alias.replaceAll('\\/', '/')
  return sharedPackages.some((packageName) => {
    const escaped = normalized.replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replaceAll('\\*', '.*')
    // nosemgrep: javascript.lang.security.audit.detect-non-literal-regexp.detect-non-literal-regexp -- pattern built from a repo constant or escaped value, anchored; not attacker input
    const matches = (candidate) => new RegExp(`^${escaped}$`).test(candidate)
    return matches(packageName) || matches(`${packageName}/subpath`)
  })
}

function tsConfigAliasFailures(root) {
  const appRoot = resolve(root, 'apps/web')
  if (!existsSync(appRoot)) return []
  const failures = []
  for (const entry of readdirSync(appRoot, { withFileTypes: true })) {
    if (!entry.isFile() || !/^tsconfig(?:\.[\w-]+)?\.json$/.test(entry.name)) continue
    const path = resolve(appRoot, entry.name)
    const relativePath = `apps/web/${entry.name}`
    let config
    try {
      config = parseContractJsonc(readFileSync(path, 'utf8'))
    } catch (error) {
      failures.push(`${relativePath} is invalid JSONC: ${error.message}`)
      continue
    }
    const paths = config?.compilerOptions?.paths
    for (const alias of Object.keys(paths ?? {})) {
      if (matchesSharedPackageAlias(alias)) {
        failures.push(
          `${relativePath} aliases ${alias}; resolve @adea-ai/ui and @adea-ai/themes from published packages`
        )
      }
    }
  }
  return failures
}

function babelPropertyName(property) {
  if (property.computed) return undefined
  return ['Identifier', 'StringLiteral', 'NumericLiteral'].includes(property.key.type)
    ? (property.key.name ?? String(property.key.value))
    : undefined
}

function viteAliasFailures(root) {
  const path = resolve(root, 'apps/web/vite.config.ts')
  if (!existsSync(path)) return []
  const source = readFileSync(path, 'utf8')
  let ast
  try {
    ast = parseContractSource(path, source)
  } catch (error) {
    return [`apps/web/vite.config.ts cannot be checked for aliases: ${error.message}`]
  }
  const localDeclarations = ast.program.body.flatMap((statement) => {
    const declaration =
      statement.type === 'ExportNamedDeclaration' ? statement.declaration : statement
    return declaration?.type === 'VariableDeclaration' ? declaration.declarations : []
  })
  const failures = []
  const seenInitializers = new Set()
  const aliases = []
  const resolveIdentifier = (node) => {
    if (node?.type !== 'Identifier') return node
    const declaration = localDeclarations.find(
      (item) => item.id.type === 'Identifier' && item.id.name === node.name
    )
    return declaration?.init ?? node
  }
  const collectAlias = (expression) => {
    const resolved = resolveIdentifier(expression)
    if (!resolved || seenInitializers.has(resolved)) return
    seenInitializers.add(resolved)
    if (resolved.type === 'ArrayExpression') {
      for (const element of resolved.elements) collectAlias(element)
      return
    }
    if (resolved.type !== 'ObjectExpression') return
    for (const property of resolved.properties) {
      if (property.type === 'SpreadElement') {
        collectAlias(property.argument)
        continue
      }
      if (property.type !== 'ObjectProperty') continue
      const name = babelPropertyName(property)
      if (name === 'find') aliases.push(property.value)
      else if (name === 'replacement') continue
      else aliases.push(property.key)
      if (['ObjectExpression', 'ArrayExpression'].includes(property.value.type))
        collectAlias(property.value)
    }
  }
  visitContractAst(ast, (node) => {
    if (node.type === 'ObjectProperty' && babelPropertyName(node) === 'alias')
      collectAlias(node.value)
  })
  for (const alias of aliases) {
    const value =
      alias.type === 'StringLiteral'
        ? alias.value
        : alias.type === 'TemplateLiteral' && alias.expressions.length === 0
          ? alias.quasis[0].value.cooked
          : source.slice(alias.start, alias.end)
    if (matchesSharedPackageAlias(value)) {
      failures.push(
        'apps/web/vite.config.ts aliases a shared package; resolve @adea-ai/ui and @adea-ai/themes from published packages'
      )
      break
    }
  }
  return failures
}

function dependencyFailures(root) {
  const failures = []
  const packagePath = resolve(root, 'apps/web/package.json')
  if (!existsSync(packagePath)) return ['apps/web/package.json is missing']
  let pkg
  try {
    pkg = JSON.parse(readFileSync(packagePath, 'utf8'))
  } catch (error) {
    return [`apps/web/package.json is invalid JSON: ${error.message}`]
  }
  for (const section of [
    'dependencies',
    'devDependencies',
    'optionalDependencies',
    'peerDependencies',
  ]) {
    for (const name of Object.keys(pkg[section] ?? {})) {
      if (forbiddenPackage(name))
        failures.push(`apps/web/package.json declares ${section} ${name}; use @adea-ai/ui`)
    }
  }
  for (const name of sharedPackages) {
    const specifier = pkg.dependencies?.[name]
    if (!specifier) {
      failures.push(`apps/web/package.json must declare ${name} in dependencies`)
    } else if (!isPublishedVersionRange(specifier)) {
      failures.push(
        `apps/web/package.json dependencies ${name} must use a published registry semver version`
      )
    }
  }
  failures.push(...overrideFailures(pkg, 'apps/web/package.json'))

  const rootPackagePath = resolve(root, 'package.json')
  if (existsSync(rootPackagePath)) {
    let rootPackage
    try {
      rootPackage = JSON.parse(readFileSync(rootPackagePath, 'utf8'))
    } catch (error) {
      failures.push(`package.json is invalid JSON: ${error.message}`)
    }
    if (rootPackage) {
      for (const section of [
        'dependencies',
        'devDependencies',
        'optionalDependencies',
        'peerDependencies',
      ]) {
        for (const name of sharedPackages) {
          const specifier = rootPackage[section]?.[name]
          if (specifier && !isPublishedVersionRange(specifier)) {
            failures.push(
              `package.json ${section} ${name} must use a published registry semver version`
            )
          }
        }
      }
      if (rootPackage.devDependencies?.['@adea-ai/ui'] !== pkg.dependencies?.['@adea-ai/ui'])
        failures.push(
          'package.json devDependencies @adea-ai/ui must match apps/web/package.json so lint and the renderer use the same shared library'
        )
      failures.push(...overrideFailures(rootPackage, 'package.json'))
    }
  }
  if (existsSync(resolve(root, 'packages/ui')))
    failures.push('packages/ui exists; shared UI ownership belongs to @adea-ai/ui')
  if (existsSync(resolve(root, sourceRootPath, 'components/ui'))) {
    failures.push(
      'apps/web/src/components/ui exists; import primitives from @adea-ai/ui/components/ui/*'
    )
  }
  failures.push(...tsConfigAliasFailures(root))
  failures.push(...viteAliasFailures(root))
  return failures
}

function primitiveImportFailures(root, sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    if (!item.syntax) continue
    const report = (moduleName, offset) => {
      if (moduleName === '@adea-ai/ui')
        failures.push(
          `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, offset)} imports @adea-ai/ui root; use canonical components or lib subpaths so component contracts stay enforceable`
        )
      if (forbiddenPackage(moduleName))
        failures.push(
          `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, offset)} imports ${moduleName}; use @adea-ai/ui`
        )
    }
    visitContractAst(item.syntax, (node, parent) => {
      if (
        ['ImportDeclaration', 'ExportNamedDeclaration', 'ExportAllDeclaration'].includes(
          node.type
        ) &&
        node.source?.type === 'StringLiteral'
      ) {
        const moduleName = node.source.value
        report(moduleName, node.start)
        if (moduleName === '@lucide/solid' || moduleName === 'lucide-solid') {
          const bindings = (node.specifiers ?? [])
            .filter((binding) => ['ImportSpecifier', 'ExportSpecifier'].includes(binding.type))
            .map((binding) =>
              binding.type === 'ImportSpecifier'
                ? (binding.imported.name ?? binding.imported.value)
                : (binding.local.name ?? binding.local.value)
            )
          for (const name of bindings)
            if (name.startsWith('Loader'))
              failures.push(
                `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, node.start)} imports ${name} from ${moduleName}; use shared Spinner for loading indicators`
              )
        }
      }
      if (node.type === 'ImportExpression' && node.source.type === 'StringLiteral')
        report(node.source.value, node.start)
      if (
        ['CallExpression', 'OptionalCallExpression'].includes(node.type) &&
        node.callee.type === 'Identifier' &&
        node.callee.name === 'require' &&
        node.arguments[0]?.type === 'StringLiteral'
      )
        report(node.arguments[0].value, node.start)
      const name = ['FunctionDeclaration', 'TSDeclareFunction'].includes(node.type)
        ? node.id?.name
        : node.type === 'VariableDeclarator' && node.id.type === 'Identifier'
          ? node.id.name
          : undefined
      if (name === 'cva' || name === 'cn') {
        const offset =
          ['FunctionDeclaration', 'TSDeclareFunction'].includes(node.type) &&
          ['ExportNamedDeclaration', 'ExportDefaultDeclaration'].includes(parent?.type)
            ? parent.start
            : node.start
        const message =
          name === 'cva'
            ? 'defines a local cva helper; use shared component variants'
            : 'defines a local cn helper; import it from @adea-ai/ui/lib/utils'
        failures.push(
          `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, offset)} ${message}`
        )
      }
    })
  }
  return failures
}

const sharedComponentModule = /^@adea-ai\/ui\/components\//

/**
 * App modules may not re-export shared components. A re-export barrel renames a
 * primitive (`SettingsCard`), and `shadcn/no-restyle` no longer recognizes the
 * alias, so utilities on it escape the restyle contract.
 */
function sharedReexportFailures(sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    if (!item.syntax) continue
    const directImports = new Set()
    for (const statement of item.syntax.program.body) {
      if (
        statement.type === 'ImportDeclaration' &&
        sharedComponentModule.test(statement.source.value)
      )
        for (const binding of statement.specifiers)
          if (['ImportSpecifier', 'ImportNamespaceSpecifier'].includes(binding.type))
            directImports.add(binding.local.name)
    }
    const report = (node, name) =>
      failures.push(
        `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, node.start)} re-exports shared component ${name}; import it from @adea-ai/ui/components/* where it is used`
      )
    for (const statement of item.syntax.program.body) {
      if (
        statement.type === 'ExportAllDeclaration' &&
        sharedComponentModule.test(statement.source.value)
      )
        report(statement, `* from ${statement.source.value}`)
      else if (statement.type === 'ExportNamedDeclaration' && !statement.declaration) {
        const moduleName = statement.source?.value ?? null
        if (moduleName && sharedComponentModule.test(moduleName)) {
          for (const element of statement.specifiers)
            report(statement, element.exported.name ?? element.exported.value)
        } else if (!moduleName) {
          for (const element of statement.specifiers)
            if (
              element.type === 'ExportSpecifier' &&
              directImports.has(element.local.name ?? element.local.value)
            )
              report(statement, element.exported.name ?? element.exported.value)
        }
      } else if (['ExportDefaultDeclaration', 'TSExportAssignment'].includes(statement.type)) {
        const expression =
          statement.type === 'TSExportAssignment' ? statement.expression : statement.declaration
        if (expression?.type === 'Identifier' && directImports.has(expression.name))
          report(statement, expression.name)
      } else if (
        statement.type === 'ExportNamedDeclaration' &&
        statement.declaration?.type === 'VariableDeclaration'
      ) {
        for (const declaration of statement.declaration.declarations) {
          let initializer = declaration.init
          while (
            initializer &&
            [
              'ParenthesizedExpression',
              'TSAsExpression',
              'TSTypeAssertion',
              'TSNonNullExpression',
            ].includes(initializer.type)
          )
            initializer = initializer.expression
          const root =
            ['MemberExpression', 'OptionalMemberExpression'].includes(initializer?.type) &&
            !initializer.computed
              ? initializer.object
              : initializer
          if (root?.type === 'Identifier' && directImports.has(root.name))
            report(
              statement,
              declaration.id.type === 'Identifier' ? declaration.id.name : root.name
            )
        }
      }
    }
  }
  return failures
}

const colorAttributes = new Set([
  'color',
  'fill',
  'stroke',
  'stop-color',
  'stopColor',
  'flood-color',
  'floodColor',
  'lighting-color',
  'lightingColor',
])

/** JSX colour attributes (`fill`, `stroke`, `color`) must use theme tokens or currentColor. */
function jsxColorFailures(sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    let ast
    try {
      ast = item.syntax ?? parseContractSource(file, item.source)
    } catch (error) {
      failures.push(
        `${relativeSourcePath(sourceRoot, file)} cannot be checked for JSX colours: ${error.message}`
      )
      continue
    }
    visitContractAst(ast, (node) => {
      if (node.type !== 'JSXAttribute' || !node.value) return
      const name = item.source.slice(node.name.start, node.name.end)
      if (!colorAttributes.has(name)) return
      const parts = []
      visitContractAst(node.value, (value) => {
        if (value.type === 'StringLiteral') parts.push(value.value)
        else if (value.type === 'TemplateElement') parts.push(value.value.cooked ?? value.value.raw)
      })
      if (parts.some((part) => isLiteralColor(part) || part.endsWith('#'))) {
        failures.push(
          `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, node.start)} sets a literal color in JSX ${name}; use currentColor with a theme token class`
        )
      }
    })
  }
  return failures
}

/** The data-slot values the installed @adea-ai/ui source renders. */
function installedSharedSlots(root) {
  const directory = resolve(root, 'node_modules/@adea-ai/ui/src/components')
  if (!existsSync(directory)) return null
  const slots = new Set()
  for (const file of filesBelow(directory, true)) {
    if (!/\.[jt]sx?$/.test(file)) continue
    for (const line of readFileSync(file, 'utf8').split('\n')) {
      if (!line.includes('data-slot')) continue
      for (const match of line.matchAll(/["'`]([a-z][a-z0-9-]*)["'`]/g))
        if (match[1] !== 'data-slot') slots.add(match[1])
      for (const match of line.matchAll(/data-slot=([a-z][a-z0-9-]*)/g)) slots.add(match[1])
    }
  }
  return slots
}

/** Every slot the contract protects must exist, or the protection is false assurance. */
function sharedSlotFailures(root) {
  const installed = installedSharedSlots(root)
  if (!installed) return []
  return [...sharedControlSlots, ...sharedControlFlowSlots]
    .filter((slot) => !installed.has(slot))
    .map(
      (slot) =>
        `check-web-ui-contract protects data-slot "${slot}", which the installed @adea-ai/ui never renders; remove it from the protected slots`
    )
}

/** label-has-associated-control may only trust shared controls, not app-defined names. */
function labelControlFailures(root, data) {
  const path = resolve(root, '.oxlintrc.json')
  if (!existsSync(path)) return []
  let config
  try {
    config = JSON.parse(readFileSync(path, 'utf8'))
  } catch {
    return []
  }
  const localNames = new Set()
  for (const item of data.values()) {
    for (const alias of item.aliases) localNames.add(alias.exported)
    for (const wrapper of item.wrappers) localNames.add(wrapper.name)
  }
  const failures = []
  const settings = [
    config.rules?.['jsx-a11y/label-has-associated-control'],
    ...(config.overrides ?? []).map(
      (override) => override.rules?.['jsx-a11y/label-has-associated-control']
    ),
  ].filter((setting) => setting !== undefined)
  for (const [index, setting] of settings.entries()) {
    for (const name of options(setting).controlComponents ?? []) {
      if (localNames.has(name))
        failures.push(
          `.oxlintrc.json label-has-associated-control setting ${index} trusts app component ${name}; label shared controls directly`
        )
    }
  }
  return failures
}

function bareSharedButtonFailures(sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    let ast
    try {
      ast = item.syntax ?? parseContractSource(file, item.source)
    } catch (error) {
      failures.push(
        `${relativeSourcePath(sourceRoot, file)} cannot be checked for bare Button imports: ${error.message}`
      )
      continue
    }
    for (const statement of ast.program.body) {
      if (statement.type === 'ImportDeclaration' && statement.source.value === sharedButtonModule) {
        const importsButton = statement.specifiers.some(
          (binding) =>
            binding.type === 'ImportNamespaceSpecifier' ||
            (binding.type === 'ImportSpecifier' &&
              (binding.imported.name ?? binding.imported.value) === 'Button')
        )
        if (importsButton)
          failures.push(
            `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, statement.start)} imports bare Button from ${sharedButtonModule}; use ActionButton or an interactive ListRow`
          )
      }
      if (
        !['ExportAllDeclaration', 'ExportNamedDeclaration'].includes(statement.type) ||
        statement.source?.value !== sharedButtonModule
      )
        continue
      const reexportsButton =
        statement.type === 'ExportAllDeclaration' ||
        statement.specifiers.some(
          (binding) =>
            binding.type !== 'ExportSpecifier' ||
            (binding.local.name ?? binding.local.value) === 'Button'
        )
      if (reexportsButton)
        failures.push(
          `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, statement.start)} re-exports bare Button from ${sharedButtonModule}; use ActionButton or an interactive ListRow`
        )
    }
  }
  return failures
}

function resolveBabelRawControl(node, initializers, seen = new Set()) {
  if (!node) return false
  if (node.type === 'StringLiteral') return rawControls.has(node.value)
  if (node.type === 'TemplateLiteral')
    return node.quasis.some((part) => rawControls.has(part.value.cooked ?? part.value.raw))
  if (node.type === 'Identifier') {
    const initializer = initializers(node)
    if (!initializer || seen.has(initializer)) return false
    const next = new Set(seen).add(initializer)
    return resolveBabelRawControl(initializer, initializers, next)
  }
  if (node.type === 'ConditionalExpression')
    return (
      resolveBabelRawControl(node.consequent, initializers, new Set(seen)) ||
      resolveBabelRawControl(node.alternate, initializers, new Set(seen))
    )
  if (
    [
      'ParenthesizedExpression',
      'TSAsExpression',
      'TSTypeAssertion',
      'TSNonNullExpression',
    ].includes(node.type)
  )
    return resolveBabelRawControl(node.expression, initializers, seen)
  if (['BinaryExpression', 'LogicalExpression'].includes(node.type))
    return (
      resolveBabelRawControl(node.left, initializers, new Set(seen)) ||
      resolveBabelRawControl(node.right, initializers, new Set(seen))
    )
  if (node.type === 'UnaryExpression')
    return resolveBabelRawControl(node.argument, initializers, seen)
  return false
}

function rawControlFailures(sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    let ast
    try {
      ast = item.syntax ?? parseContractSource(file, item.source)
    } catch (error) {
      failures.push(
        `${relativeSourcePath(sourceRoot, file)} cannot be checked for raw controls: ${error.message}`
      )
      continue
    }
    const initializers = contractInitializers(ast, { includeMutable: true })
    visitContractAst(ast, (node) => {
      if (node.type !== 'JSXOpeningElement') return
      const name = node.name.type === 'JSXIdentifier' ? node.name.name : null
      const line = lineAt(item.source, node.start)
      if (name && rawControls.has(name))
        failures.push(
          `${relativeSourcePath(sourceRoot, file)}:${line} contains raw <${name}>; use its @adea-ai/ui primitive`
        )
      if (name && item.dynamicNames.has(name)) {
        const attribute = node.attributes.find(
          (property) =>
            property.type === 'JSXAttribute' &&
            property.name.type === 'JSXIdentifier' &&
            property.name.name === 'component'
        )
        const value =
          attribute?.value?.type === 'JSXExpressionContainer'
            ? attribute.value.expression
            : attribute?.value
        if (resolveBabelRawControl(value, initializers))
          failures.push(
            `${relativeSourcePath(sourceRoot, file)}:${line} dynamically renders a raw control through <${name}>; use its @adea-ai/ui primitive`
          )
      }
    })
  }
  return failures
}

function babelUnwrap(node) {
  while (
    node &&
    [
      'ParenthesizedExpression',
      'TSAsExpression',
      'TSTypeAssertion',
      'TSNonNullExpression',
      'TSSatisfiesExpression',
    ].includes(node.type)
  )
    node = node.expression
  return node
}

function babelMemberName(node) {
  node = babelUnwrap(node)
  if (!node || !['MemberExpression', 'OptionalMemberExpression'].includes(node.type)) return null
  if (!node.computed && node.property.type === 'Identifier') return node.property.name
  const property = babelUnwrap(node.property)
  if (property?.type === 'StringLiteral') return property.value
  if (property?.type === 'TemplateLiteral' && !property.expressions.length)
    return property.quasis[0].value.cooked
  return null
}

function babelStaticString(node, initializers, seen = new Set()) {
  const expression = babelUnwrap(node)
  if (!expression) return undefined
  if (expression.type === 'StringLiteral') return expression.value
  if (expression.type === 'TemplateLiteral' && !expression.expressions.length)
    return expression.quasis[0].value.cooked
  if (expression.type === 'Identifier') {
    const initializer = initializers(expression)
    if (!initializer || seen.has(initializer)) return undefined
    return babelStaticString(initializer, initializers, new Set(seen).add(initializer))
  }
  return undefined
}

function babelDocumentObject(node) {
  const expression = babelUnwrap(node)
  if (expression?.type === 'Identifier') return expression.name === 'document'
  return (
    babelMemberName(expression) === 'document' &&
    expression.object?.type === 'Identifier' &&
    ['window', 'globalThis', 'self'].includes(expression.object.name)
  )
}

function babelStyleReference(node, initializers, seen = new Set()) {
  const expression = babelUnwrap(node)
  if (!expression) return false
  if (expression.type === 'Identifier') {
    const initializer = initializers(expression)
    if (!initializer || seen.has(initializer)) return false
    return babelStyleReference(initializer, initializers, new Set(seen).add(initializer))
  }
  if (babelMemberName(expression) === 'style') return true
  if (['MemberExpression', 'OptionalMemberExpression'].includes(expression.type))
    return babelStyleReference(expression.object, initializers, seen)
  return false
}

function babelCreateElementReference(node, initializers, seen = new Set()) {
  const expression = babelUnwrap(node)
  if (!expression) return false
  if (expression.type === 'Identifier') {
    const initializer = initializers(expression)
    if (!initializer || seen.has(initializer)) return false
    return babelCreateElementReference(initializer, initializers, new Set(seen).add(initializer))
  }
  if (
    ['MemberExpression', 'OptionalMemberExpression'].includes(expression.type) &&
    babelMemberName(expression) === 'createElement' &&
    babelDocumentObject(expression.object)
  )
    return true
  if (
    ['CallExpression', 'OptionalCallExpression'].includes(expression.type) &&
    babelMemberName(expression.callee) === 'bind'
  )
    return babelCreateElementReference(expression.callee.object, initializers, seen)
  return false
}

function imperativeDomFailures(sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    let ast
    try {
      ast = item.syntax ?? parseContractSource(file, item.source)
    } catch (error) {
      failures.push(
        `${relativeSourcePath(sourceRoot, file)} cannot be checked for DOM usage: ${error.message}`
      )
      continue
    }
    const initializers = contractInitializers(ast, { includeMutable: true })
    const hasStyle = (node) => babelStyleReference(node, initializers)
    const report = (node, message) =>
      failures.push(
        `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, node.start)} ${message}`
      )
    visitContractAst(ast, (node) => {
      if (node.type === 'AssignmentExpression' && hasStyle(node.left))
        report(
          node,
          'mutates inline styles through a DOM style assignment; use a shared layout primitive'
        )
      if (!['CallExpression', 'OptionalCallExpression'].includes(node.type)) return
      const callee = babelUnwrap(node.callee)
      const member = babelMemberName(callee)
      const isMember =
        callee && ['MemberExpression', 'OptionalMemberExpression'].includes(callee.type)
      if (
        isMember &&
        ['setProperty', 'removeProperty'].includes(member ?? '') &&
        hasStyle(callee.object)
      )
        report(
          node,
          'mutates inline styles through CSSStyleDeclaration; use a shared layout primitive'
        )
      if (
        isMember &&
        member === 'setAttribute' &&
        babelStaticString(node.arguments[0], initializers)?.toLowerCase() === 'style'
      )
        report(
          node,
          'sets an inline style attribute through a DOM API; use a shared layout primitive'
        )
      const creates =
        (isMember && member === 'createElement' && babelDocumentObject(callee.object)) ||
        (callee?.type === 'Identifier' && babelCreateElementReference(callee, initializers))
      if (creates) {
        const tag = babelStaticString(node.arguments[0], initializers)?.toLowerCase()
        if (tag && rawControls.has(tag))
          report(
            node,
            `creates raw <${tag}> with document.createElement; use its @adea-ai/ui primitive`
          )
        else if (!tag)
          report(
            node,
            'uses document.createElement with a dynamic tag; use a static shared control'
          )
      }
      if (
        ['MemberExpression', 'OptionalMemberExpression'].includes(callee?.type) &&
        !callee.computed &&
        callee.object.type === 'Identifier' &&
        callee.object.name === 'Object' &&
        callee.property.name === 'assign' &&
        hasStyle(node.arguments[0])
      )
        report(node, 'mutates inline styles through Object.assign; use a shared layout primitive')
    })
  }
  return failures
}

function babelObjectHasProperty(node, propertyName, initializers, seen = new Set()) {
  const expression = babelUnwrap(node)
  if (!expression) return false
  if (expression.type === 'Identifier') {
    const initializer = initializers(expression)
    if (!initializer || seen.has(initializer)) return false
    return babelObjectHasProperty(
      initializer,
      propertyName,
      initializers,
      new Set(seen).add(initializer)
    )
  }
  if (expression.type === 'ObjectExpression')
    return expression.properties.some((property) => {
      if (property.type === 'SpreadElement')
        return babelObjectHasProperty(property.argument, propertyName, initializers, new Set(seen))
      return (
        property.type === 'ObjectProperty' &&
        !property.computed &&
        (property.key.name ?? property.key.value) === propertyName
      )
    })
  if (expression.type === 'ConditionalExpression')
    return (
      babelObjectHasProperty(expression.consequent, propertyName, initializers, new Set(seen)) ||
      babelObjectHasProperty(expression.alternate, propertyName, initializers, new Set(seen))
    )
  if (expression.type === 'LogicalExpression' && ['&&', '||', '??'].includes(expression.operator))
    return (
      babelObjectHasProperty(expression.left, propertyName, initializers, new Set(seen)) ||
      babelObjectHasProperty(expression.right, propertyName, initializers, new Set(seen))
    )
  return false
}

function jsxSpreadFailures(sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    let ast
    try {
      ast = item.syntax ?? parseContractSource(file, item.source)
    } catch (error) {
      failures.push(
        `${relativeSourcePath(sourceRoot, file)} cannot be checked for JSX spreads: ${error.message}`
      )
      continue
    }
    const initializers = contractInitializers(ast)
    visitContractAst(ast, (node) => {
      if (node.type !== 'JSXSpreadAttribute' || babelUnwrap(node.argument)?.type !== 'Identifier')
        return
      for (const propertyName of ['style', 'classList']) {
        if (babelObjectHasProperty(node.argument, propertyName, initializers))
          failures.push(
            `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, node.start)} JSX spread resolves to ${propertyName} through a local object alias; pass named shared props instead of hiding ${propertyName}`
          )
      }
    })
  }
  return failures
}

function withoutComments(css) {
  return css.replace(/\/\*[\s\S]*?\*\//g, (comment) => comment.replace(/[^\n]/g, ' '))
}

function declarations(css, baseOffset = 0) {
  const result = []
  const pattern = /(?:^|[;{}])\s*([\w-]+)\s*:\s*([^;{}]*?)(?=[;}])/gm
  for (const match of withoutComments(css).matchAll(pattern)) {
    result.push({
      name: match[1].toLowerCase(),
      value: match[2].trim(),
      offset: baseOffset + match.index + match[0].indexOf(match[1]),
    })
  }
  return result
}

function isLiteralColor(value) {
  if (colorFunction.test(value)) return true
  const normalized = withoutComments(value)
    .replace(/url\([^)]*\)/gi, ' ')
    .toLowerCase()
  return normalized.split(/[^a-z]+/).some((word) => colorKeywords.has(word))
}

function sharedThemeTokens(root) {
  const path = resolve(root, 'node_modules/@adea-ai/ui/src/styles/theme.css')
  if (!existsSync(path)) return { path, tokens: new Set() }
  return {
    path,
    tokens: new Set(
      [...withoutComments(readFileSync(path, 'utf8')).matchAll(/(--[\w-]+)\s*:/g)].map((match) =>
        match[1].toLowerCase()
      )
    ),
  }
}

function legacyToken(name) {
  return (
    legacyTokens.has(name) ||
    ['--theme-', '--chrome-', '--status-'].some((prefix) => name.startsWith(prefix))
  )
}

function cssWithoutNestedBlocks(source) {
  let depth = 0
  return [...source]
    .map((character) => {
      if (character === '{') depth += 1
      if (character === '}') depth = Math.max(0, depth - 1)
      if (depth > 0 || character === '{' || character === '}')
        return character === '\n' ? '\n' : ' '
      return character
    })
    .join('')
}

function findBrace(source, start) {
  let quote = ''
  for (let index = start; index < source.length; index += 1) {
    const character = source[index]
    if (quote) {
      if (character === '\\') index += 1
      else if (character === quote) quote = ''
    } else if (character === '"' || character === "'") quote = character
    else if (character === '{') return index
  }
  return -1
}

function matchingBrace(source, opening) {
  let depth = 0
  let quote = ''
  for (let index = opening; index < source.length; index += 1) {
    const character = source[index]
    if (quote) {
      if (character === '\\') index += 1
      else if (character === quote) quote = ''
    } else if (character === '"' || character === "'") quote = character
    else if (character === '{') depth += 1
    else if (character === '}' && --depth === 0) return index
  }
  return source.length
}

function parseCssRules(source, baseOffset = 0) {
  const rules = []
  let cursor = 0
  while (cursor < source.length) {
    const opening = findBrace(source, cursor)
    if (opening < 0) break
    const closing = matchingBrace(source, opening)
    const segment = source.slice(cursor, opening)
    const selector = segment.trim()
    const bodyOffset = baseOffset + opening + 1
    const body = source.slice(opening + 1, closing)
    if (selector.startsWith('@')) rules.push(...parseCssRules(body, bodyOffset))
    else if (selector) {
      const start = baseOffset + cursor + segment.indexOf(selector)
      rules.push({
        selector,
        offset: start,
        declarations: declarations(cssWithoutNestedBlocks(body), bodyOffset),
      })
      if (body.includes('{')) rules.push(...parseCssRules(body, bodyOffset))
    }
    cursor = closing + 1
  }
  return rules
}

function splitSelectorList(selector) {
  const parts = []
  let start = 0
  let parens = 0
  let brackets = 0
  let quote = ''
  for (let index = 0; index < selector.length; index += 1) {
    const character = selector[index]
    if (quote) {
      if (character === '\\') index += 1
      else if (character === quote) quote = ''
      continue
    }
    if (character === '"' || character === "'") quote = character
    else if (character === '(') parens += 1
    else if (character === ')') parens -= 1
    else if (character === '[') brackets += 1
    else if (character === ']') brackets -= 1
    else if (character === ',' && parens === 0 && brackets === 0) {
      parts.push(selector.slice(start, index).trim())
      start = index + 1
    }
  }
  parts.push(selector.slice(start).trim())
  return parts
}

function subjectSelector(selector) {
  let start = 0
  let parens = 0
  let brackets = 0
  let quote = ''
  for (let index = 0; index < selector.length; index += 1) {
    const character = selector[index]
    if (quote) {
      if (character === '\\') index += 1
      else if (character === quote) quote = ''
      continue
    }
    if (character === '"' || character === "'") quote = character
    else if (character === '(') parens += 1
    else if (character === ')') parens -= 1
    else if (character === '[') brackets += 1
    else if (character === ']') brackets -= 1
    else if (
      parens === 0 &&
      brackets === 0 &&
      (character === '>' || character === '+' || character === '~' || /\s/.test(character))
    )
      start = index + 1
  }
  return selector.slice(start).trim()
}

function matchingParenthesis(selector, opening) {
  let depth = 1
  let brackets = 0
  let quote = ''
  for (let index = opening + 1; index < selector.length; index += 1) {
    const character = selector[index]
    if (quote) {
      if (character === '\\') index += 1
      else if (character === quote) quote = ''
    } else if (character === '"' || character === "'") quote = character
    else if (character === '[') brackets += 1
    else if (character === ']') brackets -= 1
    else if (brackets === 0 && character === '(') depth += 1
    else if (brackets === 0 && character === ')' && --depth === 0) return index
  }
  return selector.length
}

function functionalSelector(selector) {
  let brackets = 0
  let quote = ''
  for (let index = 0; index < selector.length; index += 1) {
    const character = selector[index]
    if (quote) {
      if (character === '\\') index += 1
      else if (character === quote) quote = ''
      continue
    }
    if (character === '"' || character === "'") quote = character
    else if (character === '[') brackets += 1
    else if (character === ']') brackets -= 1
    else if (brackets === 0 && character === ':') {
      const match = selector.slice(index).match(/^:(is|where|not)\s*\(/i)
      if (!match) continue
      const opening = index + match[0].lastIndexOf('(')
      return {
        name: match[1].toLowerCase(),
        start: index,
        opening,
        closing: matchingParenthesis(selector, opening),
      }
    }
  }
  return null
}

function expandSelectorAlternatives(selector, excluded = []) {
  const functional = functionalSelector(selector)
  if (!functional) return [{ selector, excluded }]
  const before = selector.slice(0, functional.start)
  const after = selector.slice(functional.closing + 1)
  const contents = selector.slice(functional.opening + 1, functional.closing)
  if (functional.name === 'not') {
    const negativeAlternatives = splitSelectorList(contents).flatMap((negative) =>
      expandSelectorAlternatives(negative).map((alternative) => alternative.selector)
    )
    return expandSelectorAlternatives(before + after, [...excluded, ...negativeAlternatives])
  }
  return splitSelectorList(contents).flatMap((alternative) =>
    expandSelectorAlternatives(before + alternative + after, excluded)
  )
}

function selectorClasses(selector) {
  return [
    ...new Set(
      [...selector.replace(/\[[^\]]*]/g, ' ').matchAll(/\.([A-Za-z_][\w-]*)/g)].map(
        (match) => match[1]
      )
    ),
  ]
}

function excludesSharedUsage(usage, excludedSelectors) {
  return excludedSelectors.some((selector) => {
    const classes = selectorClasses(selector)
    return classes.length > 0 && classes.every((name) => usage.classes.has(name))
  })
}

function visualProperty(name) {
  return (
    /^(?:accent-color|appearance|background(?:-[\w-]+)?|border(?:-[\w-]+)?|box-shadow|caret-color|color|column-rule|fill(?:-[\w-]+)?|filter|font(?:-[\w-]+)?|letter-spacing|line-height|mask(?:-[\w-]+)?|mix-blend-mode|opacity|outline(?:-[\w-]+)?|scrollbar-color|stroke(?:-[\w-]+)?|text-decoration(?:-[\w-]+)?|text-shadow|text-transform|transform|transition|animation)$/.test(
      name
    ) ||
    /^(?:cursor|pointer-events|touch-action|user-select|visibility)$/.test(name) ||
    /^--[\w-]*(?:accent|background|border|color|fill|font|foreground|primary|radius|shadow|surface|text|tone|typography)[\w-]*$/i.test(
      name
    )
  )
}

const sharedControlPrimitives = new Set([
  'ActionButton',
  'Button',
  'Checkbox',
  'Badge',
  'StatusChip',
  'EntityIcon',
  'Kbd',
  'Spinner',
  'Progress',
  'Input',
  'Textarea',
  'RadioGroupItem',
  'SelectTrigger',
  'Slider',
  'NativeSelect',
  'Switch',
  'SkipLink',
  'TextLink',
  'TabsTrigger',
  'Toggle',
  'ListRow',
])

const sharedControlRootPrimitives = new Set([
  ...sharedControlPrimitives,
  'Label',
  'TabsList',
  'RadioGroup',
  'Alert',
  'InputGroup',
])

// Control roots and scroll containers own their text flow, overflow, alignment
// and stacking; app CSS may not change them.
const sharedControlFlowPrimitives = new Set([...sharedControlRootPrimitives, 'ScrollArea'])
const sharedControlFlowSlots = new Set(['scroll-area'])

const sharedControlSlots = new Set([
  'action-button',
  'button',
  'checkbox',
  'badge',
  'status-chip',
  'entity-icon',
  'spinner',
  'textarea',
  'radio-group-item',
  'select-trigger',
  'slider',
  'input',
  'kbd',
  'progress',
  'table',
  'native-select',
  'switch',
  'skip-link',
  'textlink',
  'tabs-trigger',
  'toggle',
])

const sharedControlRoles = new Set([
  'button',
  'checkbox',
  'combobox',
  'radio',
  'searchbox',
  'spinbutton',
  'switch',
  'tab',
  'textbox',
])

function babelStaticClassTokens(node, initializers, seen = new Set()) {
  const tokens = new Set()
  const visitClassValue = (value, visited = new Set()) => {
    value = babelUnwrap(value)
    if (!value) return
    if (value.type === 'StringLiteral') {
      for (const token of value.value.split(/\s+/)) if (token) tokens.add(token)
      return
    }
    if (value.type === 'TemplateLiteral') {
      for (const token of value.quasis
        .map((part) => part.value.cooked ?? part.value.raw)
        .join(' ')
        .split(/\s+/))
        if (token) tokens.add(token)
      return
    }
    if (value.type === 'Identifier') {
      const initializer = initializers(value)
      if (!initializer || visited.has(initializer)) return
      visitClassValue(initializer, new Set(visited).add(initializer))
      return
    }
    if (value.type === 'ObjectExpression') {
      for (const member of value.properties) {
        if (
          member.type === 'ObjectProperty' &&
          !member.shorthand &&
          !member.computed &&
          ['Identifier', 'StringLiteral'].includes(member.key.type)
        ) {
          for (const token of (member.key.name ?? member.key.value).split(/\s+/))
            if (token) tokens.add(token)
        } else if (member.type === 'SpreadElement') visitPropsObject(member.argument, visited)
      }
    }
  }
  const visitPropsObject = (value, visited = new Set()) => {
    value = babelUnwrap(value)
    if (!value) return
    if (value.type === 'Identifier') {
      const initializer = initializers(value)
      if (!initializer || visited.has(initializer)) return
      visitPropsObject(initializer, new Set(visited).add(initializer))
      return
    }
    if (value.type !== 'ObjectExpression') return
    for (const member of value.properties) {
      if (member.type === 'SpreadElement') {
        visitPropsObject(member.argument, visited)
        continue
      }
      if (
        member.type !== 'ObjectProperty' ||
        member.shorthand ||
        member.computed ||
        !['Identifier', 'StringLiteral'].includes(member.key.type)
      )
        continue
      if (['class', 'className', 'classList'].includes(member.key.name ?? member.key.value))
        visitClassValue(member.value, visited)
    }
  }
  if (node?.type === 'JSXOpeningElement') {
    for (const attribute of node.attributes) {
      if (attribute.type === 'JSXSpreadAttribute') {
        visitPropsObject(attribute.argument, seen)
        continue
      }
      if (
        attribute.type !== 'JSXAttribute' ||
        attribute.name.type !== 'JSXIdentifier' ||
        !['class', 'className', 'classList'].includes(attribute.name.name)
      )
        continue
      if (attribute.value?.type === 'StringLiteral') {
        for (const token of attribute.value.extra.raw.slice(1, -1).split(/\s+/))
          if (token) tokens.add(token)
      } else if (attribute.value?.type === 'JSXExpressionContainer')
        visitClassValue(attribute.value.expression, seen)
    }
  } else visitClassValue(node, seen)
  return tokens
}

function utilityWithoutVariants(token) {
  let depth = 0
  let lastBoundary = -1
  for (let index = 0; index < token.length; index += 1) {
    if (token[index] === '[') depth += 1
    else if (token[index] === ']') depth = Math.max(0, depth - 1)
    else if (token[index] === ':' && depth === 0) lastBoundary = index
  }
  return token.slice(lastBoundary + 1).replace(/^[!-]+/, '')
}

function sharedControlSizeClass(token) {
  const utility = utilityWithoutVariants(token)
  return (
    /^(?:p|px|py|ps|pe|pt|pr|pb|pl|h|min-h|max-h|size)-/.test(utility) ||
    /^\[(?:padding(?:-[\w-]+)?|height|min-height|max-height|block-size|min-block-size|max-block-size):/.test(
      utility
    )
  )
}

function sharedControlDisplayClass(token) {
  const utility = utilityWithoutVariants(token)
  return (
    (utility !== 'hidden' &&
      /^(?:block|inline-block|inline|flex|inline-flex|table|inline-table|table-caption|table-cell|table-column|table-column-group|table-footer-group|table-header-group|table-row-group|table-row|flow-root|grid|inline-grid|contents|list-item)$/.test(
        utility
      )) ||
    utility.startsWith('[display:')
  )
}

function targetsSharedControlDescendant(token) {
  const boundary = token.lastIndexOf(':')
  if (boundary < 0) return false
  const variants = token.slice(0, boundary)
  const selectors = []
  let depth = 0
  let start = -1
  for (let index = 0; index < variants.length; index += 1) {
    if (variants[index] === '[') {
      if (depth === 0) start = index
      depth += 1
    } else if (variants[index] === ']' && depth > 0) {
      depth -= 1
      if (depth === 0 && start >= 0) {
        selectors.push(variants.slice(start + 1, index))
        start = -1
      }
    }
  }
  return selectors.some((selector) => {
    if (!selector.includes('&')) return false
    if (/(?:^|[>+~\s])(?:a|button|input|select|textarea)(?=$|[.#:[\s])/.test(selector)) return true
    return selectorAttributes(selector).some(
      (attribute) => attribute.name === 'data-slot' && sharedControlSlots.has(attribute.value)
    )
  })
}

function sharedControlClassFailures(sourceRoot, data) {
  const failures = []
  for (const [file, item] of data) {
    if (!item.syntax) continue
    const initializers = contractInitializers(item.syntax)
    visitContractAst(item.syntax, (element) => {
      if (element.type !== 'JSXOpeningElement') return
      const name = babelJsxName(element)
      const primitive = name ? item.shared.get(name) : undefined
      if (!primitive) return
      const classes = [...babelStaticClassTokens(element, initializers)]
      const violations = classes.filter(
        (token) =>
          targetsSharedControlDescendant(token) ||
          (sharedControlPrimitives.has(primitive) &&
            (sharedControlSizeClass(token) || sharedControlDisplayClass(token)))
      )
      if (violations.length === 0) return
      failures.push(
        `${relativeSourcePath(sourceRoot, file)}:${lineAt(item.source, element.start)} <${name}> restyles shared control geometry through class utilities: ${violations.toSorted().join(', ')}; use a shared variant or component layout prop`
      )
    })
  }
  return failures
}

function sharedControlSizeProperty(name) {
  return /^(?:padding(?:-[\w-]+)?|height|min-height|max-height|block-size|min-block-size|max-block-size)$/.test(
    name
  )
}

function sharedControlRootDisplay(name, value) {
  return name === 'display' && !/^none(?:\s*!important)?$/i.test(value)
}

const sharedRoles = new Set([
  'alertdialog',
  'button',
  'checkbox',
  'combobox',
  'dialog',
  'grid',
  'gridcell',
  'listbox',
  'menu',
  'menubar',
  'menuitem',
  'menuitemcheckbox',
  'menuitemradio',
  'option',
  'progressbar',
  'radio',
  'radiogroup',
  'scrollbar',
  'searchbox',
  'separator',
  'slider',
  'spinbutton',
  'switch',
  'tab',
  'tablist',
  'tabpanel',
  'textbox',
  'toolbar',
  'tooltip',
  'tree',
  'treegrid',
  'treeitem',
])

function selectorAttributes(selector) {
  return [
    ...selector.matchAll(
      /\[\s*([\w-]+)(?:\s*(?:[~|^$*]?=)\s*(?:"([^"]*)"|'([^']*)'|([^\]\s]+)))?[^\]]*\]/g
    ),
  ].map((match) => ({
    name: match[1].toLowerCase(),
    value: (match[2] ?? match[3] ?? match[4] ?? '').toLowerCase(),
  }))
}

const controlTagPattern = /^(?:a|button|input|select|textarea|label)(?=$|[.#:]|\[)/i
// State attributes only shared components set; a selector keyed on them is
// styling the component's states.
const sharedStateAttributes = new Set(['data-pressed', 'data-selected', 'data-highlighted'])

function sharedControlFlowProperty(name) {
  return /^(?:text-align|white-space|text-overflow|overflow(?:-x|-y)?|justify-content|z-index)$/.test(
    name
  )
}

function selectorCompounds(selector) {
  const compounds = []
  let start = 0
  let parens = 0
  let brackets = 0
  let quote = ''
  for (let index = 0; index < selector.length; index += 1) {
    const character = selector[index]
    if (quote) {
      if (character === '\\') index += 1
      else if (character === quote) quote = ''
      continue
    }
    if (character === '"' || character === "'") quote = character
    else if (character === '(') parens += 1
    else if (character === ')') parens -= 1
    else if (character === '[') brackets += 1
    else if (character === ']') brackets -= 1
    else if (
      parens === 0 &&
      brackets === 0 &&
      (character === '>' || character === '+' || character === '~' || /\s/.test(character))
    ) {
      compounds.push(selector.slice(start, index))
      start = index + 1
    }
  }
  compounds.push(selector.slice(start))
  return compounds.map((compound) => compound.trim()).filter(Boolean)
}

/** Whether the ancestor part of a complex selector sits inside a shared control or shared usage. */
function selectorContext(ancestors, usages) {
  const context = { control: false, shared: false }
  if (!ancestors.trim()) return context
  for (const alternative of expandSelectorAlternatives(ancestors)) {
    for (const compound of selectorCompounds(alternative.selector)) {
      const classes = selectorClasses(compound)
      const matched = [...usages.values()].filter(
        (usage) => classes.length > 0 && classes.every((name) => usage.classes.has(name))
      )
      const attributes = selectorAttributes(compound)
      if (
        matched.some((usage) =>
          [...usage.primitives].some((primitive) => sharedControlPrimitives.has(primitive))
        ) ||
        attributes.some(
          (attribute) =>
            (attribute.name === 'data-slot' && sharedControlSlots.has(attribute.value)) ||
            (attribute.name === 'role' && sharedControlRoles.has(attribute.value))
        ) ||
        controlTagPattern.test(compound)
      )
        context.control = true
      if (
        matched.length > 0 ||
        attributes.some(
          (attribute) =>
            attribute.name === 'data-slot' ||
            (attribute.name === 'role' && sharedRoles.has(attribute.value))
        )
      )
        context.shared = true
    }
  }
  return context
}

function sharedCssFailures(root, sourceRoot, files, sharedClasses) {
  const failures = []
  const usages = new Map()
  for (const item of sharedClasses) {
    const key = `${item.file}:${item.line}:${item.component}:${item.classNames.join(' ')}`
    const usage = usages.get(key) ?? {
      classes: new Set(item.classNames),
      labels: new Set(),
      primitives: new Set(),
    }
    usage.labels.add(`<${item.component}> at ${item.file}:${item.line}`)
    usage.primitives.add(item.sharedPrimitive)
    usages.set(key, usage)
  }

  for (const file of files.filter((path) => path.endsWith('.css'))) {
    const source = withoutComments(readFileSync(file, 'utf8'))
    for (const rule of parseCssRules(source)) {
      for (const complex of splitSelectorList(rule.selector)) {
        const subject = subjectSelector(complex)
        const context = selectorContext(complex.slice(0, complex.length - subject.length), usages)
        for (const alternative of expandSelectorAlternatives(subject)) {
          const selectorClassesFound = selectorClasses(alternative.selector)
          const matchedUsages = [...usages.values()].filter(
            (usage) =>
              selectorClassesFound.length > 0 &&
              selectorClassesFound.every((name) => usage.classes.has(name)) &&
              !excludesSharedUsage(usage, alternative.excluded)
          )
          const attributes = selectorAttributes(alternative.selector)
          const dataSlot = attributes.some((attribute) => attribute.name === 'data-slot')
          const controlDataSlot = attributes.some(
            (attribute) => attribute.name === 'data-slot' && sharedControlSlots.has(attribute.value)
          )
          const role = attributes.find(
            (attribute) => attribute.name === 'role' && sharedRoles.has(attribute.value)
          )?.value
          const controlRole = attributes.some(
            (attribute) => attribute.name === 'role' && sharedControlRoles.has(attribute.value)
          )
          const rawTag = alternative.selector.match(
            /^(a|button|details|fieldset|input|label|legend|option|select|summary|textarea)(?=$|[.#:]|\[)/i
          )?.[1]
          // A class-less element subject (`.badge-host span`) inside a shared control
          // reaches into the control's own rendering.
          const elementTag =
            selectorClassesFound.length === 0 && !rawTag
              ? alternative.selector.match(/^([a-z][a-z0-9-]*)(?=$|[.#:]|\[)/i)?.[1]
              : undefined
          const controlElement = Boolean(elementTag) && context.control
          const stateAttribute = attributes.find((attribute) =>
            sharedStateAttributes.has(attribute.name)
          )?.name
          const ariaAttribute =
            selectorClassesFound.length === 0 && (context.control || context.shared)
              ? attributes.find((attribute) => attribute.name.startsWith('aria-'))?.name
              : undefined
          const descendantTarget = controlElement || Boolean(stateAttribute || ariaAttribute)
          if (matchedUsages.length === 0 && !dataSlot && !role && !rawTag && !descendantTarget)
            continue
          const controlTarget =
            matchedUsages.some((usage) =>
              [...usage.primitives].some((primitive) => sharedControlPrimitives.has(primitive))
            ) ||
            controlDataSlot ||
            controlRole ||
            controlTagPattern.test(alternative.selector) ||
            descendantTarget
          const controlBoxTarget =
            controlTarget && !/::(?:before|after)(?:\b|$)/i.test(alternative.selector)
          const controlRootTarget =
            matchedUsages.some((usage) =>
              [...usage.primitives].some((primitive) => sharedControlRootPrimitives.has(primitive))
            ) ||
            controlDataSlot ||
            controlRole ||
            /^(?:a|button|input|select)(?=$|[.#:]|\[)/i.test(alternative.selector)
          const controlFlowTarget =
            !/::(?:before|after)(?:\b|$)/i.test(alternative.selector) &&
            (matchedUsages.some((usage) =>
              [...usage.primitives].some((primitive) => sharedControlFlowPrimitives.has(primitive))
            ) ||
              controlDataSlot ||
              attributes.some(
                (attribute) =>
                  attribute.name === 'data-slot' && sharedControlFlowSlots.has(attribute.value)
              ) ||
              controlRole ||
              controlTagPattern.test(alternative.selector))
          const properties = [
            ...new Set(
              rule.declarations
                .filter(
                  (entry) =>
                    visualProperty(entry.name) ||
                    (controlRootTarget && sharedControlRootDisplay(entry.name, entry.value)) ||
                    (controlBoxTarget && sharedControlSizeProperty(entry.name)) ||
                    (controlFlowTarget && sharedControlFlowProperty(entry.name))
                )
                .map((entry) => entry.name)
            ),
          ]
          if (properties.length === 0) continue
          const subjectName =
            selectorClassesFound.map((name) => `.${name}`).join('') ||
            (dataSlot
              ? '[data-slot]'
              : role
                ? `[role="${role}"]`
                : rawTag
                  ? `<${rawTag}>`
                  : stateAttribute || ariaAttribute
                    ? `[${stateAttribute ?? ariaAttribute}]`
                    : `<${elementTag}> inside a shared control`)
          const labels = new Set()
          for (const usage of matchedUsages) for (const label of usage.labels) labels.add(label)
          const references = matchedUsages.length > 0 ? ` used by ${[...labels].join(', ')}` : ''
          failures.push(
            `${relativeSourcePath(sourceRoot, file)}:${lineAt(source, rule.offset)} selector ${subjectName}${references} restyles shared UI: ${properties.join(', ')}; use a shared variant or remove the visual override`
          )
        }
      }
    }
  }
  return failures
}

function cssFailures(root, sourceRoot, files) {
  const failures = []
  const theme = sharedThemeTokens(root)
  if (theme.tokens.size === 0)
    failures.push(
      `${relative(root, theme.path)} is missing; install @adea-ai/ui before checking its theme contract`
    )
  let importsTheme = false

  for (const file of files.filter((path) => path.endsWith('.css'))) {
    const source = readFileSync(file, 'utf8')
    const code = withoutComments(source)
    importsTheme ||= /@import\s+['"]@adea-ai\/ui\/theme\.css['"]/.test(code)
    for (const entry of declarations(code)) {
      if (entry.name.startsWith('--')) {
        if (theme.tokens.has(entry.name)) {
          failures.push(
            `${relativeSourcePath(sourceRoot, file)}:${lineAt(source, entry.offset)} redefines shared token ${entry.name}; @adea-ai/ui owns theme values`
          )
        } else if (legacyToken(entry.name)) {
          failures.push(
            `${relativeSourcePath(sourceRoot, file)}:${lineAt(source, entry.offset)} defines legacy app token ${entry.name}; use @adea-ai/ui tokens directly`
          )
        } else {
          failures.push(
            `${relativeSourcePath(sourceRoot, file)}:${lineAt(source, entry.offset)} defines app-owned CSS token ${entry.name}; use a shared theme token or an approved geometry property`
          )
        }
        const aliases = [...entry.value.matchAll(/var\(\s*(--[\w-]+)/g)].map((match) => match[1])
        if (aliases.some((name) => theme.tokens.has(name))) {
          failures.push(
            `${relativeSourcePath(sourceRoot, file)}:${lineAt(source, entry.offset)} aliases a shared theme token in ${entry.name}; reference @adea-ai/ui tokens directly`
          )
        }
      }
      if (isLiteralColor(entry.value)) {
        failures.push(
          `${relativeSourcePath(sourceRoot, file)}:${lineAt(source, entry.offset)} uses a literal color in ${entry.name}; use a theme token`
        )
      }
    }
  }

  if (!importsTheme)
    failures.push('apps/web/src must import @adea-ai/ui/theme.css for shared theme tokens')
  return failures
}

function severity(setting) {
  return Array.isArray(setting) ? setting[0] : setting
}

function options(setting) {
  return Array.isArray(setting) && setting[1] && typeof setting[1] === 'object' ? setting[1] : {}
}

function matchesGlob(pattern, path) {
  // Match the glob grammar used by Oxlint, including bracket classes, braces,
  // and alternatives. Slashless ignore patterns match basenames at any depth.
  const normalized = normalizePathSeparators(pattern)
  return (
    pathMatchesGlob(path, normalized) ||
    (!normalized.includes('/') && pathMatchesGlob(path, `**/${normalized}`))
  )
}

function uiSuppressionFailures(sourceRoot, files, requiredRules, data) {
  const protectedNames = new Set(requiredRules.flatMap((rule) => [rule, rule.split('/').at(-1)]))
  const failures = []
  for (const file of files) {
    // Source files were parsed once already; reuse their comments instead of parsing again.
    const parsed = data.get(file)
    const source = parsed?.source ?? readFileSync(file, 'utf8')
    let comments
    try {
      comments = parsed?.syntax
        ? parsed.syntax.comments.map((comment) => ({ text: comment.value, offset: comment.start }))
        : contractComments(file, source)
    } catch (error) {
      failures.push(
        `${relativeSourcePath(sourceRoot, file)} cannot be scanned for lint suppressions: ${error.message}`
      )
      continue
    }
    for (const { text: comment, offset } of comments) {
      const directive = /\b(?:oxlint|eslint)-disable(?:-next-line|-line)?\b([\s\S]*)/.exec(comment)
      if (!directive) continue
      const rules = directive[1]
        .split('--')[0]
        .trim()
        .split(/[\s,]+/)
        .filter(Boolean)
      if (
        !rules.length ||
        rules.some((rule) => protectedNames.has(rule) || /^(?:adea|shadcn|jsx-a11y)[/:]/.test(rule))
      ) {
        failures.push(
          `${relativeSourcePath(sourceRoot, file)}:${lineAt(source, offset)} suppresses shared UI or accessibility lint; fix the component instead`
        )
      }
    }
  }
  return failures
}

function nestedWebLintConfigs(directory) {
  if (!existsSync(directory)) return []
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = resolve(directory, entry.name)
    if (entry.isDirectory()) return nestedWebLintConfigs(path)
    return /^\.(?:oxlintrc(?:\..+)?|oxlintignore|eslintignore)$/.test(entry.name) ? [path] : []
  })
}

function installedUiRules(root) {
  const require = createRequire(resolve(root, 'package.json'))
  const path = require.resolve('@adea-ai/ui/lint')
  const source = parseContractSource(path, readFileSync(path, 'utf8'))
  const names = new Set()
  visitContractAst(source, (node) => {
    if (
      node.type === 'ObjectProperty' &&
      !node.computed &&
      (node.key.name ?? node.key.value) === 'rules' &&
      node.value.type === 'ObjectExpression'
    ) {
      for (const rule of node.value.properties) {
        if (
          ['ObjectProperty', 'ObjectMethod'].includes(rule.type) &&
          !rule.computed &&
          ['StringLiteral', 'Identifier'].includes(rule.key.type)
        )
          names.add(`adea/${rule.key.name ?? rule.key.value}`)
      }
    }
  })
  if (!names.size) throw new Error('the installed plugin has no discoverable rule catalogue')
  return [...names]
}

function lintConfigFailures(root, data) {
  const path = resolve(root, '.oxlintrc.json')
  if (!existsSync(path)) return ['.oxlintrc.json is missing']
  let config
  try {
    config = JSON.parse(readFileSync(path, 'utf8'))
  } catch (error) {
    return [`.oxlintrc.json is invalid JSON: ${error.message}`]
  }
  const failures = []
  if (!(config.plugins ?? []).includes('jsx-a11y'))
    failures.push('.oxlintrc.json must keep accessibility lint enabled')
  if (config.extends && (!Array.isArray(config.extends) || config.extends.length))
    failures.push(
      '.oxlintrc.json must own the complete web lint policy; external config inheritance can hide exemptions'
    )
  let requiredRules = uiRules
  try {
    requiredRules = [...new Set([...uiRules, ...installedUiRules(root)])]
  } catch (error) {
    failures.push(`Cannot inspect installed @adea-ai/ui lint rules: ${error.message}`)
  }
  if (!(config.jsPlugins ?? []).includes('@shadcn/lint'))
    failures.push('.oxlintrc.json must load @shadcn/lint')
  if (!(config.jsPlugins ?? []).includes('@adea-ai/ui/lint'))
    failures.push('.oxlintrc.json must load @adea-ai/ui/lint')
  const componentPrefixes = config.settings?.shadcn?.ui
  const prefixes = Array.isArray(componentPrefixes) ? componentPrefixes : [componentPrefixes]
  if (!prefixes.includes('@adea-ai/ui/components')) {
    failures.push(
      '.oxlintrc.json must configure shadcn.ui to recognize @adea-ai/ui/components as the shared component source'
    )
  }
  const lintSettings = [
    config.settings,
    ...(config.overrides ?? []).map((override) => override.settings),
  ]
  for (const settings of lintSettings) {
    const ignoredImports = settings?.shadcn?.ignoreImports
    if (
      (Array.isArray(ignoredImports) ? ignoredImports : [ignoredImports]).some(
        (pattern) => typeof pattern === 'string' && pattern.length
      )
    ) {
      failures.push(
        '.oxlintrc.json shadcn.ignoreImports excludes shared components; import exemptions are prohibited'
      )
    }
    if (settings?.shadcn?.ui !== undefined) {
      const values = Array.isArray(settings.shadcn.ui) ? settings.shadcn.ui : [settings.shadcn.ui]
      if (!values.includes('@adea-ai/ui/components'))
        failures.push('.oxlintrc.json override must preserve the shared shadcn.ui source')
    }
  }
  for (const rule of requiredRules) {
    if (severity(config.rules?.[rule]) !== 'error')
      failures.push(`.oxlintrc.json must keep ${rule} at error severity`)
  }
  for (const [index, override] of (config.overrides ?? []).entries()) {
    if (
      override.jsPlugins !== undefined &&
      !['@adea-ai/ui/lint', '@shadcn/lint'].every((plugin) => override.jsPlugins.includes(plugin))
    ) {
      failures.push(`.oxlintrc.json overrides[${index}] removes shared UI lint plugins`)
    }
    if (override.plugins !== undefined && !override.plugins.includes('jsx-a11y')) {
      failures.push(`.oxlintrc.json overrides[${index}] removes accessibility lint`)
    }
    for (const rule of requiredRules) {
      if (override.rules?.[rule] !== undefined && severity(override.rules[rule]) !== 'error') {
        failures.push(
          `.oxlintrc.json overrides[${index}] weakens ${rule}; UI rules apply to every file`
        )
      }
    }
  }

  const settingsFor = (rule) =>
    [
      config.rules?.[rule],
      ...(config.overrides ?? []).map((override) => override.rules?.[rule]),
    ].filter((setting) => setting !== undefined)
  for (const [index, setting] of settingsFor('shadcn/no-restyle').entries()) {
    const policy = options(setting)
    if ((policy.allow ?? []).length > 0 || (policy.contracts ?? []).length > 0) {
      failures.push(
        `.oxlintrc.json shadcn/no-restyle setting ${index} has component or class exemptions`
      )
    }
    for (const category of restyleDenyCategories) {
      if (!(policy.deny ?? []).includes(category)) {
        failures.push(`.oxlintrc.json shadcn/no-restyle setting ${index} must deny ${category}`)
      }
    }
  }

  for (const rule of ['shadcn/no-raw-colors', 'shadcn/no-arbitrary-values']) {
    for (const [index, setting] of settingsFor(rule).entries()) {
      if (
        (options(setting).allow ?? []).length > 0 ||
        (options(setting).contracts ?? []).length > 0
      ) {
        failures.push(`.oxlintrc.json ${rule} setting ${index} has exemptions`)
      }
    }
  }

  for (const [index, setting] of settingsFor('shadcn/no-inline-styles').entries()) {
    if (
      (options(setting).contracts ?? []).length > 0 ||
      (options(setting).allow ?? []).length > 0
    ) {
      failures.push(
        `.oxlintrc.json shadcn/no-inline-styles setting ${index} has JSX style exemptions; geometry belongs in a shared layout primitive`
      )
    }
  }

  const classSettings = [
    config.rules?.['shadcn/no-unknown-classes'],
    ...(config.overrides ?? [])
      .map((item) => item.rules?.['shadcn/no-unknown-classes'])
      .filter(Boolean),
  ]
  for (const setting of classSettings) {
    for (const pattern of options(setting).allow ?? []) {
      if (pattern.includes('*')) {
        failures.push(
          `.oxlintrc.json wildcard class allow ${pattern} permits future custom skins; use exact utilities`
        )
      } else {
        failures.push(
          `.oxlintrc.json class allow ${pattern} is a grandfathered exemption; declare a real @utility instead`
        )
      }
    }
  }
  const ignoredPaths = Array.isArray(config.ignorePatterns)
    ? config.ignorePatterns
    : typeof config.ignorePatterns === 'string'
      ? [config.ignorePatterns]
      : []
  const webSourcePaths = [
    'apps/web/src/App.tsx',
    'apps/web/src/shadcn.css',
    'apps/web/src/components/Example.tsx',
    ...filesBelow(resolve(root, sourceRootPath), true).map((file) =>
      normalizePathSeparators(relative(root, file))
    ),
  ]
  const ignoreFile = resolve(root, '.eslintignore')
  if (existsSync(ignoreFile)) {
    ignoredPaths.push(
      ...readFileSync(ignoreFile, 'utf8')
        .split(/\r?\n/)
        .map((pattern) => pattern.trim())
        .filter((pattern) => pattern && !pattern.startsWith('#') && !pattern.startsWith('!'))
    )
  }
  if (
    ignoredPaths.some((pattern) =>
      webSourcePaths.some((sourcePath) => matchesGlob(pattern, sourcePath))
    )
  ) {
    failures.push(
      '.oxlintrc.json ignores apps/web source; shared UI lint must cover all application files'
    )
  }
  failures.push(
    ...uiSuppressionFailures(
      resolve(root, sourceRootPath),
      filesBelow(resolve(root, sourceRootPath), true),
      requiredRules,
      data
    )
  )
  for (const nested of [
    resolve(root, 'apps/.oxlintrc.json'),
    resolve(root, 'apps/web/.oxlintrc.json'),
    ...nestedWebLintConfigs(resolve(root, sourceRootPath)),
  ]) {
    if (existsSync(nested))
      failures.push(
        `${relative(root, nested)} replaces the central web lint policy; configure strict rules in the root .oxlintrc.json`
      )
  }
  return failures
}

export function collectWebUiContractFailures(root = defaultRoot) {
  const sourceRoot = resolve(root, sourceRootPath)
  if (!existsSync(sourceRoot)) return [`${sourceRootPath} is missing`]
  const files = filesBelow(sourceRoot)
  const data = sourceData(files)
  const failures = []

  for (const [file, item] of data) {
    if (item.parseError)
      failures.push(
        `${relativeSourcePath(sourceRoot, file)} cannot be parsed for UI contract checks: ${item.parseError}`
      )
  }

  for (const file of removedFiles) {
    if (existsSync(resolve(sourceRoot, file)))
      failures.push(`${file} must stay removed; use @adea-ai/ui`)
  }
  failures.push(...dependencyFailures(root))
  failures.push(...primitiveImportFailures(root, sourceRoot, data))
  failures.push(...bareSharedButtonFailures(sourceRoot, data))
  failures.push(...rawControlFailures(sourceRoot, data))
  failures.push(...imperativeDomFailures(sourceRoot, data))
  failures.push(...jsxSpreadFailures(sourceRoot, data))
  failures.push(...actionButtonFailures(sourceRoot, data))
  failures.push(...fieldSetFailures(sourceRoot, data))
  failures.push(...cssFailures(root, sourceRoot, files))
  failures.push(...sharedCssFailures(root, sourceRoot, files, collectSharedClasses(root, data)))
  failures.push(...sharedControlClassFailures(sourceRoot, data))
  failures.push(...sharedReexportFailures(sourceRoot, data))
  failures.push(...jsxColorFailures(sourceRoot, data))
  failures.push(...sharedSlotFailures(root))
  failures.push(...lintConfigFailures(root, data))
  failures.push(...labelControlFailures(root, data))
  return failures
}

/** @param {string} root @param {ContractFileSystem} snapshot */
export function collectWebUiContractSnapshotFailures(root, snapshot) {
  return contractFileSystem.run(snapshot, () => collectWebUiContractFailures(root))
}

export function verifyWebUiContract(root = defaultRoot) {
  const failures = collectWebUiContractFailures(root)
  if (failures.length) {
    throw new Error(
      `Web UI contract failed (${failures.length}):\n${failures.map((failure) => `- ${failure}`).join('\n')}`
    )
  }
  console.log(
    'Web UI contract: shared primitives, theme-owned styles, no consumer JSX styles, and strict UI lint rules'
  )
}

if (import.meta.main) {
  const { runWebUiContract } = await import('../../tools/host/web-ui-contract.mjs')
  await runWebUiContract(defaultRoot, collectWebUiContractSnapshotFailures, removedFiles)
}
