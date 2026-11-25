#!/usr/bin/env node

// `bun run lint`: the web UI contract, the privacy guard, Oxlint and Knip. Oxlint's shared UI
// rules read the generated Tailwind sources, so generation runs before Oxlint; the contract, the
// privacy guard and Knip read neither and run beside that chain. Each step's output is buffered
// and printed in a fixed order, every step runs even when another fails, and the exit code is the
// first failure's.
import { spawn } from 'node:child_process'
import { delimiter, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('..', import.meta.url))
const env = {
  ...process.env,
  PATH: `${resolve(root, 'node_modules/.bin')}${delimiter}${process.env.PATH ?? ''}`,
}

function run(command, args) {
  const startedAt = performance.now()
  return new Promise((resolveStep) => {
    const child = spawn(command, args, {
      cwd: root,
      env,
      stdio: ['ignore', 'pipe', 'pipe'],
      shell: process.platform === 'win32',
    })
    let output = ''
    child.stdout.on('data', (chunk) => (output += chunk))
    child.stderr.on('data', (chunk) => (output += chunk))
    const finish = (code, error) =>
      resolveStep({
        label: [command, ...args].join(' '),
        code,
        output: error ? `${output}${error.message}\n` : output,
        seconds: (performance.now() - startedAt) / 1000,
      })
    child.on('error', (error) => finish(1, error))
    child.on('close', (code, signal) => finish(code ?? (signal ? 1 : 0)))
  })
}

async function chain(...steps) {
  const results = []
  for (const [command, args] of steps) {
    const result = await run(command, args)
    results.push(result)
    if (result.code !== 0) break
  }
  return results
}

const results = (
  await Promise.all([
    chain(
      ['bun', ['apps/web/tooling/generate-ui-tailwind-sources.ts']],
      ['oxlint', ['--deny-warnings']]
    ),
    chain(['bun', ['scripts/check-web-ui-contract.mjs']]),
    chain(['bun', ['scripts/check-privacy.mjs']]),
    chain(['knip', []]),
  ])
).flat()

for (const result of results) {
  console.log(`$ ${result.label} (${result.seconds.toFixed(2)}s)`)
  if (result.output)
    process.stdout.write(result.output.endsWith('\n') ? result.output : `${result.output}\n`)
}
const failed = results.find((result) => result.code !== 0)
if (failed) {
  console.error(
    `lint failed: ${results
      .filter((result) => result.code !== 0)
      .map((result) => result.label)
      .join(', ')}`
  )
  process.exit(failed.code || 1)
}
