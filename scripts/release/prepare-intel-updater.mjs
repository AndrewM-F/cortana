import assert from 'node:assert/strict'
import { join } from 'node:path'

const [, , framework, resources] = process.argv
const app = join(resources, 'app')
const entry = join(app, 'bun/index.js')
assert.equal((await Bun.file(join(resources, 'version.json')).json()).version, '0.96.4')
const candidate = join(framework, 'intel-candidate.ts')
await Bun.write(
  candidate,
  `
export { createDesktopUpdater } from './src/updates/desktop-updater'
export { acquirePackagedLaunchAdmission } from './src/updates/launch/packaged-launch-admission'
export { preparePackagedUpdateStartup, recoverPackagedUpdateLaunchGate } from './src/updates/launch/packaged-update-startup'
`
)
for (const [source, output] of [
  [candidate, 'bun/intel-candidate.js'],
  [join(framework, 'src/cli/update-helper-cli.ts'), 'update-helper.js'],
]) {
  const build = await Bun.build({ entrypoints: [source], target: 'bun' })
  assert.equal(build.success, true)
  assert.equal(build.outputs.length, 1)
  await Bun.write(join(app, output), build.outputs[0])
}

// Retain Cortana's actual window, bridge, release trust, quit path and platform launcher.
let worker = await Bun.file(entry).text()
function replaceOnce(anchor, replacement) {
  assert.equal(worker.split(anchor).length, 2, anchor)
  worker = worker.replace(anchor, () => replacement)
}
for (const name of [
  'recoverPackagedUpdateLaunchGate',
  'acquirePackagedLaunchAdmission',
  'preparePackagedUpdateStartup',
  'createDesktopUpdater',
]) {
  replaceOnce(`await ${name}({`, `await candidate.${name}({`)
}
replaceOnce(
  'registerUpdateServices({ services, updater, authorize });',
  'acceptanceUpdater = updater; registerUpdateServices({ services, updater, authorize });'
)
// Allow the signed download and extraction to complete before the predecessor watchdog.
replaceOnce(
  '}, 60000);\n  console.log(`${SMOKE_STAGE_PREFIX}host`);',
  '}, 420000);\n  console.log(`${SMOKE_STAGE_PREFIX}host`);'
)
replaceOnce(
  'const resultFile = Bun.env[SMOKE_RESULT_FILE_ENV];',
  `
  if (!passed || version !== "0.96.4" || process.arch !== "x64" || process.platform !== "darwin")
    throw Error("Unexpected starting app")
  await acceptanceUpdater.saveChannel("stable")
  const offer = await acceptanceUpdater.check()
  if (offer.phase !== "available" || offer.available_version !== "0.96.5")
    throw Error("Unexpected update offer: " + JSON.stringify(offer))
  const receipt = { from: version, to: offer.available_version, channel: "stable" }
  console.log(JSON.stringify(receipt))
  await Bun.write(process.env.CORTANA_UPGRADE_RECEIPT, JSON.stringify(receipt))
  await acceptanceUpdater.install({ approved: true, expectedVersion: receipt.to, restart: true })
  // Only the unmodified, automatically launched successor can write the smoke result.
  await new Promise(() => {})
  const resultFile = Bun.env[SMOKE_RESULT_FILE_ENV];
`
)
await Bun.write(
  entry,
  `import * as candidate from './intel-candidate.js'; let acceptanceUpdater;\n${worker}`
)
