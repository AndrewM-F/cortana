import { createRendererProfile } from '@adea-ai/app-framework/renderer-profile'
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
  sourceUrl: 'https://gitlab.com/adea-ai/ade/cortana',
  version: webPackage.version,
  // Bundled Chromium (CEF) on Windows, so the window does not depend on the machine's WebView2
  // Runtime; the system webview on macOS and Linux.
  renderer: { mac: 'native', win: 'cef', linux: 'native' },
  initialPort: null,
  urlSchemes: [],
  // Uninstalling Cortana on Windows removes its data with the app (the CEF profile, staged updates,
  // the saved loopback port) under %LOCALAPPDATA%\ai.cortana.desktop.electrobun, both from
  // Settings > Apps and quietly. See packaging/windows/README.md.
  uninstall: { deleteUserData: true },
} as const

/**
 * Cortana's packaged release identity, checked against the bundled release-config.json. Its
 * slug is the release feed's app name, which differs from the shell's `appConfig.slug`.
 */
export const PACKAGED_IDENTITY = {
  slug: 'cortana',
  identifier: appConfig.identifier,
  name: appConfig.name,
} as const

/** Where Cortana's signed desktop releases are published. */
export const RELEASE_REPOSITORY = 'adea-ai/cortana'

/**
 * Where the framework's update helper ships, relative to `Resources/app`;
 * electrobun.config.ts copies it there and the updater runs it.
 */
export const UPDATE_HELPER = 'update-helper.js'

/** The renderer this platform's packaged build bundles; windows and the updater must use it. */
export const appRenderer = (platform: string = process.platform) =>
  createRendererProfile(appConfig.renderer).rendererFor(platform)
