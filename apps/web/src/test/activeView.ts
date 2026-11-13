import { within } from 'solid-testing-library'

/**
 * Queries scoped to the view on screen. The Knowledge view stays mounted but
 * hidden after its first visit, so a page-wide text query can also match its
 * sidebar while another view is showing.
 */
export function activeView() {
  const content = document.querySelector('.m7-app-content')
  const view = [...(content?.children ?? [])].find(
    (element): element is HTMLElement => element instanceof HTMLElement && !element.hidden
  )
  if (!view) throw new Error('No visible application view')
  return within(view)
}
