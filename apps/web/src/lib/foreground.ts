import { createSignal, onSettled, type Accessor } from 'solid-js'

/**
 * Shared foreground/visibility signal, driven by the browser's
 * visibilitychange and focus/blur events in both the web and desktop shells.
 *
 * One signal and one listener set back every caller: App-level polling,
 * source-job polling, and several settings workflows all consumed separate
 * copies, which registered duplicate DOM listeners per consumer.
 */
export function useDesktopForeground(): Accessor<boolean> {
  // Installing resyncs the signal, a write, so it waits until the caller has
  // settled: Solid 2 forbids writes from a component body.
  onSettled(() => {
    subscribers += 1
    if (subscribers === 1) install()
    return () => {
      subscribers -= 1
      if (subscribers === 0) teardown()
    }
  })
  return currentForeground
}

// Until the listeners are installed the shared signal may hold the last
// subscriber's stale state (a blurred window does not re-emit blur), and the
// install that resyncs it only runs once the caller settles. A read before
// then answers from the live document state instead. The signal is read
// either way, so the reader follows the resync when it lands.
const currentForeground: Accessor<boolean> = () => {
  const value = foreground()
  return installed ? value : liveForeground()
}
const liveForeground = () =>
  typeof document === 'undefined' ||
  (document.visibilityState !== 'hidden' &&
    (typeof document.hasFocus === 'function' ? document.hasFocus() : true))

const [foreground, setForeground] = createSignal(
  typeof document === 'undefined' || document.visibilityState !== 'hidden'
)

let subscribers = 0
let installed = false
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
  installed = true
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
  installed = false
  window.removeEventListener('focus', markFocused)
  window.removeEventListener('blur', markBlurred)
  document.removeEventListener('visibilitychange', markVisible)
}
