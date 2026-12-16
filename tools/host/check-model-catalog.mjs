#!/usr/bin/env node
import { readHostText } from './operation-effect.mjs'

import { createHash, createPublicKey, verify as verifySignature } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Cause, Effect, Exit, Result } from 'effect'
import { hostNative, hostSync } from './operation-effect.mjs'

const repositoryRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)))
export const SIGNING_KEY_CONFIG = 'packaging/app-library/signing-key.json'
const MODEL_CATALOG_DOMAIN = 'cortana.model-catalog.signature.v1'
const MODEL_CATALOG_CONTRACT = 'cortana.model-catalog.v1'
const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex')

// Field order matches Rust serde serialization used by ModelCatalog::digest.
const fields = {
  catalog: ['contract_version', 'models'],
  model: [
    'id',
    'source_revision',
    'task',
    'quality_rank',
    'dimensions',
    'max_tokens',
    'license',
    'supported_runtimes',
    'supported_backends',
    'quantizations',
  ],
  license: ['id', 'url', 'requires_acceptance'],
  quantization: ['name', 'size_bytes', 'platforms', 'runtimes', 'backends', 'files'],
  platform: ['os', 'architecture'],
  file: ['name', 'url', 'size_bytes', 'sha256'],
}

/** @returns {never} */
function invalidCatalogSignature() {
  throw new Error('model_catalog_signature_invalid')
}

/** @param {unknown} value @param {string[]} keys @returns {Record<string, unknown>} */
function orderedObject(value, keys) {
  if (
    value === null ||
    typeof value !== 'object' ||
    Array.isArray(value) ||
    Object.keys(value).length !== keys.length ||
    keys.some((key) => !Object.hasOwn(value, key))
  ) {
    invalidCatalogSignature()
  }
  const record = /** @type {Record<string, unknown>} */ (value)
  return Object.fromEntries(keys.map((key) => [key, record[key]]))
}

/** @param {unknown} catalog */
function serializeCatalog(catalog) {
  const ordered = orderedObject(catalog, fields.catalog)
  if (
    ordered.contract_version !== MODEL_CATALOG_CONTRACT ||
    !Array.isArray(ordered.models) ||
    ordered.models.length === 0
  ) {
    invalidCatalogSignature()
  }
  ordered.models = ordered.models.map((model) => {
    const normalized = orderedObject(model, fields.model)
    normalized.license = orderedObject(normalized.license, fields.license)
    if (!Array.isArray(normalized.quantizations)) invalidCatalogSignature()
    normalized.quantizations = normalized.quantizations.map((quantization) => {
      const variant = orderedObject(quantization, fields.quantization)
      if (!Array.isArray(variant.platforms) || !Array.isArray(variant.files)) {
        invalidCatalogSignature()
      }
      variant.platforms = variant.platforms.map((platform) =>
        orderedObject(platform, fields.platform)
      )
      variant.files = variant.files.map((file) => orderedObject(file, fields.file))
      return variant
    })
    return normalized
  })
  return Buffer.from(JSON.stringify(ordered), 'utf8')
}

/** Verify the model-domain signature using the configured trusted public key.
 * @param {unknown} signed @param {unknown} config
 */
export function verifySignedModelCatalog(signed, config) {
  try {
    const envelope = orderedObject(signed, ['catalog', 'key_id', 'signature'])
    const trusted = orderedObject(config, ['key_id', 'public_key'])
    if (
      typeof trusted.key_id !== 'string' ||
      trusted.key_id.length === 0 ||
      envelope.key_id !== trusted.key_id ||
      typeof trusted.public_key !== 'string' ||
      typeof envelope.signature !== 'string'
    ) {
      invalidCatalogSignature()
    }

    const publicBytes = Buffer.from(trusted.public_key, 'base64')
    const signature = Buffer.from(envelope.signature, 'base64')
    if (
      publicBytes.length !== 32 ||
      signature.length !== 64 ||
      publicBytes.toString('base64') !== trusted.public_key ||
      signature.toString('base64') !== envelope.signature
    ) {
      invalidCatalogSignature()
    }

    const catalogBytes = serializeCatalog(envelope.catalog)
    const digest = createHash('sha256').update(catalogBytes).digest('hex')
    const message = Buffer.from(`${MODEL_CATALOG_DOMAIN}\0${digest}`, 'utf8')
    const publicKey = createPublicKey({
      key: Buffer.concat([ED25519_SPKI_PREFIX, publicBytes]),
      format: 'der',
      type: 'spki',
    })
    if (!verifySignature(null, message, publicKey, signature)) invalidCatalogSignature()
    return digest
  } catch {
    invalidCatalogSignature()
  }
}

/** @param {string} catalogPath @param {string} [root] */
export function verifySignedModelCatalogFile(catalogPath, root = repositoryRoot) {
  const operation = Effect.gen(function* () {
    const config = yield* Effect.sync(() =>
      JSON.parse(readFileSync(resolve(root, SIGNING_KEY_CONFIG), 'utf8'))
    )
    const signed = yield* Effect.sync(() => JSON.parse(readFileSync(resolve(catalogPath), 'utf8')))
    return verifySignedModelCatalog(signed, config)
  })
  const exit = Effect.runSyncExit(operation)
  if (Exit.isSuccess(exit)) return exit.value
  const defect = Cause.findDefect(exit.cause)
  if (Result.isSuccess(defect)) throw defect.success
  throw new Error('model catalog verification interrupted')
}

/** @param {string} catalogPath @param {string} [root] */
export function verifySignedModelCatalogFileEffect(catalogPath, root = repositoryRoot) {
  return Effect.gen(function* () {
    const configText = yield* hostNative((signal) =>
      readHostText(resolve(root, SIGNING_KEY_CONFIG), signal)
    )
    const config = yield* hostSync(() => JSON.parse(configText))
    const signedText = yield* hostNative((signal) => readHostText(resolve(catalogPath), signal))
    const signed = yield* hostSync(() => JSON.parse(signedText))
    return yield* hostSync(() => verifySignedModelCatalog(signed, config))
  })
}
