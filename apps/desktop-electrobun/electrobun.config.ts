import { signsMacosBuild } from '@adea-ai/app-framework/desktop-build'
import { createRendererProfile } from '@adea-ai/app-framework/renderer-profile'
import { UPDATE_HELPER, appConfig } from './src/app-config'
import { applicationVersion } from './scripts/app-version'

const profile = createRendererProfile(appConfig.renderer)
export default {
  app: {
    name: appConfig.name,
    identifier: appConfig.identifier,
    version: applicationVersion(),
    urlSchemes: process.platform === 'darwin' ? [...appConfig.urlSchemes] : [],
  },
  scripts: { postBuild: 'scripts/secure-build.ts' },
  build: {
    mainProcess: 'bun',
    bun: { entrypoint: 'src/bun/index.ts' },
    views: {},
    // scripts/stage.ts fills build/client (the apps/web build), build/sidecars
    // (cortana-desktop-bridge and the cortana runtime),
    // build/cortana-connectors (the connector workspace) and
    // build/update-helper.js (the framework's post-exit update helper) before
    // packaging.
    copy: {
      'build/update-helper.js': UPDATE_HELPER,
      'build/client': 'client',
      'build/sidecars': 'sidecars',
      'build/cortana-connectors': 'cortana-connectors',
      // The packaged updater's startup checks read the bundled release trust.
      'release-config.json': 'release-config.json',
    },
    ...profile.build,
    // Electrobun signs the finalized stable payload only when an identity is configured; the
    // release build supplies an ad-hoc one when no Developer ID is (runElectrobunBuild).
    mac: { ...profile.build.mac, codesign: signsMacosBuild(process.env), createDmg: false },
  },
}
