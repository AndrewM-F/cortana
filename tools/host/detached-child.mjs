import { Effect } from 'effect'

/**
 * @param {import('node:child_process').ChildProcess | undefined} child
 * @param {{ platform?: NodeJS.Platform, killProcess?: typeof process.kill, gracePeriodMs?: number }} [options]
 */
export function stopDetachedChildEffect(
  child,
  { platform = process.platform, killProcess = process.kill, gracePeriodMs = 2_000 } = {}
) {
  return Effect.uninterruptible(
    Effect.suspend(() => {
      if (!child?.pid || child.exitCode !== null) return Effect.void
      const pid = child.pid
      /** @param {NodeJS.Signals} signal */
      const kill = (signal) => {
        if (platform === 'win32') {
          child.kill(signal)
          return
        }
        try {
          killProcess(-pid, signal)
        } catch (error) {
          if (/** @type {NodeJS.ErrnoException} */ (error)?.code !== 'ESRCH') child.kill(signal)
        }
      }
      return Effect.callback((resume) => {
        let settled = false
        const onExit = () => finish(Effect.void)
        child.once('exit', onExit)
        const timer = setTimeout(() => {
          try {
            if (child.exitCode === null) kill('SIGKILL')
            finish(Effect.void)
          } catch (error) {
            finish(Effect.die(error))
          }
        }, gracePeriodMs)
        const cleanup = () => {
          clearTimeout(timer)
          child.removeListener('exit', onExit)
        }
        /** @param {Effect.Effect<void>} result */
        const finish = (result) => {
          if (settled) return
          settled = true
          cleanup()
          resume(result)
        }
        try {
          kill('SIGTERM')
        } catch (error) {
          finish(Effect.die(error))
        }
        return Effect.sync(cleanup)
      })
    })
  )
}
