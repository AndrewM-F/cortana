#!/usr/bin/env node

import { readFileSync, statSync } from 'node:fs'
import { createHash } from 'node:crypto'
import { THEME_INDEX } from '@adea-ai/ui/lib/theme-defaults'
import { resolve } from 'node:path'

const root = resolve(import.meta.dir, '../..')
const dist = resolve(root, 'apps/web/dist')

export function assertWithinBudget(label, bytes, budget) {
  if (bytes > budget) {
    throw new Error(`${label} is ${bytes} bytes; budget is ${budget} bytes`)
  }
}

function size(path) {
  return statSync(resolve(dist, path)).size
}

function uniqueAssetBytes(manifest, keys) {
  const files = new Set([...keys].map((key) => manifest[key]?.file).filter(Boolean))
  return [...files].reduce((total, file) => total + size(file), 0)
}

function uniqueCssBytes(manifest, keys) {
  const files = new Set([...keys].flatMap((key) => manifest[key]?.css ?? []))
  return [...files].reduce((total, file) => total + size(file), 0)
}

export function staticImportKeys(manifest, roots) {
  const visited = new Set()
  const pending = [...roots]
  while (pending.length > 0) {
    const key = pending.pop()
    if (!key || visited.has(key) || !manifest[key]) continue
    visited.add(key)
    pending.push(...(manifest[key].imports ?? []))
  }
  return visited
}

function largestBootThemeStylesheet() {
  const manifest = JSON.parse(readFileSync(resolve(dist, 'client-assets-manifest.json'), 'utf8'))
  const boot = readFileSync(resolve(dist, 'theme-boot.js'), 'utf8')
  const ids = THEME_INDEX.filter(([, appearance]) => appearance === 'dark').map(([id]) => id)
  return Math.max(
    ...ids.map((id) => {
      const prefix = `/assets/theme-${id}-`
      const matches = manifest.assets.filter(
        (asset) =>
          asset.path.startsWith(prefix) &&
          /^[a-zA-Z0-9_-]{8}\.css$/.test(asset.path.slice(prefix.length))
      )
      if (matches.length !== 1 || !boot.includes(JSON.stringify(matches[0].path)))
        throw new Error(`Expected one retained boot stylesheet for ${id}`)
      const bytes = readFileSync(resolve(dist, matches[0].path.slice(1)))
      if (createHash('sha256').update(bytes).digest('hex') !== matches[0].sha256)
        throw new Error(`Boot stylesheet digest changed for ${id}`)
      return bytes.length
    })
  )
}

export function verifyWebBundleBudget() {
  const manifest = JSON.parse(readFileSync(resolve(dist, '.vite/manifest.json'), 'utf8'))
  const entryKey = Object.entries(manifest).find(([, entry]) => entry.isEntry)?.[0]
  // App.tsx is statically imported by the entry so its module key may be
  // absent (folded into the entry chunk) rather than a lazy chunk of its own.
  const appKey = Object.keys(manifest).find(
    (key) => key.startsWith('_App-') || key.endsWith('/App.tsx') || key === 'src/App.tsx'
  )
  if (!entryKey) throw new Error('Vite manifest is missing the application entry')

  const initialKeys = staticImportKeys(manifest, appKey ? [entryKey, appKey] : [entryKey])
  const productionKeys = new Set(
    Object.keys(manifest).filter(
      (key) => key !== 'src/demo/demoDesktop.ts' && manifest[key]?.file?.endsWith('.js')
    )
  )

  const measurements = [
    // The SolidJS audit moved Settings and the command palette out of the
    // eager graph (measured 409,960 bytes); the ceiling stays tight so a lazy
    // surface can never drift back into startup unnoticed. Adopting the shared
    // @adea-ai/ui theme system measured 424,808 → 508,024 bytes: the catalogue
    // data ThemeProvider needs at startup (any of the 15 dark themes can be the
    // active one, so it cannot be lazy without an upstream catalogue split).
    // The 0.72.6 → 0.77.0 component adoption measured 508,024 → 569,939 bytes
    // (four minors of shared-package growth, incl. the CommandDialog fix).
    // Moving the workspace theme onto the shared provider's lazy entry takes the
    // 34-theme catalogue out of the eager graph: it measured 566,831 → 508,307
    // (2026-10-13) and loads, in a chunk of its own, the first time a stored or
    // chosen theme is not the default.
    // Loading the Workspace answer, reflection and timeline views on demand (they only
    // render once a search returns) measured 520,189 → 511,876 (2026-11-10).
    // Moving the logo upload/compression code out of the shell's logo store
    // measured 525,003 → 521,625 (2026-11-13).
    // Solid 2 (a larger @solidjs/web runtime) and ui 0.160, which rebuilds every overlay,
    // menu and form primitive on ui-sdk in place of Kobalte, corvu and Floating UI:
    // 521,625 → 636,167 (2026-11-20, ui 0.160.1, app-framework 0.47.0).
    // ui 0.164.10 → 0.167.1 on the shadcn ui-sdk base (@ui-sdk/core and @ui-sdk/solid
    // beta.18 → beta.24, whose shared runtime grows every overlay and menu) measured
    // 621,905 → 670,313 (2026-12-04). Upstream follow-up: ui work item #32.
    // The Sources panel's document list on ui Listbox (ui-sdk listbox engine, which
    // SourcePanel loads at startup) in place of its hand-written keyboard code:
    // 672,006 → 702,864 (2026-12-05).
    // ui 0.179.1 → 0.179.11 moves @ui-sdk/core and @ui-sdk/solid beta.24 → beta.25, whose
    // shared popup, modality, keyboard and presence runtime grows: 707,734 → 721,909 (2026-12-11).
    // Loading the open-document and evidence-passage views on demand (they only render once a
    // reader picks a document or a result, with the accordion, breadcrumb and metadata list they
    // use) measured 721,909 → 702,888 and restores the 710,000 ceiling (2026-12-11, ui #35).
    ['initial application JavaScript graph', uniqueAssetBytes(manifest, initialKeys), 710_000],
    // Measured 752,955 before the shared theme adoption, 836,260 after it; the
    // same catalogue cost. The 0.77.0 component adoption measured 849,489.
    // Shared-ui growth through 0.113.0 (the update-channel composite) measured
    // 880,740; deferring the update composite out of the boot graph and the
    // chunk split it adds measured 883,114 (2026-10-06). The shared-composite
    // adoptions through 0.120.0 (#2538-#2543) measured 915,799 (2026-10-07).
    // Themes 0.12 gives every catalogue theme the syntax colours of its own VS Code
    // theme, and ui 0.157 / app-framework 0.43 paint them and import VS Code theme
    // files: 915,995 → 952,489 (2026-11-14), mostly the lazy theme catalogue chunk.
    // The same Solid 2 and ui-sdk move as above: 952,489 → 1,145,824 (2026-11-20).
    // Dictation, read aloud and the Voice settings section from app-framework's shared voice
    // layer, all loaded on demand (the voice client, the controls and the settings section):
    // 1,145,885 → 1,228,992 (2026-11-20, app-framework 0.48.0).
    // The Connectors settings section (shared CatalogBrowser), a lazy chunk of its
    // own: 1,242,506 → 1,261,975 (2026-11-27).
    // The paged graph explorer's map view (canvas map, force layout and its layout
    // worker), all in the lazy graph chunks: 1,261,975 → 1,273,181 (2026-11-27).
    // The same ui 0.167.1 / ui-sdk beta.24 move as above: 1,263,645 → 1,315,287 (2026-12-04).
    // ui 0.175 (Meter, Toolbar, Listbox) measured 1,327,628, and the document list on
    // ui Listbox 1,346,464 (2026-12-05).
    // The same ui-sdk beta.25 move as above: 1,346,566 → 1,364,786 (2026-12-11). The document
    // views' own chunk adds its import header: 1,367,312 (2026-12-11). Restoring 1,355,000 needs a
    // real reduction, not a move between chunks (ui #35).
    ['complete production JavaScript graph', uniqueAssetBytes(manifest, productionKeys), 1_375_000],
    // The knowledge graph, vault picker, and accessibility states extend the
    // shared stylesheet to 208,626 bytes in the audited build; the shared theme
    // CSS plus the deleted local theme blocks measured 207,033 (2026-09-28).
    // The catalogue palette now paints from the stylesheet (theme-variants.css, 34
    // themes as CSS keyed by data-theme) so a workspace theme shows on the first
    // frame without the catalogue's JavaScript: 143,171 → 274,212 (2026-10-13).
    // Generating Tailwind sources from the runtime import graph instead of
    // scanning every shared component measured 274,212 → 246,160 (2026-10-14).
    // A stored theme now requests just its own hashed sheet. Count the largest
    // possible selected file as well as the normal CSS graph.
    [
      'application CSS graph plus selected theme',
      uniqueCssBytes(manifest, productionKeys) + largestBootThemeStylesheet(),
      285_000,
    ],
  ]

  for (const [label, bytes, budget] of measurements) {
    assertWithinBudget(label, bytes, budget)
    const headroom = budget - bytes
    const headroomPercent = ((headroom / budget) * 100).toFixed(1)
    console.log(
      `${label}: ${bytes}/${budget} bytes — headroom ${headroom} bytes (${headroomPercent}%)`
    )
  }
}

if (import.meta.main) verifyWebBundleBudget()
