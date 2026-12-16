// Keep the Node CLI stable while the host implementation lives outside client packages.
import { runHostCli } from '../../tools/host/operation-effect.mjs'
import { runOrchCommand } from '../../tools/host/orch-command.mjs'

const code = await runHostCli((signal) => runOrchCommand(process.argv.slice(2), { signal }))
if (code !== undefined) process.exitCode = code
