import { spawnSync } from 'node:child_process'
import { Effect } from 'effect'

const MAX_PROCESS_ROWS = 8

/** @param {unknown} value */
function safeProcessName(value) {
  const name = String(value).trim()
  return /^[A-Za-z0-9_.+-]{1,32}$/.test(name) ? name : 'other'
}

/** @param {unknown} processTable @param {number} processGroupId @param {number} [limit] */
export function parseProcessGroupMembers(processTable, processGroupId, limit = MAX_PROCESS_ROWS) {
  const members = []
  for (const line of String(processTable).split(/\r?\n/)) {
    const match = line.match(/^\s*(\d+)\s+(\d+)\s+(\d+)\s+(.+?)\s*$/)
    if (!match || Number(match[3]) !== Number(processGroupId)) continue
    members.push({ pid: Number(match[1]), ppid: Number(match[2]), name: safeProcessName(match[4]) })
  }
  members.sort((left, right) => left.pid - right.pid)
  return { members: members.slice(0, limit), total: members.length }
}

/** @param {number} processGroupId @param {typeof spawnSync} [run] */
export function snapshotProcessGroupEffect(processGroupId, run = spawnSync) {
  return Effect.sync(() => {
    if (!Number.isSafeInteger(processGroupId) || processGroupId < 1)
      return { available: false, reason: 'process group id unavailable', members: [], total: 0 }
    try {
      const result = run('ps', ['-eo', 'pid=,ppid=,pgid=,comm='], {
        encoding: 'utf8',
        timeout: 250,
        maxBuffer: 64 * 1_024,
        windowsHide: true,
      })
      if (result.error || result.status !== 0) {
        const reason =
          /** @type {NodeJS.ErrnoException | undefined} */ (result.error)?.code === 'ETIMEDOUT'
            ? 'process snapshot timed out'
            : 'process list unavailable'
        return { available: false, reason, members: [], total: 0 }
      }
      return { available: true, ...parseProcessGroupMembers(result.stdout, processGroupId) }
    } catch {
      return { available: false, reason: 'process list unavailable', members: [], total: 0 }
    }
  })
}
