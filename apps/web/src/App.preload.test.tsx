import { afterEach, expect, mock, test } from 'bun:test'
import { cleanup, render, waitFor } from './test/render'
import { demoStatus } from './demo/demo'

// Its own file, because each view's module is replaced by one that records its first load. The
// module that is loaded stays an empty view: this only asks what the page fetches ahead of use.
const loaded: string[] = []
const recorded = (path: string, name: string) =>
  mock.module(path, () => {
    loaded.push(name)
    return { [name]: () => null, default: () => null }
  })
recorded('./components/shell/ActivityInbox', 'ActivityInbox')
recorded('./components/WorkspaceResults', 'AnswerView')
recorded('./components/UtilityView', 'UtilityView')
recorded('./components/KnowledgeGraphView', 'KnowledgeGraphView')
recorded('./components/HelpCenterDialog', 'HelpCenterDialog')
recorded('@adea-ai/app-framework/app-about', 'ApplicationAbout')

const realApi = await import('./api/api')
await mock.module('./api/api', () => ({
  ...realApi,
  getStatus: () => Promise.resolve(demoStatus),
  getDocuments: () => Promise.resolve({ documents: [], next_cursor: null, truncated: false }),
}))
const idle: IdleRequestCallback[] = []
window.requestIdleCallback = (work) => {
  return idle.push(work)
}
const { App } = await import('./App')

afterEach(cleanup)

test('every view is fetched ahead, so opening one while the runtime is stopped keeps the page', async () => {
  render(() => <App />)
  await waitFor(() => expect(idle.length).toBeGreaterThan(0))
  await new Promise((resolve) => setTimeout(resolve, 0))
  expect(loaded).not.toContain('AnswerView')
  for (const work of idle.splice(0)) work({ didTimeout: false, timeRemaining: () => 1 })
  await waitFor(() =>
    expect(loaded.toSorted()).toEqual([
      'ActivityInbox',
      'AnswerView',
      'ApplicationAbout',
      'HelpCenterDialog',
      'KnowledgeGraphView',
      'UtilityView',
    ])
  )
})
