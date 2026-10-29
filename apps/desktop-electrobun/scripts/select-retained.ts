import { appendFile, readFile } from 'node:fs/promises'
import { selectRetainedReleaseBuild } from '@adea-ai/app-framework/retained-release-build'
import type { InstallerPlatform } from '@adea-ai/app-framework/installer-layout'
const [platform, ...extra] = process.argv.slice(2)
const tag = process.env.RELEASE_TAG,
  output = process.env.GITHUB_OUTPUT
if (!platform || extra.length || !tag || !output)
  throw new Error('Expected platform, RELEASE_TAG and GITHUB_OUTPUT')
const config: unknown = JSON.parse(await readFile('release-config.json', 'utf8'))
const result = await selectRetainedReleaseBuild({
  env: process.env,
  config,
  tag,
  platform: platform as InstallerPlatform,
})
await appendFile(
  output,
  result.reuse
    ? `reuse=true\nartifactId=${result.artifactId}\nrunId=${result.runId}\n`
    : 'reuse=false\n'
)
