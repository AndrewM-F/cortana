// Create an opt-in Vite config next to the app's normal config. Never overwrite one.
import { runHostCli } from '../../../../tools/host/operation-effect.mjs'
import { writeDesignFixtureConfig } from '../../../../tools/host/design-fixture-config.mjs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const [appRoot, mode] = process.argv.slice(2)
if (!appRoot || (mode && mode !== '--guided'))
  throw new Error('Usage: node make-fixture-config.mjs <app-checkout> [--guided]')
const plugin = fileURLToPath(new URL('./graph-fixture-plugin.mjs', import.meta.url))
const knowledgePlugin = fileURLToPath(new URL('./knowledge-fixture-plugin.mjs', import.meta.url))
const settingsPlugin = fileURLToPath(new URL('./settings-fixture-plugin.mjs', import.meta.url))
const guidedPlugin = fileURLToPath(new URL('./local-model-fixture-plugin.mjs', import.meta.url))
const target = resolve(
  appRoot,
  mode ? 'apps/web/.b1-guided.config.ts' : 'apps/web/.b1-fixture.config.ts'
)
const source = mode
  ? `import base from './vite.config.ts'
import { localModelFixturePlugin } from ${JSON.stringify(guidedPlugin)}
export default { ...base, plugins: [localModelFixturePlugin(), ...base.plugins] }
`
  : `import base from './vite.config.ts'
import { graphFixturePlugin } from ${JSON.stringify(plugin)}
import { knowledgeFixturePlugin } from ${JSON.stringify(knowledgePlugin)}
import { settingsFixturePlugin } from ${JSON.stringify(settingsPlugin)}
export default { ...base, plugins: [graphFixturePlugin(), knowledgeFixturePlugin(), settingsFixturePlugin(), ...base.plugins] }
`
const written = await runHostCli((signal) => writeDesignFixtureConfig(target, source, signal))
if (written) console.log(written)
