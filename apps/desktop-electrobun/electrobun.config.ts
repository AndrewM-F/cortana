import { signsMacosBuild } from '@adea-ai/app-framework/desktop-build'
import { developerAppIdentity, isDeveloperApp } from '@adea-ai/app-framework/developer-app'
import { createRendererProfile } from '@adea-ai/app-framework/renderer-profile'
import { UPDATE_HELPER, appConfig } from './src/app-config'
import { applicationVersion } from './scripts/app-version'

const profile = createRendererProfile(appConfig.renderer)
// The developer app (`bun run desktop:developer-app`, see developer-app.json) is its own app:
// Cortana (Dev), with its own identifier, beside an installed Cortana. The framework build hook
// (scripts/secure-build.ts) names its macOS bundle "Cortana (Dev).app".
const developer = isDeveloperApp() ? developerAppIdentity(appConfig) : undefined
export default {
  app: {
    name: developer?.name ?? appConfig.name,
    identifier: developer?.identifier ?? appConfig.identifier,
    version: applicationVersion(),
    urlSchemes: process.platform === 'darwin' ? [...appConfig.urlSchemes] : [],
  },
  scripts: { postBuild: 'scripts/secure-build.ts' },
  build: {
    ...(developer ? { buildFolder: developer.buildFolder } : {}),
    mainProcess: 'bun',
    bun: { entrypoint: 'src/bun/index.ts' },
    views: {},
    // scripts/stage.ts fills build/client (the apps/web build), build/sidecars
    // (cortana-desktop-bridge and the cortana runtime),
    // build/cortana-connectors (the connector workspace) and
    // build/update-helper.js (the framework's post-exit update helper) and
    // build/CHANGELOG.md (recent release notes for the updater) and
    // build/voice-helpers (the pinned Voice helpers) before packaging.
    copy: {
      'build/update-helper.js': UPDATE_HELPER,
      'build/CHANGELOG.md': 'CHANGELOG.md',
      'build/client': 'client',
      'build/sidecars': 'sidecars',
      'build/cortana-connectors': 'cortana-connectors',
      'build/native-runtimes': 'native-runtimes',
      'build/voice-helpers': 'voice-helpers',
      // The packaged updater's startup checks read the bundled release trust.
      'release-config.json': 'release-config.json',
    },
    ...profile.build,
    // Electrobun signs the finalized stable payload only when an identity is configured; the
    // release build supplies an ad-hoc one when no Developer ID is (runElectrobunBuild).
    mac: { ...profile.build.mac, codesign: signsMacosBuild(process.env), createDmg: false },
  },
}
