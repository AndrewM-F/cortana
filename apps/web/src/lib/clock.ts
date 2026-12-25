import { createEffect, createSignal, type Accessor } from 'solid-js'

import { useDesktopForeground } from './foreground'

/**
 * The current time in milliseconds, advancing every second while `active` and the window is in
 * the foreground. Elapsed times read it because a running job's own fields do not change between
 * polls, so nothing else would refresh them. An idle or hidden view runs no timer.
 */
export function createClock(active: Accessor<boolean>): Accessor<number> {
  const [now, setNow] = createSignal(Date.now())
  const foreground = useDesktopForeground()
  createEffect(
    () => active() && foreground(),
    (ticking) => {
      if (!ticking) return
      setNow(Date.now())
      const timer = window.setInterval(() => setNow(Date.now()), 1_000)
      return () => window.clearInterval(timer)
    }
  )
  return now
}
