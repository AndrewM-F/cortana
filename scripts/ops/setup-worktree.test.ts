import { test } from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { delimiter, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const source = fileURLToPath(new URL('./setup-worktree.sh', import.meta.url))

test(
  'setup leaves target outputs isolated and preserves existing symlinks',
  { skip: process.platform === 'win32' },
  () => {
    const root = mkdtempSync(join(tmpdir(), 'cortana-worktrees-'))
    try {
      const bin = join(root, 'bin')
      mkdirSync(bin)
      for (const name of ['bun', 'uv', 'cargo']) {
        const path = join(bin, name)
        writeFileSync(path, '#!/bin/sh\nprintf "%s\\n" invoked >> "$CORTANA_TEST_CALLS"\n')
        chmodSync(path, 0o755)
      }
      const calls = join(root, 'calls')
      const env = {
        ...process.env,
        PATH: `${bin}${delimiter}${process.env.PATH}`,
        CORTANA_BUILD_CACHE: join(root, 'shared'),
        CORTANA_TEST_CALLS: calls,
      }
      delete env.CARGO_TARGET_DIR
      const makeCheckout = (name) => {
        const checkout = join(root, name)
        mkdirSync(join(checkout, 'scripts', 'ops'), { recursive: true })
        copyFileSync(source, join(checkout, 'scripts', 'ops', 'setup-worktree.sh'))
        return checkout
      }
      const one = makeCheckout('one')
      const two = makeCheckout('two')
      for (const checkout of [one, two]) {
        execFileSync('bash', [join(checkout, 'scripts', 'ops', 'setup-worktree.sh')], { env })
        mkdirSync(join(checkout, 'target'), { recursive: true })
      }
      writeFileSync(join(one, 'target', 'binary'), 'one')
      writeFileSync(join(two, 'target', 'binary'), 'two')
      assert.equal(readFileSync(join(one, 'target', 'binary'), 'utf8'), 'one')
      assert.equal(readFileSync(join(two, 'target', 'binary'), 'utf8'), 'two')
      assert.equal(existsSync(join(root, 'shared')), false)

      for (const relativeTarget of ['target', 'apps/desktop/core/target']) {
        const checkout = makeCheckout(
          relativeTarget === 'target' ? 'linked-root' : 'linked-desktop'
        )
        const link = join(checkout, relativeTarget)
        const destination = join(root, 'old-shared')
        mkdirSync(destination, { recursive: true })
        mkdirSync(resolve(link, '..'), { recursive: true })
        writeFileSync(join(destination, 'sentinel'), 'keep')
        symlinkSync(destination, link)
        const before = readFileSync(calls, 'utf8')
        const result = spawnSync('bash', [join(checkout, 'scripts', 'ops', 'setup-worktree.sh')], {
          env,
          encoding: 'utf8',
        })
        assert.notEqual(result.status, 0)
        assert.match(result.stderr, /is a symlink/)
        assert.equal(readFileSync(calls, 'utf8'), before)
        assert.equal(readFileSync(join(link, 'sentinel'), 'utf8'), 'keep')
      }
    } finally {
      rmSync(root, { recursive: true, force: true })
    }
  }
)
