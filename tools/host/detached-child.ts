import { Effect } from 'effect'
import type { ChildProcess } from 'node:child_process'

export function stopDetachedChildEffect(
  child: ChildProcess | undefined,
  {
    platform = process.platform,
    killProcess = process.kill,
    gracePeriodMs = 2_000,
  }: { platform?: NodeJS.Platform; killProcess?: typeof process.kill; gracePeriodMs?: number } = {}
) {
  return Effect.uninterruptible(
    Effect.suspend(() => {
      if (!child?.pid || child.exitCode !== null) return Effect.void
      const pid = child.pid
      const kill = (signal: NodeJS.Signals) => {
        if (platform === 'win32') {
          child.kill(signal)
          return
        }
        try {
          killProcess(-pid, signal)
        } catch (error) {
          if ((error as NodeJS.ErrnoException)?.code !== 'ESRCH') child.kill(signal)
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
        const finish = (result: Effect.Effect<void>) => {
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
