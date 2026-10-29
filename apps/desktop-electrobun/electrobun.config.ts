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
    },
    ...profile.build,
    mac: { ...profile.build.mac, createDmg: false },
  },
}
