import { createHash } from 'node:crypto'
import { constants } from 'node:fs'
import { lstat, mkdtemp, open, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'
import { hostNative, hostSync } from './operation-effect.mjs'

/** @typedef {typeof import('../../scripts/release/stage-mlx-runtime.mjs').mlxStagingContract} StagingContract */

/** @param {string} dir @param {string[]} required @param {string[]} [optional] */
function exactLayout(dir, required, optional = []) {
  return Effect.gen(function* () {
    const st = yield* hostNative(() => lstat(dir))
    if (!st.isDirectory() || st.isSymbolicLink())
      return yield* hostSync(() => {
        throw new Error('Invalid privacy bundle directory')
      })
    const names = yield* hostNative(() => readdir(dir))
    if (
      required.some((name) => !names.includes(name)) ||
      names.some((name) => !required.includes(name) && !optional.includes(name))
    )
      return yield* hostSync(() => {
        throw new Error('Invalid privacy bundle layout')
      })
    return names
  })
}

/** @param {string} path @param {number} max */
function snapshot(path, max) {
  return Effect.acquireUseRelease(
    hostNative(() => open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)),
    (file) =>
      Effect.gen(function* () {
        const st = yield* hostNative(() => file.stat())
        if (!st.isFile() || st.nlink !== 1 || st.mode & 0o111 || st.size < 1 || st.size > max)
          return yield* hostSync(() => {
            throw new Error('Invalid privacy bundle file')
          })
        const data = Buffer.alloc(st.size)
        let size = 0
        while (size < data.length) {
          const result = yield* hostNative(() => file.read(data, size, data.length - size, null))
          if (!result.bytesRead)
            return yield* hostSync(() => {
              throw new Error('Privacy file changed')
            })
          size += result.bytesRead
        }
        const after = yield* hostNative(() => file.stat())
        if (after.size !== st.size || after.mtimeMs !== st.mtimeMs || after.ctimeMs !== st.ctimeMs)
          return yield* hostSync(() => {
            throw new Error('Privacy file changed')
          })
        return { path, data }
      }),
    (file) => Effect.promise(() => file.close())
  )
}

/** @param {Buffer} data */
function decodeInfo(data) {
  return Effect.scoped(
    Effect.gen(function* () {
      const dir = yield* Effect.acquireRelease(
        hostNative(() => mkdtemp(join(tmpdir(), 'cortana-mlx-plist-'))),
        (path) => Effect.promise(() => rm(path, { recursive: true, force: true }))
      )
      const path = join(dir, 'Info.plist')
      yield* hostNative(() => writeFile(path, data, { flag: 'wx', mode: 0o600 }))
      let output = ''
      let size = 0
      const result = yield* runCiProcessEffect({
        command: '/usr/bin/plutil',
        args: ['-convert', 'json', '-o', '-', path],
        timeoutMs: 5_000,
        onChunk: (stream, chunk) => {
          if (stream !== 'stdout') return
          size += chunk.length
          if (size > 32 * 1024) throw new Error('Invalid generated Info.plist')
          output += chunk.toString('utf8')
        },
      })
      return yield* hostSync(() => {
        if (result.error || result.timedOut || result.code !== 0)
          throw new Error('Invalid generated Info.plist')
        return JSON.parse(output)
      })
    })
  )
}

/** @param {string} path @param {StagingContract} contract */
export function inspectPrivacyEffect(path, contract) {
  return Effect.gen(function* () {
    const st = yield* hostNative(() => lstat(path))
    if (st.isSymbolicLink() || !st.isDirectory())
      return yield* hostSync(() => {
        throw new Error('Invalid privacy bundle path')
      })
    const root = yield* hostNative(() => readdir(path))
    let manifestPath, infoPath
    if (root.includes('Contents')) {
      yield* exactLayout(path, ['Contents'])
      const contents = join(path, 'Contents')
      const children = yield* exactLayout(contents, ['Resources'], ['Info.plist'])
      const resources = join(contents, 'Resources')
      yield* exactLayout(resources, [contract.manifest])
      manifestPath = join(resources, contract.manifest)
      if (children.includes('Info.plist')) infoPath = join(contents, 'Info.plist')
    } else {
      yield* exactLayout(path, [contract.manifest], ['Info.plist'])
      manifestPath = join(path, contract.manifest)
      if (root.includes('Info.plist')) infoPath = join(path, 'Info.plist')
    }
    const manifest = yield* snapshot(manifestPath, contract.privacySize)
    if (
      manifest.data.length !== contract.privacySize ||
      createHash('sha256').update(manifest.data).digest('hex') !== contract.privacySha256
    )
      return yield* hostSync(() => {
        throw new Error('Swift Crypto privacy manifest differs from pinned source')
      })
    if (!infoPath) return [manifest]
    const info = yield* snapshot(infoPath, contract.infoMax)
    const decoded = yield* decodeInfo(info.data)
    const canonical = yield* hostSync(() => contract.canonicalBundleInfo(decoded))
    return [manifest, { path: info.path, data: canonical }]
  })
}
