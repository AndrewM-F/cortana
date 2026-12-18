#!/usr/bin/env bun
import { findCargoExecutable } from '../../tools/host/cargo-artifact.ts'
import { runHostCli } from '../../tools/host/operation-effect.ts'

try {
  const executable = await runHostCli((signal) =>
    findCargoExecutable(() => Bun.stdin.text(), signal)
  )
  if (executable) console.log(executable)
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error))
  process.exitCode = 1
}
