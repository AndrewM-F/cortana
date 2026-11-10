import { detectShortcutPlatform, shortcutModifierKey } from '@adea-ai/app-framework/app-utilities'

/**
 * Replace `MOD` with the modifier users press on this platform: ⌘ on Apple platforms, Ctrl
 * elsewhere. The keyboard handlers accept both Meta and Control so the same application works
 * in a browser and in the desktop shell; only the visible label differs.
 */
export function shortcutLabel(keys: string): string {
  return keys.replace(/\bMOD\b/g, shortcutModifierKey(detectShortcutPlatform()))
}
