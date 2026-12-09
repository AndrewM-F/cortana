import { dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vite-plus'
import { expectedId } from '@adea-ai/app-framework/toolchain-identity'

const root = dirname(fileURLToPath(import.meta.url))
const toolchain = expectedId(root)
// A Node launcher sets the task environment without POSIX-only shell syntax.
const prefix = `node scripts/tooling/orch-command.mjs ${toolchain} `
const preflight = ['orch:toolchain']
const input = [
  { auto: true },
  'package.json',
  'bun.lock',
  'bunfig.toml',
  'tsconfig*.json',
  'vite.config.ts',
  'scripts/**',
  'tools/host/**',
  'apps/web/**',
  'apps/desktop-electrobun/**',
  '.oxlintrc.json',
  '.oxfmtrc.json',
  '!apps/web/dist/**',
  '!apps/web/node_modules/**',
  '!apps/web/coverage/**',
  '!apps/web/*.tsbuildinfo',
  '!apps/desktop-electrobun/build/**',
  '!apps/desktop-electrobun/node_modules/**',
  '!node_modules',
  '!node_modules/.vite-temp',
  '!node_modules/.vite-temp/**',
]
// Native Python/Rust and desktop checks keep their existing commands and caches.
// The web bundler and its contract/budget checks stay in the package script.
export default defineConfig({
  run: {
    tasks: {
      'orch:toolchain': {
        command: `node node_modules/@adea-ai/app-framework/dist/cli/toolchain-identity-cli.js --expect ${toolchain}`,
        cache: false,
      },
      'orch:build': {
        command: `${prefix}run --cwd apps/web build`,
        dependsOn: preflight,
        cache: { input, output: ['apps/web/dist/**'], env: ['NODE_ENV', 'VITE_*'] },
      },
      'orch:typecheck': {
        command: `${prefix}check -p tsconfig.tooling.json && ${prefix}run --cwd apps/web typecheck && ${prefix}run --cwd apps/desktop-electrobun typecheck`,
        dependsOn: preflight,
        cache: { input },
      },
      'orch:dev': {
        command: 'bun run --cwd apps/web dev',
        dependsOn: preflight,
        cache: false,
      },
    },
  },
})
