#!/usr/bin/env node
import { runHostCli } from '../../tools/host/operation-effect.mjs'
import { runJsTests } from '../../tools/host/run-js-tests.mjs'
try {
  const code = await runHostCli((signal) => runJsTests({ signal }))
  if (code !== undefined) process.exitCode = code
} catch (error) {
  console.error(error instanceof Error ? error.message : 'JavaScript test runner failed.')
  process.exitCode = 1
}
