import { GlobalRegistrator } from '@happy-dom/global-registrator'

// Mocked browser environment for Solid component tests, registered before any
// test file (and therefore before the render helpers in ./render.ts) evaluates.
GlobalRegistrator.register()

// The overlay primitives wait for subtree animations before measuring floating elements.
// happy-dom does not implement the Web Animations API yet, so expose the
// browser-compatible empty result used when no animations are active.
if (!Element.prototype.getAnimations) {
  Element.prototype.getAnimations = () => []
}

// Solid 2 writes an element's only text child through `textContent`, and the
// number 0 is a text a count badge shows. Browsers write "0"; happy-dom skips
// any falsy value and leaves the element empty, so the next count crashes
// Solid's in-place text update. Write what a browser writes.
const textContent = Object.getOwnPropertyDescriptor(Element.prototype, 'textContent')!
Object.defineProperty(Element.prototype, 'textContent', {
  ...textContent,
  set(this: Element, value: unknown) {
    textContent.set!.call(this, value === null || value === undefined ? value : String(value))
  },
})

// Presence tracking treats a non-"none" animation-name as an active
// exit animation and waits for `animationend`. happy-dom reports the empty
// string for unset animation names, which would leave closed overlays
// mounted forever, so normalize it to the real browser default.
const nativeGetComputedStyle = globalThis.getComputedStyle
globalThis.getComputedStyle = ((element: Element, pseudoElt?: string | null) => {
  const styles = nativeGetComputedStyle(element, pseudoElt)
  if (styles.animationName !== '') return styles

  // Happy DOM v21 returns a CSSStyleDeclaration proxy that rejects
  // defineProperty. Expose the browser default without mutating that proxy.
  return new Proxy(styles, {
    get(target, property) {
      const value = Reflect.get(target, property, target)
      if (property === 'animationName' && value === '') return 'none'
      return typeof value === 'function' ? value.bind(target) : value
    },
  })
}) as typeof getComputedStyle

// A failed matcher prints its received value. Bun walks a happy-dom node's
// whole object graph (window, document, every listener) to print it, which
// costs tens of seconds per failed `waitFor` attempt such as
// `expect(queryByRole(...)).toBeNull()` while an element is still leaving.
// Print nodes as their markup instead.
Object.defineProperty(Node.prototype, Symbol.for('nodejs.util.inspect.custom'), {
  configurable: true,
  value(this: Node) {
    return this instanceof Element ? this.outerHTML.slice(0, 500) : `#${this.nodeName}`
  },
})

const { configure } = await import('@testing-library/dom')

// Cold Bun workers and the first happy-dom render can exceed Testing
// Library's one-second polling default on developer machines. Keep the test
// harness bounded, but leave enough time for a legitimate initial render when
// Code Foundry is running independent suites in parallel.
configure({ asyncUtilTimeout: 10_000 })
