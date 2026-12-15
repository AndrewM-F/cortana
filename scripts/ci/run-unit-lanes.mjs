#!/usr/bin/env node
import { runHostCli } from '../../tools/host/operation-effect.mjs'
import { runUnitLanes } from '../../tools/host/run-unit-lanes.mjs'
try {
  const code = await runHostCli((signal) => runUnitLanes({ filter: process.argv[2], signal }))
  if (code !== undefined) process.exitCode = code
} catch (error) {
  console.error(error instanceof Error ? error.message : 'Unit lane runner failed.')
  process.exitCode = 1
}
