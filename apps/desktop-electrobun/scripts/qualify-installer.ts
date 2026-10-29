import { readFile } from 'node:fs/promises'
import { qualifyInstallerCommand } from '@adea-ai/app-framework/installer-qualification-command'
import type { InstallerPlatform } from '@adea-ai/app-framework/installer-layout'
import { appConfig } from '../src/app-config'

const [platform, directory, ...extra] = process.argv.slice(2)
const tag = process.env.RELEASE_TAG
if (!platform || !directory || extra.length || !tag)
  throw new Error('Expected platform, staging directory and RELEASE_TAG')
const config: unknown = JSON.parse(await readFile('release-config.json', 'utf8'))
if (
  typeof config !== 'object' ||
  config === null ||
  !('appName' in config) ||
  config.appName !== appConfig.name ||
  !('appId' in config) ||
  config.appId !== appConfig.identifier
)
  throw new Error('Release and application identities do not match')
const expectedRenderer = process.env.ADEA_APP_RENDERER
if (expectedRenderer && expectedRenderer !== appConfig.renderer)
  throw new Error('Release workflow renderer does not match the application renderer')
await qualifyInstallerCommand({
  env: process.env,
  config,
  tag,
  platform: platform as InstallerPlatform,
  renderer: appConfig.renderer,
  directory,
})
console.log('Installer qualification receipt staged')
