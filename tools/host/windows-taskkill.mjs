import { spawn } from 'node:child_process'
import { Effect } from 'effect'

/** Run and reap the native tree terminator. @param {number} pid @param {number} timeoutMs @param {typeof spawn} [start] */
export function taskkillEffect(pid, timeoutMs, start = spawn) {
  return Effect.callback((resume) => {
    let child
    try {
      child = start('taskkill.exe', ['/PID', String(pid), '/T', '/F'], {
        stdio: 'ignore',
        windowsHide: true,
      })
    } catch {
      resume(Effect.succeed(false))
      return
    }
    let settled = false
    let timedOut = false
    /** @param {boolean} success */
    const finish = (success) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      resume(Effect.succeed(success))
    }
    child.once('error', () => finish(false))
    child.once('close', (code) => finish(!timedOut && code === 0))
    const timer = setTimeout(() => {
      timedOut = true
      try {
        if (!child.kill('SIGKILL')) finish(false)
      } catch {
        finish(false)
      }
    }, timeoutMs)
    return Effect.sync(() => {
      clearTimeout(timer)
      if (!settled) child.kill('SIGKILL')
    })
  })
}
