#!/usr/bin/env node

import { createHash, createPublicKey, verify as verifySignature } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const repositoryRoot = resolve(fileURLToPath(new URL('..', import.meta.url)))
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

function invalidCatalogSignature() {
  throw new Error('model_catalog_signature_invalid')
}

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
  return Object.fromEntries(keys.map((key) => [key, value[key]]))
}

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

/** Verify the model-domain signature using the configured trusted public key. */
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

export function verifySignedModelCatalogFile(catalogPath, root = repositoryRoot) {
  const config = JSON.parse(readFileSync(resolve(root, SIGNING_KEY_CONFIG), 'utf8'))
  const signed = JSON.parse(readFileSync(resolve(catalogPath), 'utf8'))
  return verifySignedModelCatalog(signed, config)
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [catalogPath] = process.argv.slice(2)
  if (!catalogPath) {
    console.error('usage: check-model-catalog.mjs <signed-catalog.json>')
    process.exit(2)
  }
  try {
    const digest = verifySignedModelCatalogFile(catalogPath)
    console.log(`verified model catalog ${digest}`)
  } catch {
    console.error('refusing: model_catalog_signature_invalid')
    process.exit(1)
  }
}
