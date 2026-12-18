// Cortana only: plan a public installer mirror from a passed protected GitLab Daily.
const validTag = /^v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/
const validSha = /^[a-f0-9]{40}$/
const digest = /^[a-f0-9]{64}$/
const limit = 2 * 1024 ** 3
export const repository = 'AndrewM-F/cortana'
export const feed = 'https://adea.dev/releases/cortana/'

export type InstallerAsset = { name: string; size: number; sha256: string }
type AssetInput = { name?: string; size?: number; sha256?: string }
type FeedInput = { tag?: string; channel?: string; publishedAt?: string; assets?: unknown }
type LedgerInput = {
  app?: string
  releases?: { tag?: string; kind?: string; sourceSha?: string; publishedAt?: string }[]
}

function check(value: unknown, reason: string): asserts value {
  if (!value) throw new Error(reason)
}

export const releaseIdentity = (env: NodeJS.ProcessEnv) => {
  const tag = env.CI_COMMIT_TAG
  const source = env.CI_COMMIT_SHA
  check(
    env.CI === 'true' &&
      env.CI_PROJECT_ID === '88668306' &&
      env.CORTANA_GITHUB_INSTALLERS_ENABLED === '1' &&
      env.CI_COMMIT_REF_PROTECTED === 'true' &&
      env.DESKTOP_RELEASE_DRY_RUN !== '1' &&
      !env.SHADOW_EXPECTED_SHA &&
      env.ADEA_QUALIFICATION !== '1' &&
      validTag.test(tag ?? '') &&
      validSha.test(source ?? ''),
    'Requires the protected Cortana release tag job'
  )
  return { tag: tag as string, source: source as string }
}

function catalog(raw: unknown) {
  check(Array.isArray(raw) && raw.length > 0 && raw.length <= 1000, 'Invalid release asset list')
  const assets = new Map<string, InstallerAsset>()
  for (const a of raw as AssetInput[]) {
    check(
      typeof a?.name === 'string' &&
        /^[A-Za-z0-9][A-Za-z0-9._-]{0,254}$/.test(a.name) &&
        typeof a.size === 'number' &&
        Number.isSafeInteger(a.size) &&
        a.size > 0 &&
        digest.test(a.sha256 ?? '') &&
        !assets.has(a.name),
      'Invalid or duplicate release asset'
    )
    assets.set(a.name, { name: a.name, size: a.size, sha256: a.sha256 as string })
  }
  return assets
}

function same(a: InstallerAsset | undefined, b: InstallerAsset | undefined) {
  return a && b && a.size === b.size && a.sha256 === b.sha256
}

export function installerPlan(input: {
  tag: string
  source: string
  requiredDownloads: unknown
  ledger: unknown
  daily: unknown
  release: unknown
}): InstallerAsset[] {
  // Feed documents arrive unverified; every field is checked before it is trusted.
  const { tag, source, requiredDownloads } = input
  const ledger = input.ledger as LedgerInput | undefined
  const daily = input.daily as FeedInput | undefined
  const release = input.release as FeedInput | undefined
  check(validTag.test(tag ?? '') && validSha.test(source ?? ''), 'Invalid release identity')
  check(
    daily?.tag === tag &&
      release?.tag === tag &&
      daily.channel === 'daily' &&
      release.channel === 'daily',
    'The exact tag is not serving as Daily'
  )
  check(
    typeof daily.publishedAt === 'string' &&
      Number.isFinite(Date.parse(daily.publishedAt)) &&
      daily.publishedAt === release.publishedAt,
    'Daily publication time disagrees with its release'
  )
  const rows = Array.isArray(ledger?.releases)
    ? ledger.releases.filter((x) => x?.tag === tag)
    : undefined
  check(
    ledger?.app === 'cortana' &&
      rows?.length === 1 &&
      rows[0].kind === 'daily' &&
      rows[0].sourceSha === source &&
      rows[0].publishedAt === release.publishedAt,
    'Published release is not bound to this GitLab commit'
  )
  const left = catalog(release.assets)
  const right = catalog(daily.assets)
  check(
    left.size === right.size && [...left].every(([k, asset]) => same(asset, right.get(k))),
    'Daily and versioned release assets disagree'
  )
  // Current Daily plus the exact commit-bound ledger attests that the existing
  // release driver advanced the feed. Independently require its complete download
  // matrix, because each platform can stage an incomplete versioned manifest.
  check(
    Array.isArray(requiredDownloads) &&
      requiredDownloads.length > 0 &&
      requiredDownloads.length < 100,
    'Invalid required public installer list'
  )
  const names = new Set<string>()
  const installers = requiredDownloads.map((template: unknown) => {
    check(
      typeof template === 'string' &&
        /^Cortana-\{tag\}-[A-Za-z0-9-]+\.(?:dmg|exe|deb|AppImage)$/.test(template),
      'Invalid required public installer name'
    )
    const name = template.replace('{tag}', tag)
    const asset = left.get(name)
    check(
      !names.has(name) && asset && asset.size < limit,
      'Required public installer missing, repeated, or exceeds the GitHub limit'
    )
    names.add(name)
    return asset as InstallerAsset
  })
  return installers.toSorted((a, b) => a.name.localeCompare(b.name))
}
