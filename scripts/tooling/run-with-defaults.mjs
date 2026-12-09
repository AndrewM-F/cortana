#!/usr/bin/env bun
// Portable environment defaults for package scripts, with the child's exit status.
import { runWithDefaults } from '../../tools/host/run-with-defaults.mjs'

process.exit(runWithDefaults(process.argv.slice(2)))
