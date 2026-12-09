#!/usr/bin/env node

// Privacy guard: Cortana sends no telemetry, analytics or crash reports, and contacts only the hosts
// listed in HOSTS below, each for the reason given there. Part of `bun run lint`, so every merge
// train runs it. A failure names the file and line; the fix is to drop the call or, when it is
// needed, to add the host and its reason to HOSTS in the same change, so the reviewer sees it.
// The public page is https://adea.dev/docs/reference/privacy/.
import { spawnSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../..', import.meta.url))

/** Every host shipped code may name, and why. Reserved test names are never contacted. */
export const HOSTS = {
  'adea.dev': 'Release feed: desktop updates, the signed model catalog and voice helpers.',
  'gitlab.com': 'Project links, release pages and the GitLab connector you add.',
  'github.com': 'Project links, runtime downloads and the GitHub connector you add.',
  'api.github.com': 'The GitHub connector, with the token you give it.',
  'accounts.google.com': 'Google sign-in for the Gmail connector you add.',
  'oauth2.googleapis.com': 'Google sign-in for the Gmail connector you add.',
  'www.googleapis.com': 'The Gmail connector you add.',
  'gmail.googleapis.com': 'The Gmail connector you add.',
  'mail.google.com': 'Links back to a Gmail message in search results.',
  'console.cloud.google.com': 'Where to create a Google client for the Gmail connector (link).',
  'slack.com': 'The Slack connector you add.',
  'api.slack.com': 'Where to create a Slack app for the Slack connector (link).',
  'discord.com': 'The Discord connector you add.',
  'api.openai.com': 'An OpenAI embedding provider, only when you configure one.',
  'api.cloudflare.com':
    'A Cloudflare Vectorize vector backend, only when you configure one; it receives chunk vectors under opaque ids, never text or ACLs.',
  'pypi.org': 'Python runtime packages, when you install the runtime.',
  'astral.sh': 'The uv installer, when you install the runtime.',
  'www.apple.com': 'The Apple plist DTD in generated launch agents; never requested.',
  'schemas.openxmlformats.org': 'XML namespace names in Office documents; never requested.',
  'purl.oclc.org': 'XML namespace names in Office documents; never requested.',
  'www.apache.org':
    'The licence link a model catalogue entry carries; shown to the user, never requested.',
}

/** Analytics, crash-reporting, session-replay and tracing-export SDKs no manifest may name. */
export const FORBIDDEN_DEPENDENCIES = [
  /posthog/i,
  /^@?sentry([-_/]|$)/i,
  /segment(io)?[-_]?analytics|^@segment\/|^analytics-(node|python)$/i,
  /mixpanel/i,
  /amplitude/i,
  /rudder(stack)?/i,
  /^dd-?trace|^@datadog\/|^datadog([-_]|$)/i,
  /^newrelic$|^@newrelic\//i,
  /bugsnag/i,
  /rollbar/i,
  /logrocket/i,
  /honeybadger/i,
  /^@?opentelemetry[-_/](sdk|exporter|otlp|jaeger|zipkin|auto)/i,
  /^opentelemetry[-_]?(otlp|jaeger|zipkin|datadog|stackdriver|sdk)$/i,
  /google-analytics|^react-ga|gtag/i,
  /aptabase|countly|matomo|plausible|umami|statsig|launchdarkly|growthbook/i,
]

/** Calls that only exist to report on the person: no shipped file may contain them. */
export const FORBIDDEN_SOURCE = [
  { pattern: /\bsendBeacon\s*\(/, why: 'navigator.sendBeacon is a telemetry channel' },
  { pattern: /\/api\/telemetry\b/, why: 'there is no telemetry route' },
  {
    pattern:
      /google\.com\/s2\/favicons|gstatic\.com\/faviconV2|cdn\.simpleicons\.org|icons\.duckduckgo\.com|logo\.clearbit\.com/,
    why: 'a favicon or icon service sees what is browsed',
  },
  { pattern: /cloudflareinsights|\/cdn-cgi\/rum/, why: 'Cloudflare Web Analytics is analytics' },
  {
    pattern:
      /\b(posthog|mixpanel|amplitude|sentry(_sdk)?)\s*(\.|::)\s*(init|capture\w*|track|identify)\s*\(/i,
    why: 'analytics or crash SDK call',
  },
  {
    pattern: /HF_HUB_DISABLE_TELEMETRY["']?\s*[,:=]\s*["']?0/,
    why: 'Hugging Face telemetry stays off',
  },
]

/** Shipped source: the runtime, the connectors, the web app and the desktop shell. */
const SOURCE = /^(src|crates|apps\/web\/src|apps\/desktop|apps\/desktop-electrobun)\//
const NOT_SHIPPED =
  /(^|\/)(tests?|__tests__|fixtures|test-fixtures|e2e|stories|scripts|benches|node_modules|dist|target)\/|\.(test|spec|stories)\.|(^|\/)test_[^/]*\.py$|_tests?\.rs$/
const SOURCE_FILE = /\.(rs|py|ts|tsx|mts|js|mjs|cjs|html|swift|sh|ps1)$/
const MANIFEST = /(^|\/)(package\.json|Cargo\.toml|pyproject\.toml)$/
const URL_HOST = /\b(?:https?|wss?):\/\/([a-z0-9][a-z0-9.-]*\.[a-z]{2,})/gi
const RESERVED_HOST = /(^|\.)(example(\.com|\.org|\.net)?|invalid|localhost|test|local)$/

const isComment = (line) => /^\s*(\/\/|\/?\*|#(?!\[)|<!--)/.test(line)

/** The dependency names a manifest declares, with the line each one is on. */
export function manifestDependencies(file, text) {
  const lines = text.split('\n')
  const found = []
  if (file.endsWith('package.json')) {
    let manifest
    try {
      manifest = JSON.parse(text)
    } catch {
      return found
    }
    for (const field of [
      'dependencies',
      'devDependencies',
      'optionalDependencies',
      'peerDependencies',
    ])
      for (const name of Object.keys(manifest[field] ?? {}))
        found.push({ name, line: lines.findIndex((line) => line.includes(`"${name}"`)) + 1 })
    return found
  }
  if (file.endsWith('Cargo.toml')) {
    let inDependencies = false
    lines.forEach((line, index) => {
      const table = line.match(/^\s*\[([^\]]+)\]/)?.[1]
      if (table) {
        const dotted = table.match(/(?:^|\.)(?:dev-|build-)?dependencies\.([A-Za-z0-9_-]+)$/)
        if (dotted) found.push({ name: dotted[1], line: index + 1 })
        inDependencies = /(?:^|\.)(?:dev-|build-)?dependencies$/.test(table)
        return
      }
      const name =
        inDependencies && line.match(/^\s*([A-Za-z0-9_-]+)\s*(?:\.\s*workspace\s*)?=/)?.[1]
      if (name) found.push({ name, line: index + 1 })
    })
    return found
  }
  // pyproject.toml: the requirement strings in each dependency list.
  let section = ''
  let inList = false
  lines.forEach((line, index) => {
    const table = line.match(/^\s*\[([^\]]+)\]/)?.[1]
    if (table) {
      section = table
      inList = false
      return
    }
    const listed =
      (section === 'project' && /^\s*dependencies\s*=/.test(line)) ||
      (/^(project\.optional-dependencies|dependency-groups)$/.test(section) && /=/.test(line)) ||
      (section === 'tool.uv' && /^\s*(dev-|constraint-|override-)?dependencies\s*=/.test(line))
    if (listed) inList = true
    if (!inList || isComment(line)) return
    for (const match of line.matchAll(/["']\s*([A-Za-z0-9][A-Za-z0-9._-]*)/g))
      found.push({ name: match[1], line: index + 1 })
    if (line.includes(']')) inList = false
  })
  return found
}

export function checkManifests(manifests) {
  const findings = []
  for (const { file, text } of manifests)
    for (const { name, line } of manifestDependencies(file, text))
      if (FORBIDDEN_DEPENDENCIES.some((pattern) => pattern.test(name)))
        findings.push({
          file,
          line: Math.max(1, line),
          message: `names ${name}, an analytics, crash or tracing SDK`,
        })
  return findings
}

export function checkSource(sources, hosts = HOSTS) {
  const findings = []
  for (const { file, text } of sources)
    text.split('\n').forEach((line, index) => {
      const at = { file, line: index + 1 }
      for (const rule of FORBIDDEN_SOURCE)
        if (rule.pattern.test(line)) findings.push({ ...at, message: rule.why })
      if (isComment(line)) return
      for (const match of line.matchAll(URL_HOST)) {
        const host = match[1].toLowerCase().replace(/\.$/, '')
        if (RESERVED_HOST.test(host) || Object.hasOwn(hosts, host)) continue
        findings.push({
          ...at,
          message: `${host} is not listed in HOSTS (scripts/checks/check-privacy.mjs)`,
        })
      }
    })
  return findings
}

function main() {
  const run = spawnSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' })
  if (run.status !== 0) throw new Error('git ls-files failed')
  const files = run.stdout.split('\0').filter(Boolean)
  const read = (file) => ({ file, text: readFileSync(join(root, file), 'utf8') })
  const manifests = files
    .filter((file) => MANIFEST.test(file) && !/(^|\/)(fixtures|node_modules|design)\//.test(file))
    .map(read)
  const sources = files
    .filter((file) => SOURCE.test(file) && SOURCE_FILE.test(file) && !NOT_SHIPPED.test(file))
    .map(read)
  const findings = [...checkManifests(manifests), ...checkSource(sources)]
  for (const finding of findings)
    console.error(`${finding.file}:${finding.line}: ${finding.message}`)
  if (findings.length > 0) {
    console.error(`check:privacy: ${findings.length} finding(s)`)
    return 1
  }
  console.log(
    `check:privacy: ${sources.length} source files and ${manifests.length} manifests are clean`
  )
  return 0
}

if (process.argv[1] === fileURLToPath(import.meta.url)) process.exit(main())
