// Provision the pinned resolver's cache; the host owns retries and refuses its global installer.
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { provisionPairedHutch } from '../../tools/host/provision-electrobun-hutch.mjs'

export {
  RETRY_DELAYS_MS,
  transientDownloadFailure,
  retryingDownload,
  provisionPairedHutch,
} from '../../tools/host/provision-electrobun-hutch.mjs'

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const appRoot = resolve(process.argv[2] ?? 'apps/desktop-electrobun')
  const { version, electrobun } = await provisionPairedHutch(appRoot)
  console.log(`Provisioned paired Hutch ${version} for Electrobun ${electrobun}`)
}
