import { readFile, readdir } from 'node:fs/promises'
import { Effect } from 'effect'
import { hostNative } from './operation-effect.mjs'

/** A zombie cannot touch owned files, even if a container has no init to reap it.
 * @param {number} pid
 * @param {{platform?: NodeJS.Platform, kill?: typeof process.kill, readdir?: typeof readdir, readFile?: typeof readFile}} [options]
 */
export function groupHasLiveMembersEffect(pid, options = {}) {
  return Effect.gen(function* () {
    const {
      platform = process.platform,
      kill = process.kill,
      readdir: list = readdir,
      readFile: read = readFile,
    } = options
    if (platform === 'win32') {
      try {
        kill(pid, 0)
        return true
      } catch (error) {
        return /** @type {NodeJS.ErrnoException} */ (error).code !== 'ESRCH'
      }
    }
    try {
      kill(-pid, 0)
    } catch (error) {
      return /** @type {NodeJS.ErrnoException} */ (error).code !== 'ESRCH'
    }
    if (platform !== 'linux') return true
    const entries = yield* hostNative(() => list('/proc')).pipe(
      Effect.catch(() => Effect.succeed(undefined))
    )
    if (!entries) return true
    for (const name of entries) {
      if (!/^\d+$/.test(name)) continue
      const stat = yield* hostNative(() => read(`/proc/${name}/stat`, 'utf8')).pipe(
        Effect.catch((error) =>
          /** @type {NodeJS.ErrnoException} */ (error.original).code === 'ENOENT'
            ? Effect.succeed(undefined)
            : Effect.succeed(null)
        )
      )
      if (stat === undefined) continue
      if (stat === null) return true
      const end = stat.lastIndexOf(')')
      if (end < 0) return true
      const [state, , group] = stat.slice(end + 2).split(' ')
      if (Number(group) === pid && state !== 'Z' && state !== 'X') return true
    }
    return false
  })
}
