import { mkdir, readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { assertPortableAppName } from '@adea-ai/app-framework/installer-layout'
import { parseReleaseConfig } from '@adea-ai/app-framework/release-config'
import { stagePlatformArtifacts } from '@adea-ai/app-framework/release-staging'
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
  config.appName !== appConfig.name
)
  throw new Error('Release and application names do not match')
assertPortableAppName(appConfig.name)
const bundle = appConfig.name.replaceAll(' ', '')
const names: Record<string, [string, string]> = {
  'macos-arm64': [`macos-arm64-${bundle}.dmg`, `stable-macos-arm64-${bundle}.app.tar.zst`],
  'windows-x64': [`win-x64-${bundle}-Setup.zip`, `stable-win-x64-${bundle}.tar.zst`],
  'linux-x64': [`linux-x64-${bundle}-Setup.tar.gz`, `stable-linux-x64-${bundle}.tar.zst`],
}
const source = names[platform],
  assets = parseReleaseConfig(config).requirements(tag).platforms[platform]
if (!source || !assets || assets.length !== 2) throw new Error('Unsupported release platform')
await mkdir(directory, { recursive: true })
const staged = await stagePlatformArtifacts({
  config,
  tag,
  platform,
  directory,
  sources: {
    [assets[0]!]: join('artifacts', source[0]),
    [assets[1]!]: join('artifacts', source[1]),
  },
})
console.log(JSON.stringify(staged))
