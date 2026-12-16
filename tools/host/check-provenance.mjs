import { readHostText } from './operation-effect.mjs'
import { access } from 'node:fs/promises'
import { join } from 'node:path'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostNative, hostSync, runHostOperation } from './operation-effect.mjs'

/** @typedef {{file: string, text: string}} Source */
/** @typedef {{noticePaths: (notice: string, topLevel: string[]) => {paths: string[], failures: string[]}, checkHeaders: (notice: string, sources: Source[]) => string[], checkCitation: (text: string, manifests: string[]) => string[], isSource: (file: string) => boolean}} ProvenanceRules */
/** @param {string} path */
const present = (path) =>
  hostNative(async () => {
    try {
      await access(path)
      return true
    } catch {
      return false
    }
  })
/** @param {string} path */
const read = (path) => hostNative((signal) => readHostText(path, signal))
/** @param {string} root @param {string[]} args */
function gitEffect(root, args) {
  return Effect.gen(function* () {
    /** @type {Buffer[]} */ const stdout = []
    let bytes = 0
    const result = yield* runCiProcessEffect({
      command: 'git',
      args,
      cwd: root,
      timeoutMs: Infinity,
      onChunk: (stream, chunk) => {
        if (stream !== 'stdout') return
        bytes += chunk.length
        if (bytes > 1024 * 1024) throw new Error('git output exceeded limit')
        stdout.push(chunk)
      },
    })
    return yield* hostSync(() => {
      if (result.error || result.code !== 0) throw result.error ?? new Error('git command failed')
      return Buffer.concat(stdout).toString('utf8').split('\n').filter(Boolean)
    })
  })
}
/** @param {string} root @param {ProvenanceRules} rules */
function provenanceEffect(root, rules) {
  return Effect.gen(function* () {
    /** @type {string[]} */ const failures = []
    for (const file of ['NOTICE', 'CITATION.cff'])
      if (!(yield* present(join(root, file)))) failures.push(`${file} is missing`)
    if (failures.length) {
      yield* Effect.sync(() => console.error(failures.join('\n')))
      return 1
    }
    const notice = yield* read(join(root, 'NOTICE'))
    const citation = yield* read(join(root, 'CITATION.cff'))
    const top = yield* gitEffect(root, ['ls-tree', '--name-only', 'HEAD'])
    const paths = yield* hostSync(() => rules.noticePaths(notice, top))
    failures.push(...paths.failures)
    for (const path of paths.paths)
      if (!(yield* present(join(root, path))))
        failures.push(`NOTICE names ${path}, which does not exist`)
    const scanned = (yield* gitEffect(root, ['ls-files'])).filter(rules.isSource)
    const sources = yield* Effect.forEach(scanned, (file) =>
      read(join(root, file)).pipe(Effect.map((text) => ({ file, text })))
    )
    failures.push(...(yield* hostSync(() => rules.checkHeaders(notice, sources))))
    /** @type {string[]} */ const manifests = []
    for (const path of ['package.json', 'packages/ui/package.json'])
      if (yield* present(join(root, path))) manifests.push(yield* read(join(root, path)))
    failures.push(...(yield* hostSync(() => rules.checkCitation(citation, manifests))))
    if (failures.length) {
      yield* Effect.sync(() =>
        console.error(
          `provenance check failed:\n${failures.map((line) => `  - ${line}`).join('\n')}`
        )
      )
      return 1
    }
    yield* Effect.sync(() =>
      console.log(
        `provenance check passed: ${paths.paths.length} paths, ${scanned.length} files scanned`
      )
    )
    return 0
  })
}
/** @param {string} root @param {ProvenanceRules} rules @param {{signal?: AbortSignal}} [options] */
export function runProvenanceCheck(root, rules, options) {
  return runHostOperation(provenanceEffect(root, rules), options)
}
