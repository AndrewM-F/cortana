// Create an opt-in Vite config next to the app's normal config. Never overwrite one.
import { writeFile } from 'node:fs/promises'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const appRoot = process.argv[2]
if (!appRoot) throw new Error('Usage: node make-fixture-config.mjs <app-checkout>')
const plugin = fileURLToPath(new URL('./graph-fixture-plugin.mjs', import.meta.url))
const knowledgePlugin = fileURLToPath(new URL('./knowledge-fixture-plugin.mjs', import.meta.url))
const settingsPlugin = fileURLToPath(new URL('./settings-fixture-plugin.mjs', import.meta.url))
const target = resolve(appRoot, 'apps/web/.b1-fixture.config.ts')
const source = `import base from './vite.config.ts'
import { graphFixturePlugin } from ${JSON.stringify(plugin)}
import { knowledgeFixturePlugin } from ${JSON.stringify(knowledgePlugin)}
import { settingsFixturePlugin } from ${JSON.stringify(settingsPlugin)}
export default { ...base, plugins: [graphFixturePlugin(), knowledgeFixturePlugin(), settingsFixturePlugin(), ...base.plugins] }
`
await writeFile(target, source, { flag: 'wx' })
console.log(target)
