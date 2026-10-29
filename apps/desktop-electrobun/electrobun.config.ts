import { createRendererProfile } from '@adea-ai/app-framework/renderer-profile'
import { appConfig } from './src/app-config'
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
    // scripts/stage.ts fills build/client (the apps/web build) and
    // build/sidecars (the cortana-desktop-bridge binary) before packaging.
    copy: { 'build/client': 'client', 'build/sidecars': 'sidecars' },
    ...profile.build,
    mac: { ...profile.build.mac, createDmg: false },
  },
}
