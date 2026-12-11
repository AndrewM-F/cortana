// Put the Hutch release that the pinned Electrobun pairs with into Electrobun's own verified
// cache before a hosted desktop build. `electrobun build` makes a single attempt at the artifact
// index and archive (and then at a global installer that is not pinned), so one dropped
// connection on a hosted runner fails the whole build. This uses Electrobun's resolver
// unchanged, including its index, size and SHA-256 checks, and only retries transient fetch
// failures. The build then finds the cached paired Hutch and makes no Hutch request at all.
import { createRequire } from 'node:module'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'

/** Waits between attempts: four attempts over about a minute. */
export const RETRY_DELAYS_MS = [5_000, 15_000, 45_000]

const transientCodes = new Set([
  'EAI_AGAIN',
  'ECONNABORTED',
  'ECONNREFUSED',
  'ECONNRESET',
  'EHOSTUNREACH',
  'ENETDOWN',
  'ENETUNREACH',
  'ENOTFOUND',
  'EPIPE',
  'ETIMEDOUT',
  'UND_ERR_SOCKET',
])

/** A failure another attempt can fix: a timeout, a dropped connection, HTTP 408, 429 or 5xx. */
export function transientDownloadFailure(error) {
  if (transientCodes.has(error?.code)) return true
  const message = String(error?.message ?? '')
  return message.endsWith(' timed out') || / returned HTTP (?:408|429|5\d\d)$/.test(message)
}

/** Wrap Electrobun's bounded HTTPS download so transient failures are retried. */
export function retryingDownload(
  download,
  { delays = RETRY_DELAYS_MS, wait = sleep, log = (line) => console.error(line) } = {}
) {
  return async (url, options = {}) => {
    for (let attempt = 0; ; attempt += 1) {
      try {
        return await download(url, options)
      } catch (error) {
        if (attempt >= delays.length || !transientDownloadFailure(error)) throw error
        const label = options.label ?? 'download'
        log(
          `${label} attempt ${attempt + 1} failed (${error.message}); retrying in ${delays[attempt] / 1000} s`
        )
        await wait(delays[attempt])
      }
    }
  }
}

/**
 * Resolve the paired Hutch through `appRoot`'s Electrobun and require that it landed in the
 * paired cache. The unpinned global installer fallback is refused here.
 */
export async function provisionPairedHutch(
  appRoot,
  {
    environment = process.env,
    platform = process.platform,
    arch = process.arch,
    userHome = homedir(),
    resolver = createRequire(import.meta.url)(
      join(appRoot, 'node_modules', 'electrobun', 'bin', 'resolve-hutch.cjs')
    ),
    retry = {},
  } = {}
) {
  const platformKey = resolver.hutchPlatformKey(platform, arch)
  if (!platformKey) throw new Error(`Electrobun publishes no paired Hutch for ${platform}-${arch}`)
  const root = resolver.downloadedHutchRoot(environment, platform, userHome, platformKey)
  const binary = await resolver.resolveHutchBinary({
    environment,
    platform,
    arch,
    userHome,
    download: retryingDownload(resolver.download, retry),
    installHutch: async () => {
      throw new Error('the unpinned global Hutch installer is not used for release builds')
    },
  })
  const cached = resolver.validateCachedHutch(
    root,
    platformKey,
    platform,
    resolver.PAIRED_HUTCH_VERSION,
    true,
    platform
  )
  if (!cached || resolve(cached) !== resolve(binary))
    throw new Error(`Paired Hutch ${resolver.PAIRED_HUTCH_VERSION} is not in Electrobun's cache`)
  return { binary, version: resolver.PAIRED_HUTCH_VERSION, electrobun: resolver.ELECTROBUN_VERSION }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const appRoot = resolve(process.argv[2] ?? 'apps/desktop-electrobun')
  const { version, electrobun } = await provisionPairedHutch(appRoot)
  console.log(`Provisioned paired Hutch ${version} for Electrobun ${electrobun}`)
}
