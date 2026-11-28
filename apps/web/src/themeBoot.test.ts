import { afterEach, beforeEach, describe, expect, test } from 'bun:test'

import { APPEARANCE_STORAGE_KEY, DEFAULT_THEME } from './theme'
import { themeBootSource } from './themeBoot'

const root = () => document.documentElement
const themeLinks = () => [...document.querySelectorAll('[data-theme-stylesheet]')]

function runBoot(stored?: unknown, stylesheets?: Readonly<Record<string, string>>) {
  localStorage.clear()
  if (stored !== undefined) localStorage.setItem(APPEARANCE_STORAGE_KEY, JSON.stringify(stored))
  // oxlint-disable-next-line no-new-func -- the boot script is a string by design
  new Function(themeBootSource(stylesheets))()
}

describe('theme boot script', () => {
  beforeEach(() => {
    root().removeAttribute('data-theme')
    root().removeAttribute('data-appearance')
    root().classList.remove('dark')
  })
  afterEach(() => {
    localStorage.clear()
    for (const link of document.querySelectorAll('[data-theme-stylesheet]')) link.remove()
  })

  const sheets = {
    'adea-dark': '/assets/theme-adea-dark-fixture.css',
    nord: '/assets/theme-nord-fixture.css',
  }

  test('preloads only the stored dark theme before first paint', () => {
    runBoot({ appearance: 'dark', darkThemeId: 'nord' }, sheets)
    expect(root().dataset['theme']).toBe('nord')
    expect(themeLinks()).toHaveLength(1)
    expect(themeLinks()[0]?.getAttribute('href')).toBe(sheets['nord'])
    expect(themeLinks()[0]?.getAttribute('blocking')).toBe('render')
  })

  test('loads only the dark default for malformed and light selections', () => {
    for (const stored of [
      { appearance: 'dark', darkThemeId: '../../unlisted' },
      { appearance: 'light', lightThemeId: 'adea-light' },
    ]) {
      runBoot(stored, sheets)
      expect(root().dataset['theme']).toBe(DEFAULT_THEME)
      expect(themeLinks()).toHaveLength(1)
      expect(themeLinks()[0]?.getAttribute('href')).toBe(sheets['adea-dark'])
      themeLinks()[0]?.remove()
    }
  })

  test('paints the stored workspace theme before the app mounts', () => {
    runBoot({ appearance: 'dark', darkThemeId: 'nord' })
    expect(root().dataset['theme']).toBe('nord')
    expect(root().dataset['appearance']).toBe('dark')
    expect(root().classList.contains('dark')).toBe(true)
  })

  test('is dark with the default theme on a first launch, whatever the system prefers', () => {
    // Nothing stored: the shared script resolves `system`, which Cortana never offers.
    runBoot()
    expect(root().dataset['theme']).toBe(DEFAULT_THEME)
    expect(root().dataset['appearance']).toBe('dark')
    expect(root().classList.contains('dark')).toBe(true)
    expect(root().style.colorScheme).toBe('dark')
  })

  test('falls back to the default theme for a stored id the catalogue lacks', () => {
    runBoot({ appearance: 'dark', darkThemeId: 'retired-theme' })
    expect(root().dataset['theme']).toBe(DEFAULT_THEME)
  })

  test('forces dark over a stored light preference', () => {
    runBoot({ appearance: 'light', lightThemeId: 'adea-light' })
    expect(root().dataset['appearance']).toBe('dark')
    expect(root().dataset['theme']).toBe(DEFAULT_THEME)
  })
})
