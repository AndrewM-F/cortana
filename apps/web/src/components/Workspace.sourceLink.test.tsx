import { Toaster } from '@adea-ai/ui/components/ui/toast'
import type { ComponentProps } from 'solid-js'
import { afterEach, expect, mock, test } from 'bun:test'
import { cleanup, fireEvent, render, screen, waitFor } from '../test/render'
import { canonicalDocument } from '../test/fixtures'

afterEach(cleanup)

// The source-link toast only exists in the desktop shell, where a blocked
// native open reports back to the page instead of falling back to a window.
const realApi = await import('../api/api')
mock.module('../api/api', () => ({
  ...realApi,
  isDesktopApp: true,
  openDesktopUrl: () => Promise.reject(new Error('blocked by desktop URL policy')),
}))
const { Workspace } = await import('./Workspace')

const props = {
  query: 'release',
  answer: null,
  reflection: null,
  evidence: [],
  selected: 0,
  loading: false,
  error: '',
  document: null,
  documentLoading: false,
  graph: null,
  graphLoading: false,
  graphError: '',
  tab: 'document' as const,
  onTabChange: () => {},
  onSelect: () => {},
  onSelectDocument: () => {},
  onRetry: () => {},
}

function WorkspaceWithFeedback(input: ComponentProps<typeof Workspace>) {
  return (
    <>
      <Workspace {...input} />
      <Toaster />
    </>
  )
}

async function expectSourceLinkToast() {
  fireEvent.click(await screen.findByRole('link', { name: 'Open original source' }))
  const toast = await waitFor(() => {
    const visible = [...document.querySelectorAll('[data-slot="toast"]')].find((card) =>
      card.textContent?.includes('Cortana could not open the original source.')
    )
    expect(visible).toBeTruthy()
    return visible!
  })
  expect(toast.closest('article')).toBeNull()
  await waitFor(() =>
    expect(document.querySelector('[aria-live="assertive"]')?.textContent).toContain(
      'Cortana could not open the original source.'
    )
  )
}

test('a blocked source link in the document tab announces the error without shifting the pane', async () => {
  render(() => (
    <WorkspaceWithFeedback
      {...props}
      document={{ ...canonicalDocument, uri: 'https://example.test/doc' }}
    />
  ))
  await expectSourceLinkToast()
})

test('a blocked source link in the evidence tab announces the error without shifting the pane', async () => {
  render(() => (
    <WorkspaceWithFeedback
      {...props}
      tab="sources"
      evidence={[
        {
          chunk_id: 'release-notes',
          source: 'work-code',
          source_id: 'release-1',
          title: 'Release notes',
          uri: 'https://example.test/evidence',
          content: 'Evidence excerpt',
          score: 0.9,
          semantic_rank: 1,
          lexical_rank: null,
          updated_at: '2026-01-01T00:00:00Z',
        },
      ]}
    />
  ))
  await expectSourceLinkToast()
})
