#!/usr/bin/env node
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { runHostCli } from '../../tools/host/operation-effect.mjs'
import { runWindowsCi } from '../../tools/host/windows-ci.mjs'
export {
  WINDOWS_CI_ARTIFACT_NAMES,
  runWindowsCi,
  runWindowsCommand,
} from '../../tools/host/windows-ci.mjs'

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    await runHostCli((signal) => runWindowsCi({ signal }))
  } catch (error) {
    console.error(error instanceof Error ? error.message : 'Windows CI qualification failed.')
    process.exitCode = 1
  }
}
