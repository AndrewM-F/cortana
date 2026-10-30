// A stand-in for Playwright, for the render-all capture-order regressions. render-all.mjs loads it through its
// --playwright argument. It records events only as the scenario in FAKE_PW_SCENARIO says, so the tests can place a
// request event exactly inside the capture. No browser is started.
//   clean          no events
//   late-failure   a required image fails while the screenshot is taken
//   late-pending   a required image starts during the screenshot and fails 100 ms later
import { writeFileSync } from 'node:fs'

const scenario = process.env.FAKE_PW_SCENARIO || 'clean'

function fakeRequest(resourceType, url, errorText) {
  return {
    resourceType: () => resourceType,
    url: () => url,
    failure: () => (errorText ? { errorText } : null),
  }
}

class FakePage {
  constructor() {
    this.handlers = {}
  }
  on(event, fn) {
    ;(this.handlers[event] ??= []).push(fn)
    return this
  }
  emit(event, arg) {
    for (const fn of this.handlers[event] ?? []) fn(arg)
  }
  async route() {}
  async goto() {}
  async addStyleTag() {}
  async waitForTimeout(ms) {
    await new Promise((resolve) => setTimeout(resolve, Math.min(ms, 20)))
  }
  async evaluate() {
    return []
  }
  async screenshot({ path }) {
    writeFileSync(path, Buffer.from('fake-png'))
    if (scenario === 'late-failure') {
      this.emit(
        'requestfailed',
        fakeRequest('image', 'http://127.0.0.1:9/late.png', 'net::ERR_CONNECTION_REFUSED')
      )
    }
    if (scenario === 'late-pending') {
      const request = fakeRequest('image', 'http://127.0.0.1:9/late.png', null)
      this.emit('request', request)
      setTimeout(
        () =>
          this.emit(
            'requestfailed',
            fakeRequest('image', 'http://127.0.0.1:9/late.png', 'net::ERR_CONNECTION_REFUSED')
          ),
        100
      )
    }
  }
  async close() {}
}

export const chromium = {
  async launch() {
    return {
      version: () => 'fake-playwright',
      async newPage() {
        return new FakePage()
      },
      async close() {},
    }
  },
}
