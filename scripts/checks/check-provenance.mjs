// Checks the two metadata files this repository ships: NOTICE and CITATION.cff.
//
// Four things go wrong quietly, and this fails the build on each of them:
// a NOTICE that names a path which no longer exists; a file carrying someone
// else's copyright header that NOTICE never mentions; a CITATION.cff whose
// shape no longer meets CFF 1.2.0; and a citation licence that disagrees with
// the manifest.
//
// Run: bun scripts/checks/check-provenance.mjs

import { execFileSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'

const root = process.cwd()
const failures = []
const fail = (message) => failures.push(message)

for (const file of ['NOTICE', 'CITATION.cff']) {
  if (!existsSync(join(root, file))) fail(`${file} is missing`)
}
if (failures.length) {
  console.error(failures.join('\n'))
  process.exit(1)
}

const notice = readFileSync(join(root, 'NOTICE'), 'utf8')
const citationText = readFileSync(join(root, 'CITATION.cff'), 'utf8')

const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' })

// 1. Every repository-relative path named in NOTICE has to exist. Only tokens
//    that start with a real top-level entry count as paths, so prose such as
//    "work-summary/" or an upstream "crates/harness" is left alone.
// A repository that reproduces a published notice verbatim cannot own the paths
// inside it. Wrap that region in the two markers below and the paths are left
// alone; unwrapped, they are checked like any other path.
const VERBATIM_BEGIN = '--- BEGIN VERBATIM UPSTREAM NOTICES ---'
const VERBATIM_END = '--- END VERBATIM UPSTREAM NOTICES ---'

const topLevel = new Set(git('ls-tree', '--name-only', 'HEAD').split('\n').filter(Boolean))
const cited = new Set()
let verbatim = false
let openMarkers = 0
for (const line of notice.split('\n')) {
  if (line.includes(VERBATIM_BEGIN)) {
    verbatim = true
    openMarkers += 1
    continue
  }
  if (line.includes(VERBATIM_END)) {
    if (!verbatim) fail('NOTICE closes a verbatim region that was never opened')
    verbatim = false
    continue
  }
  if (verbatim) continue
  for (const match of line.matchAll(/[A-Za-z0-9_.@-]+\/[A-Za-z0-9_./@*-]+/g)) {
    const token = match[0].replace(/[.,;:)]+$/, '').replace(/\/$/, '')
    if (token.includes('*')) continue
    if (!topLevel.has(token.split('/')[0])) continue
    cited.add(token)
  }
}
if (openMarkers && verbatim) fail('NOTICE opens a verbatim region and never closes it')
for (const token of [...cited].toSorted()) {
  if (!existsSync(join(root, token))) fail(`NOTICE names ${token}, which does not exist`)
}

// 2. A file carrying someone else's copyright header has to be covered by
//    NOTICE, by its own path or by a directory NOTICE already names.
const ourHolders = /andrew|mahoney|adea|0xplayerone/i
const extensions = /\.(ts|tsx|js|mjs|cjs|py|rs|sh|ps1|css)$/
const scanned = git('ls-files')
  .split('\n')
  .filter((file) => file && extensions.test(file) && !file.startsWith('node_modules/'))

const uncovered = []
for (const file of scanned) {
  // Only the head of a file, and only a real copyright statement: a bare
  // `copyright: string` property is a config field, not an attribution.
  const head = readFileSync(join(root, file), 'utf8').slice(0, 1200)
  const header =
    head
      .match(/copyright[^\n]{0,120}/i)?.[0]
      ?.match(/copyright\s*(?:\(c\)|©)?\s*(?:19|20)\d{2}[^\n]{0,100}/i)?.[0] ??
    head.match(/SPDX-FileCopyrightText:[^\n]{0,120}/)?.[0]
  if (!header || ourHolders.test(header)) continue
  if (notice.includes(file)) continue
  let dir = dirname(file)
  let covered = false
  while (dir && dir !== '.' && dir !== '/') {
    if (notice.includes(`${dir}/`)) {
      covered = true
      break
    }
    dir = dirname(dir)
  }
  if (!covered) uncovered.push(`${file}  <- "${header.trim().slice(0, 80)}"`)
}
for (const entry of uncovered) fail(`third-party header not covered by NOTICE: ${entry}`)

// 3. CITATION.cff parses and says what CFF 1.2.0 requires.
let citation = {}
try {
  citation = Bun.YAML.parse(citationText)
} catch (error) {
  fail(`CITATION.cff does not parse as YAML: ${error.message}`)
}
if (!citation || typeof citation !== 'object') {
  fail('CITATION.cff is empty or is not a mapping')
  citation = {}
}
for (const key of ['cff-version', 'message', 'title', 'authors', 'type', 'license']) {
  if (!(key in citation)) fail(`CITATION.cff is missing the required key ${key}`)
}
if ('cff-version' in citation && String(citation['cff-version']) !== '1.2.0') {
  fail('CITATION.cff must declare cff-version 1.2.0')
}
const authors = Array.isArray(citation.authors) ? citation.authors : []
if (!authors.length) fail('CITATION.cff must name at least one author')
for (const author of authors) {
  if (!author || (!author.name && !author['given-names'] && !author['family-names'])) {
    fail('CITATION.cff author entries need name or given-names/family-names')
  }
}

// 4. The citation licence and the manifest licence describe the same release.
const manifests = ['package.json', 'packages/ui/package.json']
  .filter((file) => existsSync(join(root, file)))
  .map((file) => JSON.parse(readFileSync(join(root, file), 'utf8')))
  .filter((parsed) => typeof parsed.license === 'string')
if (manifests.length && citation.license !== manifests[0].license) {
  fail(`CITATION.cff license is ${citation.license}, the manifest says ${manifests[0].license}`)
}

if (failures.length) {
  console.error(`provenance check failed:\n${failures.map((line) => `  - ${line}`).join('\n')}`)
  process.exit(1)
}
console.log(`provenance check passed: ${cited.size} paths, ${scanned.length} files scanned`)
