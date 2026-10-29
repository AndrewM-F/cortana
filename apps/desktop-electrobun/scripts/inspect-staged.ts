import { readFile, readdir } from 'node:fs/promises'
import { join } from 'node:path'
import { verifyInstallerPayload } from '@adea-ai/app-framework/installer-identity'
import { parseReleaseConfig } from '@adea-ai/app-framework/release-config'
import { appConfig } from '../src/app-config'

const [platform, directory, ...extra] = process.argv.slice(2)
const tag = process.env.RELEASE_TAG
if (
  !platform ||
  !directory ||
  extra.length ||
  !tag ||
  !['macos-arm64', 'windows-x64', 'linux-x64'].includes(platform)
)
  throw new Error('Expected platform, staging directory and RELEASE_TAG')
const config: unknown = JSON.parse(await readFile('release-config.json', 'utf8'))
const assets = parseReleaseConfig(config).requirements(tag).platforms[platform]
if (!assets || assets.length !== 2) throw new Error('Expected one installer and archive')
const entries = await readdir(directory, { withFileTypes: true })
if (
  entries.length !== assets.length ||
  entries.some((entry) => !entry.isFile() || !assets.includes(entry.name))
)
  throw new Error('Staged platform directory contains unexpected files')
const result = await verifyInstallerPayload({
  platform: platform as 'macos-arm64' | 'windows-x64' | 'linux-x64',
  appName: appConfig.name,
  installer: join(directory, assets[0]!),
  archive: join(directory, assets[1]!),
})
console.log(JSON.stringify(result))
