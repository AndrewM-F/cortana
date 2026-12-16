import { Effect } from 'effect'
import { runCiProcessEffect } from './ci-process.mjs'

/** @typedef {{platform?: NodeJS.Platform, runProcess?: typeof runCiProcessEffect, kill?: typeof process.kill}} CleanupOptions */

/** @param {number} pid @param {string} home @param {CleanupOptions} [options] */
export function stopSmokeTreeEffect(pid, home, options = {}) {
  const platform = options.platform ?? process.platform
  const runProcess = options.runProcess ?? runCiProcessEffect
  return Effect.uninterruptible(
    Effect.gen(function* () {
      if (platform === 'win32') {
        yield* runProcess({
          command: 'taskkill',
          args: ['/PID', String(pid), '/T', '/F'],
          timeoutMs: 30_000,
        }).pipe(Effect.catch(() => Effect.void))
        // After the launcher exits, WebView2 helpers can survive outside /T but retain this private home.
        const escapedHome = home.replaceAll("'", "''")
        yield* runProcess({
          command: 'powershell.exe',
          args: [
            '-NoProfile',
            '-NonInteractive',
            '-Command',
            `$pattern = '*' + [System.Management.Automation.WildcardPattern]::Escape('${escapedHome}') + '*'; Get-CimInstance Win32_Process | Where-Object { $_.ProcessId -ne $PID -and $_.CommandLine -like $pattern } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }`,
          ],
          timeoutMs: 30_000,
        }).pipe(Effect.catch(() => Effect.void))
        return
      }
      yield* Effect.sync(() => {
        try {
          ;(options.kill ?? process.kill)(-pid, 'SIGKILL')
        } catch {
          /* the group already exited */
        }
      })
    })
  )
}
