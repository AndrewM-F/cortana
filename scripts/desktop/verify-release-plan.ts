#!/usr/bin/env node
import { verifyReleasePlan } from '../../tools/host/verify-release-plan.ts'
import { runHostCli } from '../../tools/host/operation-effect.ts'

const [plan, tag, platform, ...extra] = process.argv.slice(2)
if (!plan || !tag || !platform || extra.length)
  throw new Error('usage: verify-release-plan.ts <plan> <tag> <platform>')
try {
  await runHostCli((signal) => verifyReleasePlan(plan, tag, platform, signal))
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error))
  process.exitCode = 1
}
