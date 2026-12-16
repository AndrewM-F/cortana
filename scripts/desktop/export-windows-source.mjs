#!/usr/bin/env node
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { exportWindowsSource, parseArguments } from '../../tools/host/export-windows-source.mjs'
import { runHostCli } from '../../tools/host/operation-effect.mjs'
export {
  exportWindowsSource,
  parseArguments,
  runGit,
} from '../../tools/host/export-windows-source.mjs'

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    if (process.platform !== 'linux') throw new Error('Windows source export must run in Linux CI.')
    await runHostCli(async (signal) => {
      const receipt = await exportWindowsSource({
        ...parseArguments(process.argv.slice(2)),
        signal,
      })
      console.log(JSON.stringify(receipt))
    })
  } catch (error) {
    console.error(error instanceof Error ? error.message : 'Windows source export failed.')
    process.exitCode = 1
  }
}
