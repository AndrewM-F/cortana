import { createSignal, onCleanup, type Accessor } from 'solid-js'

/**
 * Shared foreground/visibility signal, driven by the browser's
 * visibilitychange and focus/blur events in both the web and desktop shells.
 *
 * One signal and one listener set back every caller: App-level polling,
 * source-job polling, and several settings workflows all consumed separate
 * copies, which registered duplicate DOM listeners per consumer.
 */
export function useDesktopForeground(): Accessor<boolean> {
  subscribers += 1
  if (subscribers === 1) install()
  onCleanup(() => {
    subscribers -= 1
    if (subscribers === 0) teardown()
  })
  return foreground
}

const [foreground, setForeground] = createSignal(
  typeof document === 'undefined' || document.visibilityState !== 'hidden'
)

let subscribers = 0
let visible = typeof document === 'undefined' || document.visibilityState !== 'hidden'
let focused = true

const syncForeground = () => setForeground(visible && focused)
const markVisible = () => {
  visible = document.visibilityState !== 'hidden'
  syncForeground()
}
const markFocused = () => {
  focused = true
  syncForeground()
}
const markBlurred = () => {
  focused = false
  syncForeground()
}

function install() {
  if (typeof window === 'undefined') return
  visible = document.visibilityState !== 'hidden'
  // Resync focus on every install: a blurred window will not re-emit blur, so
  // a shared stale flag would freeze every later subscriber in the background
  // state.
  focused = typeof document.hasFocus === 'function' ? document.hasFocus() : true
  syncForeground()
  window.addEventListener('focus', markFocused)
  window.addEventListener('blur', markBlurred)
  document.addEventListener('visibilitychange', markVisible)
}

function teardown() {
  window.removeEventListener('focus', markFocused)
  window.removeEventListener('blur', markBlurred)
  document.removeEventListener('visibilitychange', markVisible)
}
