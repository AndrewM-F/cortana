#!/usr/bin/env bun
// Portable environment defaults for package scripts, with the child's exit status.
import { runHostCli } from '../../tools/host/operation-effect.mjs'
import { runWithDefaults } from '../../tools/host/run-with-defaults.mjs'

const code = await runHostCli((signal) => runWithDefaults(process.argv.slice(2), { signal }))
if (code !== undefined) process.exitCode = code
