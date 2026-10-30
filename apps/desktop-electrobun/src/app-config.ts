import webPackage from '../../web/package.json' with { type: 'json' }

/**
 * Cortana's Electrobun shell identity. The identifier scopes the shell's app
 * data (webview storage, the saved loopback port); the Cortana configuration
 * (~/.config/cortana) and secure-storage entries belong to the user's Cortana
 * install rather than to the shell. The version follows the web client, which
 * Release Please bumps with the product.
 */
export const appConfig = {
  slug: 'cortana-desktop-electrobun',
  name: 'Cortana',
  identifier: 'ai.cortana.desktop.electrobun',
  sourceUrl: 'https://github.com/adea-ai/cortana',
  version: webPackage.version,
  renderer: 'native',
  initialPort: null,
  urlSchemes: [],
} as const

/** Where Cortana's signed desktop releases are published. */
export const RELEASE_REPOSITORY = 'adea-ai/cortana'

/**
 * Where the framework's update helper ships, relative to `Resources/app`;
 * electrobun.config.ts copies it there and the updater runs it.
 */
export const UPDATE_HELPER = 'update-helper.js'
