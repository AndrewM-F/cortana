// Keep the Node CLI stable while the host implementation lives outside client packages.
import { runOrchCommand } from '../../tools/host/orch-command.mjs'

process.exit(runOrchCommand(process.argv.slice(2)))
