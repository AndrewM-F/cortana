import webPackage from '../../web/package.json' with { type: 'json' }

/**
 * Cortana's Electrobun shell identity. The identifier differs from the Tauri
 * shell's `ai.cortana.desktop` so the two shells keep separate app data
 * (webview storage, the saved loopback port) while both run during the
 * transition. Both still read the same Cortana configuration
 * (~/.config/cortana) and secure-storage entries, which belong to the user's
 * Cortana install rather than to a shell. The version follows the web client,
 * which Release Please bumps with the product.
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

/**
 * Where the framework's update helper ships, relative to `Resources/app`;
 * electrobun.config.ts copies it there and the updater runs it.
 */
export const UPDATE_HELPER = 'update-helper.js'
