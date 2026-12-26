import { isActionDisabled } from './test/actionState'
import { searchField, submitSearch } from './test/searchMenu'
import { expect, mock, test } from 'bun:test'
import { fireEvent, render, screen, waitFor, within } from './test/render'
import { HelpCenterDialog } from './components/HelpCenterDialog'
import { shortcutLabel } from './shortcuts'
import { answerResponse } from './test/fixtures'
import {
  App,
  RAIL_LABELS,
  openSidebarDestination,
  railButton,
  renderApp,
  selectHeaderAction,
  state,
} from './test/utilityAppHarness'

type DictationStubProps = {
  draft: boolean
  onText(text: string, final: boolean): void
  onFinal?(text: string): void
}

// Whether each dictation started from text still being written, not a past search.
const dictatedDrafts: boolean[] = []

// A synthetic dictation: one click delivers a partial result, then the final result and its
// auto-send in one synchronous turn, the order the framework's DictationButton uses.
mock.module('./voice/SearchDictationButton', () => ({
  SearchDictationButton: (props: DictationStubProps) => {
    const button = document.createElement('button')
    button.type = 'button'
    button.setAttribute('aria-label', 'Dictate search')
    button.addEventListener('click', () => {
      dictatedDrafts.push(props.draft)
      props.onText('reliable releases', false)
      props.onText('reliable release notes', true)
      props.onFinal?.('reliable release notes')
    })
    return button
  },
}))

test('every sidebar destination is enabled and the persistent search remains available', async () => {
  await renderApp()
  for (const label of RAIL_LABELS) {
    const button = railButton(label)
    expect(isActionDisabled(button)).toBe(false)
    expect(button.tagName).toBe('BUTTON')
  }
  expect(screen.getByRole('button', { name: 'Search and reflect' })).toBeTruthy()
})
test('the rail utilities menu keeps the footer destinations one step away', async () => {
  await renderApp()
  // The menu is the only place Index, support, and Settings live now, so each
  // remains reachable from the single trigger.
  fireEvent.pointerDown(
    screen.getByRole('button', {
      name: 'User settings',
    })
  )
  const items = await screen.findAllByRole('menuitem')
  // The shared account menu puts Cortana's index first, followed by support,
  // about, feedback, and settings. Desktop updates are omitted in web mode.
  expect(items.map((item) => item.textContent)).toEqual([
    'Index',
    'About',
    'Help Center',
    'Send Feedback',
    'Settings' + shortcutLabel('MOD,'),
  ])
  fireEvent.click(screen.getByRole('menuitem', { name: 'Index' }))
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Index',
      })
    ).toBeTruthy()
  )
  expect(screen.queryAllByRole('menuitem')).toHaveLength(0)
})
test('titlebar controls perform real navigation actions', async () => {
  state.answer = () => Promise.resolve(answerResponse)
  await renderApp()
  await selectHeaderAction('Filter documents')
  // The menu defers both focus restoration and its aria-hidden cleanup past the
  // select event; assert the behavior directly: focus must land on the
  // filter once the menu has fully dismissed.
  await waitFor(
    () => {
      const filter = document.getElementById('document-filter')
      expect(filter !== null && document.activeElement === filter).toBe(true)
    },
    {
      timeout: 3_000,
    }
  )
  await selectHeaderAction('Open conversations')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'Conversations',
      })
    ).toBeTruthy()
  )
})
test('the global search shortcut leaves Settings through shared navigation', async () => {
  await renderApp()
  fireEvent.keyDown(window, { key: ',', metaKey: true })
  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Desktop settings' })).toBeTruthy()
  )

  const shortcut = new KeyboardEvent('keydown', {
    key: 'k',
    metaKey: true,
    bubbles: true,
    cancelable: true,
  })
  window.dispatchEvent(shortcut)

  await waitFor(() =>
    expect(screen.queryByRole('heading', { name: 'Desktop settings' })).toBeNull()
  )
  expect(railButton('Knowledge').hasAttribute('data-active')).toBe(true)
  expect(shortcut.defaultPrevented).toBe(true)
})
test('the shared search shortcut remains global while app shortcuts ignore text input', async () => {
  await renderApp()
  fireEvent.click(screen.getByRole('button', { name: 'Search and reflect' }))
  const input = await screen.findByLabelText('Search your knowledge')

  const commandShortcut = new KeyboardEvent('keydown', {
    key: 'p',
    metaKey: true,
    bubbles: true,
    cancelable: true,
  })
  input.dispatchEvent(commandShortcut)
  expect(commandShortcut.defaultPrevented).toBe(false)
  expect(screen.queryByRole('dialog', { name: 'Cortana command palette' })).toBeNull()

  const searchShortcut = new KeyboardEvent('keydown', {
    key: 'k',
    metaKey: true,
    bubbles: true,
    cancelable: true,
  })
  input.dispatchEvent(searchShortcut)
  expect(searchShortcut.defaultPrevented).toBe(true)
})
test('navigation and source-header actions use the shared icon-button primitive', async () => {
  await renderApp()
  expect(
    screen.getByRole('button', { name: 'Source settings' }).getAttribute('aria-label')
  ).toBeTruthy()
  expect(
    screen
      .getByRole('button', {
        name: 'Actions',
      })
      .getAttribute('aria-haspopup')
  ).toBe('menu')
})
test('the help dialog composes project links from the shared help page', () => {
  render(() => <HelpCenterDialog open onClose={() => {}} />)
  const dialog = screen.getByRole('dialog', { name: 'Help Center' })
  const openProject = within(dialog).getByRole('link', {
    name: /GitLab project/,
  })
  expect(openProject.getAttribute('href')).toBe('https://gitlab.com/adea-ai/ade/cortana')
  const notes = within(dialog).getByRole('link', { name: /Release notes/ })
  expect(notes.getAttribute('href')).toBe('https://github.com/AndrewM-F/cortana/releases')
})
test('search history arrows navigate previous and next queries', async () => {
  state.answer = (query?: string) =>
    Promise.resolve({
      ...answerResponse,
      query: query || answerResponse.query,
      answer: `Answer for ${query || answerResponse.query}`,
    })
  render(() => <App />)
  const submit = submitSearch
  submit('release cadence')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'release cadence',
      })
    ).toBeTruthy()
  )
  submit('desktop status')
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'desktop status',
      })
    ).toBeTruthy()
  )
  const previous = screen.getByRole('button', {
    name: 'Previous search query',
  })
  const next = screen.getByRole('button', {
    name: 'Next search query',
  })
  expect(isActionDisabled(previous)).toBe(false)
  expect(isActionDisabled(next)).toBe(true)
  fireEvent.click(previous)
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'release cadence',
      })
    ).toBeTruthy()
  )
  expect(searchField().value).toBe('release cadence')
  expect(isActionDisabled(next)).toBe(false)
  fireEvent.click(next)
  await waitFor(() =>
    expect(
      screen.getByRole('heading', {
        level: 1,
        name: 'desktop status',
      })
    ).toBeTruthy()
  )
})
test('Help lists the real keyboard shortcuts and project links', async () => {
  state.answer = () => Promise.resolve(answerResponse)
  await renderApp()
  await openSidebarDestination('Help Center')
  const dialog = await screen.findByRole('dialog', { name: 'Help Center' })
  expect(within(dialog).getByText('Open the search menu')).toBeTruthy()
  expect(within(dialog).getByText('Toggle the command palette')).toBeTruthy()
  expect(within(dialog).getByText('Open the document filter')).toBeTruthy()
  expect(within(dialog).getByText('Close panels and the palette')).toBeTruthy()
  const project = within(dialog).getByRole('link', {
    name: /GitLab project/,
  })
  expect(project.getAttribute('href')).toBe('https://gitlab.com/adea-ai/ade/cortana')
  const docs = within(dialog).getByRole('link', {
    name: /Documentation/,
  })
  expect(docs.getAttribute('href')).toBe('https://adea.dev/docs/reference/cortana/')
  // Without the desktop bridge the links stay plain anchors, not intercepted.
  expect(docs.getAttribute('rel')).toContain('noopener')

  const searchShortcutLabel = within(dialog).getByText('Open the search menu')
  const searchShortcutRow = searchShortcutLabel.closest('li')
  expect(searchShortcutRow).toBeTruthy()
  const displayedSearchKeys = Array.from(searchShortcutRow!.querySelectorAll('kbd')).map((key) =>
    key.textContent?.trim()
  )
  const modifier = shortcutLabel('MOD')
  expect(displayedSearchKeys).toEqual([modifier, 'K'])

  const searchShortcut = new KeyboardEvent('keydown', {
    key: 'k',
    metaKey: modifier === '⌘',
    ctrlKey: modifier === 'Ctrl',
    bubbles: true,
    cancelable: true,
  })
  window.dispatchEvent(searchShortcut)

  expect(searchShortcut.defaultPrevented).toBe(true)
  const searchInput = await screen.findByLabelText('Search your knowledge')
  await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Help Center' })).toBeNull())
  await waitFor(() => expect(document.activeElement).toBe(searchInput))
})
test('web support links treat noopener popups returning null as successful opens', async () => {
  const originalOpen = Object.getOwnPropertyDescriptor(window, 'open')
  const openedUrls: string[] = []
  Object.defineProperty(window, 'open', {
    configurable: true,
    value: (url: string) => {
      openedUrls.push(url)
      return null
    },
  })
  try {
    await renderApp()
    await openSidebarDestination('Send Feedback')
    await waitFor(() => expect(openedUrls).toHaveLength(1))
    expect(openedUrls[0]).toContain('https://gitlab.com/adea-ai/ade/cortana/-/issues/new?')
    expect(document.querySelector('[data-slot="toast"][data-opened]')).toBeNull()

    await openSidebarDestination('About')
    const about = await screen.findByRole('dialog', { name: 'About Cortana' })
    fireEvent.click(within(about).getByRole('link', { name: 'View source' }))
    await waitFor(() => expect(openedUrls).toHaveLength(2))
    expect(openedUrls[1]).toBe('https://gitlab.com/adea-ai/ade/cortana')
    expect(document.querySelector('[data-slot="toast"][data-opened]')).toBeNull()
  } finally {
    if (originalOpen) Object.defineProperty(window, 'open', originalOpen)
    else Reflect.deleteProperty(window, 'open')
  }
})
test('a final dictation result searches the final text, not the partial or prior query', async () => {
  const queries: (string | undefined)[] = []
  state.answer = (query) => {
    queries.push(query)
    return Promise.resolve(answerResponse)
  }
  await renderApp()
  // Earlier searches can leave a saved query; dictation starts here from an empty one.
  fireEvent.input(searchField(), { target: { value: '' } })
  expect(searchField().value).toBe('')
  fireEvent.click(await screen.findByRole('button', { name: 'Dictate search' }))
  await waitFor(() => expect(queries).toEqual(['reliable release notes']))
})
test('dictation adds to typed text but not to the search the box still shows', async () => {
  dictatedDrafts.length = 0
  await renderApp()
  // The box starts with an example search nobody typed.
  expect(searchField().value).not.toBe('')
  fireEvent.click(await screen.findByRole('button', { name: 'Dictate search' }))
  await waitFor(() => expect(screen.queryByLabelText('Search your knowledge')).toBeNull())
  expect(searchField().value).toBe('reliable release notes')
  await waitFor(() => expect(screen.getByRole('button', { name: 'Dictate search' })).toBeTruthy())
  fireEvent.click(screen.getByRole('button', { name: 'Dictate search' }))
  await waitFor(() => expect(screen.queryByLabelText('Search your knowledge')).toBeNull())
  fireEvent.input(searchField(), { target: { value: 'notes about' } })
  fireEvent.click(await screen.findByRole('button', { name: 'Dictate search' }))
  expect(dictatedDrafts).toEqual([false, false, true])
})
