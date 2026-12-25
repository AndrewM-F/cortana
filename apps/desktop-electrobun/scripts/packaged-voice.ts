import { spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { tarEnv } from '@adea-ai/app-framework/desktop-build'
import {
  verifyAppVoiceHelpers,
  verifyArchivedVoiceHelpers,
} from '@adea-ai/app-framework/voice-build'

/** The platforms whose builds can package Voice helpers. */
export type PackagedVoiceTarget =
  | 'macos-arm64'
  | 'macos-x64'
  | 'linux-x64'
  | 'linux-arm64'
  | 'windows-x64'

export type PackagedVoiceOptions = {
  appRoot: string
  archive: string
  appName: string
  target: PackagedVoiceTarget
}

/**
 * The release gate for the Voice helpers a built app archive packages. The framework reads the
 * macOS layout itself; Linux and Windows archives keep the app under `<App>/Resources`, so their
 * helpers are extracted here and go through the same framework check. A platform the lock pins no
 * helper for must package none. Returns how many entries were checked.
 */
export function runPackagedVoiceGate(options: PackagedVoiceOptions): number {
  if (options.target.startsWith('macos-')) return verifyArchivedVoiceHelpers(options)
  const { appRoot, archive, appName, target } = options
  const lock = JSON.parse(readFileSync(join(appRoot, 'voice-helpers.lock.json'), 'utf8')) as {
    helpers: Record<string, Record<string, unknown>>
  }
  const pinned = Object.values(lock.helpers).some((targets) => targets[target])
  const prefix = `${appName}/Resources/app/voice-helpers/`
  const scratch = mkdtempSync(join(tmpdir(), 'cortana-voice-archive-'))
  try {
    const unpacked = 'app.tar'
    writeFileSync(join(scratch, unpacked), Bun.zstdDecompressSync(readFileSync(archive)))
    const tar = (args: string[]) => {
      const result = spawnSync('tar', args, {
        cwd: scratch,
        encoding: 'utf8',
        env: tarEnv(process.env),
        maxBuffer: 512 * 1024 * 1024,
        timeout: 120_000,
      })
      if (result.error || result.status !== 0)
        throw new Error(`cannot read ${archive}: ${result.error?.message ?? result.stderr}`)
      return result.stdout
    }
    const members = tar(['-tf', unpacked])
      .split(/\r?\n/)
      .filter((entry) => entry.replace(/^\.\//, '').startsWith(prefix) && !entry.endsWith('/'))
    if (!pinned) {
      if (members.length) throw new Error(`${archive} has voice helpers not pinned for ${target}`)
      return 0
    }
    if (!members.length) throw new Error(`${archive} has no voice helpers (${prefix})`)
    tar(['-xf', unpacked, ...members])
    verifyAppVoiceHelpers({ appRoot, dir: join(scratch, prefix), target })
    return members.length
  } finally {
    rmSync(scratch, { recursive: true, force: true })
  }
}
