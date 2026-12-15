import { createRequire } from 'node:module'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { Effect, Result } from 'effect'
import { hostIo, runHostOperation } from './operation-effect.mjs'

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

/** @param {unknown} error */
function downloadFailure(error) {
  return /** @type {{code?: string, message?: string} | undefined} */ (error ?? undefined)
}

/** A failure another attempt can fix: a timeout, a dropped connection, HTTP 408, 429 or 5xx.
 * @param {unknown} error
 */
export function transientDownloadFailure(error) {
  const failure = downloadFailure(error)
  if (failure?.code !== undefined && transientCodes.has(failure.code)) return true
  const message = String(failure?.message ?? '')
  return message.endsWith(' timed out') || / returned HTTP (?:408|429|5\d\d)$/.test(message)
}

/** @typedef {{label?: string, [key: string]: unknown}} DownloadOptions */
/** @typedef {{delays?: readonly number[], wait?: (milliseconds: number) => PromiseLike<unknown>, log?: (line: string) => void}} RetryOptions */

/**
 * @template A
 * @param {(url: string, options: DownloadOptions) => PromiseLike<A>} download
 * @param {string} url
 * @param {DownloadOptions} options
 * @param {RetryOptions} retry
 */
function retryDownloadEffect(download, url, options, retry) {
  return Effect.gen(function* () {
    const { delays = RETRY_DELAYS_MS, wait, log = (line) => console.error(line) } = retry
    for (let attempt = 0; ; attempt++) {
      const outcome = yield* Effect.result(hostIo(() => download(url, options)))
      if (Result.isSuccess(outcome)) return outcome.success
      const error = outcome.failure.original
      if (attempt >= delays.length || !transientDownloadFailure(error))
        return yield* outcome.failure
      const label = options.label ?? 'download'
      log(
        `${label} attempt ${attempt + 1} failed (${downloadFailure(error)?.message}); retrying in ${delays[attempt] / 1000} s`
      )
      if (wait) yield* hostIo(() => wait(delays[attempt]))
      else yield* Effect.sleep(delays[attempt])
    }
  })
}

/**
 * @template A
 * @param {(url: string, options: DownloadOptions) => PromiseLike<A>} download
 * @param {RetryOptions} [options]
 */
export function retryingDownload(download, options = {}) {
  const { delays = RETRY_DELAYS_MS, wait, log = (line) => console.error(line) } = options
  const retry = { delays, wait, log }
  /** @param {string} url @param {DownloadOptions} [request] */
  return (url, request = {}) => runHostOperation(retryDownloadEffect(download, url, request, retry))
}

/**
 * @typedef {{
 * PAIRED_HUTCH_VERSION: string,
 * ELECTROBUN_VERSION: string,
 * hutchPlatformKey: (platform: string, arch: string) => string | null | undefined,
 * downloadedHutchRoot: (environment: NodeJS.ProcessEnv, platform: string, userHome: string, platformKey: string) => string,
 * download: (url: string, options: DownloadOptions) => PromiseLike<Buffer>,
 * resolveHutchBinary: (options: {environment: NodeJS.ProcessEnv, platform: string, arch: string, userHome: string, download: (url: string, options?: DownloadOptions) => Promise<Buffer>, installHutch: () => Promise<never>}) => Promise<string>,
 * validateCachedHutch: (root: string, platformKey: string, platform: string, version: string, requireManifest: boolean, hostPlatform: string) => string | null | undefined
 * }} HutchResolver
 */
/** @typedef {{environment?: NodeJS.ProcessEnv, platform?: string, arch?: string, userHome?: string, resolver?: HutchResolver, retry?: RetryOptions}} ProvisionOptions */

/** @param {string} appRoot @param {ProvisionOptions} [options] */
function provisionPairedHutchEffect(appRoot, options = {}) {
  return Effect.gen(function* () {
    const {
      environment = process.env,
      platform = process.platform,
      arch = process.arch,
      userHome = homedir(),
      resolver = /** @type {HutchResolver} */ (
        createRequire(import.meta.url)(
          join(appRoot, 'node_modules', 'electrobun', 'bin', 'resolve-hutch.cjs')
        )
      ),
      retry = {},
    } = options
    const platformKey = resolver.hutchPlatformKey(platform, arch)
    if (!platformKey)
      throw new Error(`Electrobun publishes no paired Hutch for ${platform}-${arch}`)
    const root = resolver.downloadedHutchRoot(environment, platform, userHome, platformKey)
    const binary = yield* hostIo(() =>
      resolver.resolveHutchBinary({
        environment,
        platform,
        arch,
        userHome,
        download: retryingDownload(resolver.download, retry),
        installHutch: () =>
          Promise.reject(
            new Error('the unpinned global Hutch installer is not used for release builds')
          ),
      })
    )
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
    return {
      binary,
      version: resolver.PAIRED_HUTCH_VERSION,
      electrobun: resolver.ELECTROBUN_VERSION,
    }
  })
}

/** @param {string} appRoot @param {ProvisionOptions} [options] */
export function provisionPairedHutch(appRoot, options) {
  return runHostOperation(provisionPairedHutchEffect(appRoot, options))
}
