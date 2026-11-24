#!/usr/bin/env bun
// Portable replacement for POSIX `${VAR:-default}` in package scripts.
//
// POSIX shells expand `${VAR:-default}`; cmd.exe on Windows does not, and bun's
// own script shell does not either (it only accepts --shell bun|system), so a
// script written that way only runs on Linux/macOS. This wrapper applies the
// defaults itself and substitutes `{VAR}` placeholders in the command, which is
// inert in every shell:
//
//   bun scripts/run-with-defaults.mjs ADEA_TEST_TIMEOUT_MS=5000 -- \
//     bun test --timeout={ADEA_TEST_TIMEOUT_MS} tests
//
// Exit code is the child's, so CI semantics are unchanged.

const argv = process.argv.slice(2)
const sep = argv.indexOf('--')
if (sep === -1) {
  console.error('usage: run-with-defaults.mjs VAR=default [VAR=default ...] -- command [args...]')
  process.exit(2)
}

for (const spec of argv.slice(0, sep)) {
  const eq = spec.indexOf('=')
  if (eq === -1) {
    console.error(`expected VAR=default, got ${spec}`)
    process.exit(2)
  }
  const key = spec.slice(0, eq)
  const fallback = spec.slice(eq + 1)
  if (!process.env[key]) process.env[key] = fallback
}

const command = argv
  .slice(sep + 1)
  .map((arg) => arg.replace(/\{([A-Z_][A-Z0-9_]*)\}/g, (_, key) => process.env[key] ?? ''))

const child = Bun.spawnSync(command, {
  stdio: ['inherit', 'inherit', 'inherit'],
  env: process.env,
})

process.exit(child.exitCode ?? 1)
