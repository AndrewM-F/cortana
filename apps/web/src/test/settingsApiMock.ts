import { desktopInfo } from './fixtures'
import type { DesktopSettings, DesktopSettingsUpdate, SourceSettings } from '../types'

/** What the settings tests read back after the view saves. */
export type SettingsMockState = {
  settings: DesktopSettings
  savedUpdates: DesktopSettingsUpdate[]
  saved: DesktopSettings | null
}

/** Desktop settings with exactly one source. */
export function settingsWith(base: DesktopSettings, source: SourceSettings): DesktopSettings {
  return { ...base, sources: [source] }
}

/**
 * The desktop API the Settings view needs, for `mock.module('./api', ...)`: settings and
 * info come from `state`, saves are recorded there, and everything else the view probes
 * is inert or unavailable. Tests add their own discovery call next to it.
 */
export function settingsApiMock(state: SettingsMockState) {
  return {
    isDesktopApp: true,
    getDesktopSettings: () => Promise.resolve(state.settings),
    getDesktopInfo: () => Promise.resolve(desktopInfo),
    getDesktopSchedule: () =>
      Promise.resolve({ sync_interval_seconds: 900, backup_interval_seconds: 86400 }),
    saveDesktopSchedule: (schedule: {
      sync_interval_seconds: number
      backup_interval_seconds: number
    }) => Promise.resolve(schedule),
    getDesktopUpdate: () => Promise.reject(new Error('Updates unavailable')),
    getDesktopServices: () => Promise.resolve({ platform: 'macos', supported: true, services: [] }),
    getRuntimeAudit: () => Promise.resolve([]),
    getDesktopAudit: () => Promise.resolve([]),
    planDesktopInitialSync: () => Promise.reject(new Error('initial sync unavailable')),
    startDesktopInitialSync: () => Promise.reject(new Error('initial sync unavailable')),
    startDesktopSourceValidation: () => Promise.reject(new Error('validation unavailable')),
    getDesktopSourceValidation: () => Promise.reject(new Error('job missing')),
    cancelDesktopSourceValidation: () => Promise.reject(new Error('job missing')),
    saveDesktopSettings: (update: DesktopSettingsUpdate) => {
      state.savedUpdates.push(update)
      const saved: DesktopSettings = {
        ...state.settings,
        workspaces: update.workspaces,
        sources: update.sources,
        auth_principals: update.auth_principals,
        embedding: update.embedding,
        query: update.query,
        memory: update.memory,
        ingestion: update.ingestion,
        runtime: update.runtime,
      }
      state.settings = saved
      state.saved = saved
      return Promise.resolve(saved)
    },
  }
}
