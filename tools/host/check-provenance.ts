import { readHostText } from './operation-effect.ts'
import { access } from 'node:fs/promises'
import { join } from 'node:path'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.ts'
import { hostNative, hostSync, runHostOperation } from './operation-effect.ts'

type Source = { file: string; text: string }
type ProvenanceRules = {
  noticePaths: (notice: string, topLevel: string[]) => { paths: string[]; failures: string[] }
  checkHeaders: (notice: string, sources: Source[]) => string[]
  checkCitation: (text: string, manifests: string[]) => string[]
  isSource: (file: string) => boolean
}
const present = (path: string) =>
  hostNative(async () => {
    try {
      await access(path)
      return true
    } catch {
      return false
    }
  })
const read = (path: string) => hostNative((signal) => readHostText(path, signal))
function gitEffect(root: string, args: string[]) {
  return Effect.gen(function* () {
    const stdout: Buffer[] = []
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
function provenanceEffect(root: string, rules: ProvenanceRules) {
  return Effect.gen(function* () {
    const failures: string[] = []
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
    const manifests: string[] = []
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
export function runProvenanceCheck(
  root: string,
  rules: ProvenanceRules,
  options?: { signal?: AbortSignal }
) {
  return runHostOperation(provenanceEffect(root, rules), options)
}
