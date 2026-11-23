import { fileURLToPath } from 'node:url'

export function localModelFixturePlugin() {
  const fixture =
    '(globalThis as typeof globalThis & { b1SettingsFixture?: string }).b1SettingsFixture'
  const guided = `(isDemoMode && ${fixture}?.startsWith('embedding-guided-'))`
  const modelFixture = fileURLToPath(new URL('./local-model-fixture.mjs', import.meta.url))
  return {
    name: 'b1-live-local-model-fixture',
    apply: 'serve',
    enforce: 'pre',
    transform(code, id) {
      const path = id.split('?')[0]
      if (path.endsWith('/apps/web/src/components/SettingsView.tsx')) {
        const marker = '{isDesktopApp && (\n              <LocalModelSetup'
        const activate = 'onActivated={async () => {'
        if (code.split(marker).length !== 2 || code.split(activate).length !== 2)
          throw new Error('Guided settings fixture boundary changed')
        return {
          code: code
            .replace('  isDesktopApp,', '  isDesktopApp,\n  isDemoMode,')
            .replace(marker, `{(isDesktopApp || ${guided}) && (\n              <LocalModelSetup`)
            .replace(activate, `${activate}\n                  if (${guided}) return`),
          map: null,
        }
      }
      if (path.endsWith('/apps/web/src/components/settings/LocalModelSetup.tsx')) {
        const marker = "} from '../../api/api'"
        const cancelMarker = "import { cancelDesktopInstaller } from '../../api/settingsApi'"
        if (code.split(marker).length !== 2 || code.split(cancelMarker).length !== 2)
          throw new Error('Model setup fixture boundary changed')
        const replacements = {
          invokeDesktop: 'nativeDesktop',
          invokeDesktopInstallerJob: 'nativeInstaller',
          getDesktopInstaller: 'nativeInstallerStatus',
          openDesktopUrl: 'nativeOpenUrl',
        }
        const wrapped = Object.entries(replacements).reduce(
          (source, [method, native]) => source.replace(`  ${method},`, `  ${method} as ${native},`),
          code
        )
        return {
          code: wrapped.replace(marker, `  isDemoMode,\n${marker}`).replace(
            cancelMarker,
            `
import { cancelDesktopInstaller as nativeCancel } from '../../api/settingsApi'
import { createLocalModelFixture } from ${JSON.stringify(modelFixture)}
const modelFixture = ${guided} ? createLocalModelFixture(${fixture}) : null
const invokeDesktop = modelFixture ?? nativeDesktop
const invokeDesktopInstallerJob = modelFixture ?? nativeInstaller
const getDesktopInstaller = modelFixture ? () => modelFixture('desktop_installer_status') : nativeInstallerStatus
const cancelDesktopInstaller = modelFixture ? () => modelFixture('desktop_installer_cancel') : nativeCancel
const openDesktopUrl = modelFixture ? () => Promise.resolve() : nativeOpenUrl
`
          ),
          map: null,
        }
      }
      return null
    },
  }
}
