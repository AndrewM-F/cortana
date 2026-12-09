import { expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import {
  CONTEXT_CONTRACT_VERSION,
  DERIVED_MEMORY_CONTRACT_VERSION,
  RETRIEVAL_CONTRACT_VERSION,
} from '../../apps/web/src/api/contracts.ts'
import {
  parseBrainStatus,
  parseContextBundle,
  parseDerivedMemoryResponse,
} from '../../apps/web/src/api/responseParsers.ts'

const root = resolve(import.meta.dir, '../..')
const fixture = JSON.parse(readFileSync(resolve(root, 'tests/fixtures/wire-schemas.json'), 'utf8'))
const examples = JSON.parse(
  readFileSync(resolve(root, 'tests/fixtures/context-wire-examples.json'), 'utf8')
)
const statusMemory = JSON.parse(
  readFileSync(resolve(root, 'tests/fixtures/status-memory-wire-examples.json'), 'utf8')
)
const typesSource = readFileSync(resolve(root, 'apps/web/src/types.ts'), 'utf8')

// Extract the property names of each `export type X = { ... }` block in the
// hand-mirror. Nested braces in template literals don't occur in this file;
// the blocks terminate at a line that is exactly `}`.
const typeFields = new Map()
for (const match of typesSource.matchAll(/^export type (\w+) = \{$/gm)) {
  const name = match[1]
  const start = match.index + match[0].length
  const end = typesSource.indexOf('\n}', start)
  const body = typesSource.slice(start, end === -1 ? undefined : end)
  const fields = new Set()
  for (const field of body.matchAll(/^\s{2}([a-zA-Z_]\w*)[??]?:/gm)) {
    fields.add(field[1])
  }
  typeFields.set(name, fields)
}

// The capture lane names the response objects the web actually consumes;
// every schema property must exist in its hand-mirrored type.
const schemaToHandMirror = {
  ContextBundle: 'ContextBundle',
  ReflectResponse: 'ReflectResponse',
  AnswerResponse: 'AnswerResponse',
  DerivedMemoryResponse: 'DerivedMemoryResponse',
  BrainStatus: 'BrainStatus',
  IngestionStatus: 'IngestionStatus',
}

for (const [schemaName, typeName] of Object.entries(schemaToHandMirror)) {
  test(`${schemaName} wire schema properties exist in the ${typeName} hand-mirror`, () => {
    const schema = fixture[schemaName]
    expect(schema).toBeDefined()
    const properties = Object.keys(schema.properties ?? {})
    expect(properties.length).toBeGreaterThan(0)
    const mirror = typeFields.get(typeName)
    expect(mirror).toBeDefined()
    for (const property of properties) {
      expect(mirror.has(property)).toBe(true)
    }
  })
}

test('wire schema fixture covers every audited wire type', () => {
  expect(Object.keys(fixture).toSorted()).toEqual(
    [
      'AnswerResponse',
      'BrainStatus',
      'ContextBundle',
      'DerivedMemoryResponse',
      'IngestionStatus',
      'ReflectResponse',
    ].toSorted()
  )
})

test('native ContextBundle schema pins the versions emitted by Cortana', () => {
  const { properties, required } = fixture.ContextBundle
  expect(properties.contract_version.const).toBe(CONTEXT_CONTRACT_VERSION)
  expect(properties.retrieval_contract_version.const).toBe(RETRIEVAL_CONTRACT_VERSION)
  expect(required).toContain('contract_version')
  expect(required).toContain('retrieval_contract_version')
})

test('the live client decodes native hybrid and degraded context examples', () => {
  const hybrid = parseContextBundle(examples.valid.hybrid)
  expect(hybrid.evidence[0].metadata.revision).toBe('synthetic-revision')
  expect(hybrid.evidence[0].lexical_rank).toBeNull()
  expect(hybrid.memory_revision).toBe(3)

  const degraded = parseContextBundle(examples.valid.degraded)
  expect(degraded.retrieval_mode).toBe('lexical-fallback')
  expect(degraded.degradation).toEqual({ code: 'retrieval_degraded' })
  expect(degraded.memory_revision).toBeUndefined()
})

for (const [name, overrides] of Object.entries(examples.invalid_pin_overrides)) {
  test(`the live client rejects the native context example with ${name}`, () => {
    expect(() => parseContextBundle({ ...examples.valid.hybrid, ...overrides })).toThrow(
      'Context bundle'
    )
  })
}

// Overrides replace leaves and merge nested objects, so `{ query: { mode } }`
// changes one field of the native body and keeps the rest of it.
function withOverrides(base, overrides) {
  const result = structuredClone(base)
  for (const [key, value] of Object.entries(overrides)) {
    const current = result[key]
    result[key] =
      value &&
      typeof value === 'object' &&
      !Array.isArray(value) &&
      current &&
      typeof current === 'object'
        ? withOverrides(current, value)
        : value
  }
  return result
}

function collectIntegers(value, path, found) {
  if (typeof value === 'number' && Number.isInteger(value)) found.push([path, value])
  else if (Array.isArray(value))
    value.forEach((item, index) => collectIntegers(item, `${path}[${index}]`, found))
  else if (value && typeof value === 'object')
    for (const [key, item] of Object.entries(value)) collectIntegers(item, `${path}.${key}`, found)
  return found
}

test('the native derived memory version matches the client pin', () => {
  expect(statusMemory.derived_memory_contract_version).toBe(DERIVED_MEMORY_CONTRACT_VERSION)
  expect(statusMemory.valid.derived_memory.contract_version).toBe(DERIVED_MEMORY_CONTRACT_VERSION)
})

test('the live client decodes the native status body', () => {
  const status = parseBrainStatus(statusMemory.valid.status)
  expect(status.status).toBe('ok')
  expect(status.memory.active).toBe(1)
  expect(['extractive', 'synthesized']).toContain(status.query.mode)
  // Absent optional fields stay absent rather than becoming null.
  expect('stats_warning' in statusMemory.valid.status).toBe(false)
})

test('the live client decodes the native derived memory body', () => {
  const derived = parseDerivedMemoryResponse(statusMemory.valid.derived_memory)
  expect(derived.canonical_memory_mutated).toBe(false)
  expect(derived.representations.length).toBeGreaterThan(0)
})

test('native status and derived memory integers are safe JavaScript integers', () => {
  const integers = collectIntegers(statusMemory.valid, 'valid', [])
  expect(integers.length).toBeGreaterThan(0)
  for (const [path, value] of integers) {
    expect({ path, safe: Number.isSafeInteger(value) && value >= 0 }).toEqual({ path, safe: true })
  }
})

const parsers = { status: parseBrainStatus, derived_memory: parseDerivedMemoryResponse }
for (const [family, cases] of Object.entries(statusMemory.invalid_overrides)) {
  for (const [name, overrides] of Object.entries(cases)) {
    test(`the live client rejects the native ${family} example with ${name}`, () => {
      const body = withOverrides(statusMemory.valid[family], overrides)
      expect(() => parsers[family](body)).toThrow('response was malformed')
    })
  }
}
