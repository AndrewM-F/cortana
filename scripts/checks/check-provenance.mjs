// Checks NOTICE and CITATION.cff against the tracked repository and release licence.
import { dirname } from 'node:path'
import { runProvenanceCheck } from '../../tools/host/check-provenance.mjs'
import { runHostCli } from '../../tools/host/operation-effect.mjs'

const VERBATIM_BEGIN = '--- BEGIN VERBATIM UPSTREAM NOTICES ---'
const VERBATIM_END = '--- END VERBATIM UPSTREAM NOTICES ---'
const ourHolders = /andrew|mahoney|adea/i
const extensions = /\.(ts|tsx|js|mjs|cjs|py|rs|sh|ps1|css)$/

function noticePaths(notice, topLevel) {
  const top = new Set(topLevel)
  const cited = new Set()
  const failures = []
  let verbatim = false
  let openMarkers = 0
  for (const line of notice.split('\n')) {
    if (line.includes(VERBATIM_BEGIN)) {
      verbatim = true
      openMarkers += 1
      continue
    }
    if (line.includes(VERBATIM_END)) {
      if (!verbatim) failures.push('NOTICE closes a verbatim region that was never opened')
      verbatim = false
      continue
    }
    if (verbatim) continue
    for (const match of line.matchAll(/[A-Za-z0-9_.@-]+\/[A-Za-z0-9_./@*-]+/g)) {
      const token = match[0].replace(/[.,;:)]+$/, '').replace(/\/$/, '')
      if (token.includes('*') || !top.has(token.split('/')[0])) continue
      cited.add(token)
    }
  }
  if (openMarkers && verbatim) failures.push('NOTICE opens a verbatim region and never closes it')
  return { paths: [...cited].toSorted(), failures }
}

function checkHeaders(notice, sources) {
  const failures = []
  for (const { file, text } of sources) {
    const head = text.slice(0, 1200)
    const header =
      head
        .match(/copyright[^\n]{0,120}/i)?.[0]
        ?.match(/copyright\s*(?:\(c\)|©)?\s*(?:19|20)\d{2}[^\n]{0,100}/i)?.[0] ??
      head.match(/SPDX-FileCopyrightText:[^\n]{0,120}/)?.[0]
    if (!header || ourHolders.test(header) || notice.includes(file)) continue
    let dir = dirname(file)
    let covered = false
    while (dir && dir !== '.' && dir !== '/') {
      if (notice.includes(`${dir}/`)) {
        covered = true
        break
      }
      dir = dirname(dir)
    }
    if (!covered)
      failures.push(
        `third-party header not covered by NOTICE: ${file}  <- "${header.trim().slice(0, 80)}"`
      )
  }
  return failures
}

function checkCitation(citationText, manifests) {
  const failures = []
  let citation = {}
  try {
    citation = Bun.YAML.parse(citationText)
  } catch (error) {
    failures.push(`CITATION.cff does not parse as YAML: ${error.message}`)
  }
  if (!citation || typeof citation !== 'object') {
    failures.push('CITATION.cff is empty or is not a mapping')
    citation = {}
  }
  for (const key of ['cff-version', 'message', 'title', 'authors', 'type', 'license'])
    if (!(key in citation)) failures.push(`CITATION.cff is missing the required key ${key}`)
  if ('cff-version' in citation && String(citation['cff-version']) !== '1.2.0')
    failures.push('CITATION.cff must declare cff-version 1.2.0')
  const authors = Array.isArray(citation.authors) ? citation.authors : []
  if (!authors.length) failures.push('CITATION.cff must name at least one author')
  for (const author of authors)
    if (!author || (!author.name && !author['given-names'] && !author['family-names']))
      failures.push('CITATION.cff author entries need name or given-names/family-names')
  const licensed = manifests
    .map((text) => JSON.parse(text))
    .filter((parsed) => typeof parsed.license === 'string')
  if (licensed.length && citation.license !== licensed[0].license)
    failures.push(
      `CITATION.cff license is ${citation.license}, the manifest says ${licensed[0].license}`
    )
  return failures
}

const result = await runHostCli((signal) =>
  runProvenanceCheck(
    process.cwd(),
    {
      noticePaths,
      checkHeaders,
      checkCitation,
      isSource: (file) =>
        Boolean(file && extensions.test(file) && !file.startsWith('node_modules/')),
    },
    { signal }
  )
)
if (result !== undefined) process.exitCode = result
