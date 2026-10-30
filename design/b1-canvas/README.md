# B1 composed canvas sources (working copy, not published)

Source of the composed Cortana canvas boards for the B1 repair. The live canvas artifact (identified in the private project record, not here) is still at version 1792723423-e8f6 and is not changed by this branch.

## Status

- Not published to the canvas. This branch carries sources only; publishing the canvas artifact is a separate step that needs every changed board under 1% against live captures.
- 178 boards are declared in `project/canvas.json`. The 178 `.dc.html` files on disk match them exactly (checked by `inventory.test.mjs`).
- Changed-board accounting is in the section below, "Changed-board accounting". Earlier figures of 50 listed and 51 with NavExpanded are historical and are not used.
- Visual acceptance: none. No board is accepted on the basis of a capture alone.
- Harness state at 170884c (historical; the later source checkpoint and de25207 are also historical): the manifested run lists all 178 boards as incomplete, so no board was verified in that run. See "Harness status at 170884c" below. The raw diff counts in the accounting section are diagnostics only.

## Current checkpoint (2026-10-30)

Source and harness at `b2f7cbaf5`; documentation commits after it change no project file.

- Render: private run `20261030T004934Z-5e2ef333` (Chromium 141, 1440x900, clean tree, project tree SHA-256 `91ed36d835b13cf934f7b6293e3ff6d6e1d1cbdeaa0464fff94547af307ea205`) renders 178 of 178 boards with 0 incomplete and no source drift. Render output is private and is not uploaded.
- Graph filter correction: browser-verified in that run. The filter labels sit inside their boxes on Graph and PhoneGraph. PhoneGraph and PhoneGraphSelected had one more defect, fixed in `0222546`: their three filter buttons had fixed widths inside flexible cells, so the box stopped short of the chevron. Current-main `KnowledgeGraphView.tsx` stretches the select to its cell on compact widths, and the buttons now do too.
- Formatting: `oxfmt --check .` passes. Formatting the Confirm* and Update* boards moved text inside pre-wrap blocks, so those ten boards keep their original bytes and are excluded in `.oxfmtrc.json`. The other formatted boards were checked for whitespace-significant content and render identically.
- Comparison: against the render of `c776c4d` (the head before these changes) 176 boards are unchanged and only PhoneGraph and PhoneGraphSelected differ, by 0.051% of pixels each.
- Tests: the harness suite (53 tests, real browser included) and `inventory.test.mjs` (3 tests) pass.
- Not established: no board is accepted against a live capture. The Graph correction and everything else here is source and render evidence only.

## Historical source checkpoint (2026-10-25)

Source audited: `df59a45dd36b18a9bb63682b94273fa46098a048`. This includes
the PhoneAnswer copy correction, missing-baseline-digest rejection, historical
README relabeling, and the screenshot-time request accounting repair. The latter
collects resource failures and pending requests after screenshot capture.

The source inventory has 178 unique canvas entries, exactly 178 project HTML
files and 178 board-matrix rows with the same names. The 10 vendored font asset
entries match their hashes. There are no `/_blob/` references in the 181 listed
and unlisted HTML files; the 37 inline icon references match the tracked app icon.
These are source checks, not visual acceptance.

Current-main behavior resolves the earlier routine fidelity holds. The app source
at `c8e84d5b6d147a24a0caba38fae61470c5116e66` uses a 49px composed toolbar;
`M7ApplicationShell.tsx` defines mobile as below 800px, toggles the Sources
sidebar on desktop Knowledge, and hides the desktop toggle when `hasSidebar`
is false (Settings). The expanded desktop rail reference is obsolete.

The source repair aligns Header hints, gallery previews, canvas heights and
full-shell Rail/Sources/Context arithmetic with 49px. Standalone component
previews and unrelated graphic heights retain their own dimensions. The four
Knowledge boards with stale NavExpanded links now toggle Sources in place,
preserving each board's viewport and search/error/context state, including
exactly 800px. SetInstallDesktop removes its obsolete desktop toggle. The
inventory remains exactly 178; no board was added or moved from unlisted.

The 178-board private PNG archive and live-state comparisons remain with root
and the Luna browser-testing owner. Render output stays private, and source
checks or a complete capture do not establish visual acceptance.

Private repair capture `20261025T044932Z-7bd7dc3e` rendered 178/178 boards,
zero incomplete, no source drift. Luna measured HeaderNarrow/HeaderTablet/
HeaderSearching at 49px and verified all four Knowledge toggles hide/restore
Sources without viewport or text loss (4/4), plus no Settings toggle. A later
whitespace-only cleanup removed an empty-line indent in SetInstallDesktop;
this capture identifies its own source hash, not a new accepted baseline.

### Graph filter source correction

Root's review of the private `ba271ed4` Graph capture found filter labels below
or outside their boxes. Required HTML formatting exposed the filter-button
representations' `white-space: pre`: indentation before their labels became
visible content. The scoped correction uses centered flex rows, normal single-line
whitespace and bounded label spans on 21 source controls across nine Graph and
PhoneGraph boards (the shared Graph loop renders three controls). Other native
combobox values and intentional preformatted content retain their whitespace.
Current-main `KnowledgeGraphView.tsx` uses NativeSelect for these filters; this
correction belongs to the canvas representation, not the product implementation.

Inventory and repository formatting checks pass. At the time of this correction
browser verification was blocked by a Playwright SIGABRT and a rejected
file-protocol navigation. It is now done: see "Current checkpoint (2026-10-30)".
The earlier 178-PNG archive remains bound only to `ba271ed4`.

The de25207 and older render/capture counts below describe their named historical
commits. They do not prove fidelity or acceptance of this source checkpoint.

## App framework migration handoff (source review, 2026-10-29)

This is a behavior checklist, not a visual acceptance or a request to copy the
canvas HTML into production. Reviewed canvas head `bbdd086e987c6ad78d899c294e0bbd746bde7c91`,
Cortana main `26acda249e7d60f73103fa05513f3ad05b2d202f`, and app-framework
main `3d5ee2ba412aeda46de28c08ed5ebcdcbf1eb18d`. Recheck these moving
references when implementing the migration. The earlier checkpoint and captures
above are historical, including the private archive at `ba271ed4`.

| Behavior to preserve                                     | Cortana production reference                                                                                                                                                                                 | Framework integration concern                                                                                                                                                                                                                         |
| -------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Mobile navigation through 799px; desktop starts at 800px | `M7ShellProvider` and `M7ApplicationShell` in `apps/web/src/components/m7/M7ApplicationShell.tsx` use a mobile sheet and desktop rail; `App.tsx` gates the Sources pane at 800px.                            | `src/shell/app-shell.tsx` composes `ShellRail` and `ContextualSidebar`, with the pane hidden until `md:block`; it does not supply Cortana's mobile navigation sheet. Adapt and test at 768, 799 and 800px instead of assuming breakpoint equivalence. |
| Contextual Sources toggle                                | `M7ApplicationHeader` shows the mobile navigation trigger on narrow screens; on desktop `App.tsx` supplies `hasSidebar` only for Knowledge outside fullscreen Graph. Settings has no desktop Sources toggle. | `ApplicationShell` shows its sidebar toggle when its `sidebar` prop exists. Supply it only where eligible and preserve the separate mobile trigger and persisted Sources state.                                                                       |
| Composed toolbar                                         | `M7ApplicationHeader` uses shared `ShellTopBar`. The earlier state-checked baseline measured 49px including its border; B1 shell arithmetic uses that value.                                                 | Preserve the shared `ShellTopBar` composition and verify its rendered height and panel geometry after migration; the earlier measurement is not proof for the new shell.                                                                              |
| Keyboard and focus                                       | `M7ShellProvider` handles Ctrl/Cmd+B; the mobile sheet restores focus and coordinates actions after closing. The header exposes its expanded state and controlled target.                                    | Framework `ApplicationShell` handles Ctrl/Cmd+K and provides sidebar focus restoration, but those do not replace the mobile sheet and Ctrl/Cmd+B behavior. Test keyboard navigation, dismissal, focus return and accessible state.                    |
| Graph filters                                            | `KnowledgeGraphView.tsx` uses shared `NativeSelect` for the three filters.                                                                                                                                   | Keep the shared production control and its behavior. The Graph and PhoneGraph flex/whitespace changes in these boards are representation fixes, not a production component patch.                                                                     |

Keep the 178 declared boards and three unlisted references intact. Review the
framework release and migration against this checklist before changing app
composition; avoid treating a canvas merge as implementation of these behaviors.
The Graph source correction was browser-verified at `b2f7cbaf5` (see "Current
checkpoint (2026-10-30)"). Publication and visual acceptance against live captures
are separate steps and are not claimed here.

## Live evidence

Captures live in the private `canvas-redraw-2026-10-23/` archive (previous) and in the scratchpad `b1-v31/real/` and `b1-v31/real/v2/` (new). Only captures verified by state are listed here.

Valid current references (origin/main 6fc6d59 build on 127.0.0.1:4181, captured by `harness/kn-main-capture.mjs`, which checks the Answer tab, the Evidence brief, the Work chip and the sidebar state before saving; compared against the composed board at 1440x900):

- KnowledgeAnswer: `real/v2/kn-answer-main6fc6d59-2026-10-23T21-46-15-267Z.png`. Historical: 5.109% raw on the committed source before the Header49 change (85ea124). Current measurement at bd4da55: 3.824% raw.
- SidebarCollapsed: `real/v2/kn-collapsed-main6fc6d59-2026-10-23T21-46-25-868Z.png`. Historical: 6.405% raw on the committed source before the Header49 change (85ea124). Current measurement at bd4da55: 5.465% raw.

Stale (taken from the 2026-10-19 build, which lacks the current main chrome; not used for acceptance): KnowledgeEvidence, KnowledgeDocument, KnowledgeEmpty, SetSources and its variants, and the `real/v2/kn-answer-2026-10-23T21-*` runs, which were on the stale build. The 6.71% and 4.8% figures are historical.

Lost or unverified (do not use):

- `real/kn-answer-1440.png`, `real/kn-collapsed-1440.png` and `real/kn-doc-1440.png` were overwritten at 21:24–21:26Z by `kn-states.mjs`, which landed on the Document tab. They are gone, with no backup.
- The earlier KnowledgeAnswer figure of 4.8% and the SidebarCollapsed figures came from those lost files. They are historical and not reproducible.
- Rail has no valid live reference. Its only measurement used `kn-answer-1440.png`, which is lost.

## Changed-board accounting

Against the original e8f6 baseline render (`composed/before`, the composed-route baseline with no manifest, so compared with `--legacy-baseline`):

- At committed source bd4da55, from the manifested run `20261023T221206Z-23d0d3d3` (`harness/compare_renders.py`, output in the scratchpad): 175 boards have a baseline render. 129 changed, 46 unchanged. 3 have no baseline render and are unverified: HeaderEnlarged, SearchMenu, SystemStatusWrapped. 9 changed boards have a current capture and 120 do not.
- At 02ad20d, before the StatusBar label fix (bd4da55), the same comparison gave 128 changed, 47 unchanged, 3 unverified, with 9 captured and 119 not. The one difference is StatusBar itself, which moved from unchanged to changed.
- Arithmetic: at bd4da55, 129 changed minus 9 captured is 120 without a capture. At 02ad20d, 128 minus 9 is 119. The two numbers are for different heads and are not interchangeable.
- Not in the declared 178 and not counted: NavExpanded, ProposedThemeDefault, ProposedThemeOverride.
- The earlier 50 listed / 51 with NavExpanded set described the pre-Header49 candidate. It is historical and is not used for any count.
- At 170884c, the raw diagnostic (not manifested, every board incomplete, see below) gives 175 compared, 142 changed, 33 unchanged, 3 unverified. Of the changed boards, 9 have a capture and 133 do not (142 minus 9). 112 changed boards are above 1% raw. `Rail.dc.html` is the only project source that changed since bd4da55 (one line, the 2px padding), so the move from 129 to 142 comes from that change.
- Acceptance: none. Seven of the nine captured boards are above 1% raw. Inbox (0.688%) and Graph (0.800%) are below 1% raw, on one capture each. None is accepted. Visual acceptance is not claimed for any board, and the canvas stays unpublished.

Current valid captures beyond the two above (main 6fc6d59, state-checked, unique names under `real/v2/`): SystemStatus 2.133%, MoreMenu 2.082% (live shows a focus outline the board lacks), WorkspaceMenu 2.366%, UserMenu 2.136%, AgentTools 2.049%, Inbox 0.688%, Graph 0.800%. These figures were recorded at an earlier head and have not been re-measured at 170884c. None is accepted.

## Historical status at de25207

Read-only recovery on 2026-10-30 identified an earlier gallery at canvas head
`5704fa7`, rendered from `9a7c95f9` in run `20261024T064612Z-05482c53`
using Chromium 141 at 1440×900: 178 images, of which 150 were complete and 28
incomplete because of a private asset. It had no reference comparison and no
accepted boards. A later `de25207` run replaced private icon references with
the tracked app icon and rendered 178 with zero incomplete; its archive SHA-256
was `ce5873cb0256a757cb936f8655ec6e6ce79df591bb23920d5072720ee67a4ddb`
and manifest SHA-256 was
`a7ee5073f4cc1a45aee1bc3890f0f6eaaad7dc8b400855aa24b1a966e2a3a93d`.
These remain historical render output, not acceptance or current-head evidence.
The read-only recovery did not find the original browser-policy denial text;
an unresolved private `/_blob` under file URLs is a separate technical failure
and is not evidence of that denial.

- Head: de25207 (`design(b1): inline the tracked app icon for the B1 boards`). Commits after it on this branch are described in their own messages.
- Private icon, historical: before de25207, 27 declared boards and the unlisted `unlisted/NavExpanded.dc.html` referenced a private `/_blob/` icon, 37 references in 28 files. de25207 replaced every one with a data URI of the tracked `apps/web/public/app-icon.svg`.
- Private icon, current: no board or unlisted file references `/_blob`. `git grep` finds 0 references in the 181 HTML files under `design/b1-canvas`.
- Private icon, unchanged: the provenance and licence of the private icon remain unresolved. The tracked icon is the replacement; it does not establish rights to the private one.
- Render output at de25207: run `20261024T180149Z-4b355476` on a clean tree declares 178 boards, renders 178 PNGs at 1440x900, and records 0 incomplete boards. This is render output for review only. No board is accepted.

## Harness status at 170884c (HISTORICAL)

This section describes the tree at 170884c. Its `/_blob` and network-font findings do not describe de25207; see "Historical status at de25207".

Manifested run: private `composed/runs/170884c-harness3-20261023T223612Z` (run id in its `manifest.json`), made with `harness/render_run.py --allow-incomplete --font <Space Grotesk woff2>` at commit 170884c, clean tree.

- 178 declared, 178 PNGs (all 1440x900), 0 boards clean. Every board is listed under `incomplete` in the manifest, with its reasons.
- 28 boards have an image that fails from `/_blob/` (ERR_FILE_NOT_FOUND). 27 of them name `/_blob` in their own file. `ConfirmUpdate` is the 28th: it is not in its own file, so its reference comes from an imported file. That was not traced.
- 178 boards request a stylesheet from the network, and 166 request a font from the network. These are Google Fonts requests. They are not pinned by the run, so each board is incomplete even when the request succeeds.
- Because of this, nothing can be verified here. The changed-board counts above are a diagnostic: a raw pixel diff of this manifested PNG set against the composed e8f6 baseline, with no manifest on the baseline side. They are not evidence.
- What would make boards verifiable: local copies of the font (the Google Fonts stylesheet vendored into the project) and the `/_blob` images, or a local blob map. Both change project sources, so they are out of harness scope and are not done here.

## Replay dependencies (HISTORICAL)

The `/_blob` statements in this section describe the tree before de25207 and no longer apply. See "Historical status at de25207".

- 27 listed boards reference the artifact's `/_blob/` images, which do not load under file://. Icons such as the Answer tab mark render blank in local captures. One more file, `unlisted/NavExpanded.dc.html`, also references one, so the tree has 28 in total. At 170884c the harness flags 28 listed boards, see "Harness status at 170884c".

Chrome finding (measured 2026-10-23, applied in e42ba90 "design: apply the 49px header chrome to the B1 sources"):

- Against main 6fc6d59 the composed Header is 1px short. Main's header border sits at y=48 and the composed border at y=47. The 10-19 build also had the border at 47, so this is a real change on main, not a capture artifact.
- Historical (pre-StatusBar, pre-harness-repair, committed source before Header49): scratch test with Header height 49 (border at 48), rail and panel arithmetic moved to h-49 and h-77 (literal 851 and 823 in SidebarCollapsed), and ContextPanel header back to 48: KnowledgeAnswer 5.109% → 3.851% full frame, header 4.174% → 0.181%, context 6.228% → 6.197%. SidebarCollapsed 6.405% → 5.492% full frame, header 4.172% → 0.178%.
- Patch: applied from `candidates/header-49-chrome.patch` (removed from the tree in the same commit). It touched four files: Header (height 49, preview 49), KnowledgeAnswer and SidebarCollapsed (rail and panel arithmetic), and ContextPanel (header 48). Decision: coordinator, under the design authority delegated by Andrew on 2026-10-23. The app is the source of truth: main measures the header at 49px.
- Scope of the change: Header is shared by 98 boards, and 79 layout sites assume a 48px header (74 literal 852/824 heights, 5 `h - 48`/`h - 76` expressions). Only KnowledgeAnswer and SidebarCollapsed were given the arithmetic in this commit, so the other boards need the same check. Most of them have no current capture, so they stay unverified. Applying the change does not accept them.
- Remaining sidebar difference (KnowledgeAnswer 6.8%, SidebarCollapsed 7.3%) looks like text rasterization. A detail-row margin test moved it by 0.04% and was not adopted. The Slack source block sits 2px low in the composed board; not fixed.
- Harness masks: the sidebar hint shows "Ctrl K" in the live capture and "⌘ K" in the board. The workspace chip shows a text avatar in the live capture and an icon in the board.

Harness notes:

- `kn-states.mjs` is retired. It clicked a document result first, and it overwrites `real/`. Do not run it.
- `kn-answer-v2.mjs` uses the page's "Search your knowledge" input, not a search button, and it writes only to `real/v2/` with a unique name.
- The live app runs from a static server on 127.0.0.1:4180, serving the scratchpad `dist/` build.

## Board inventory

- `project/canvas.json` is byte-identical to the canvas artifact's version 1792723423-e8f6 (sha256 06b58e03…).
- Three boards declared by canvas.json were missing from this branch: `HeaderEnlarged.dc.html`, `SearchMenu.dc.html` and `SystemStatusWrapped.dc.html`. They are now copied from the live artifact of version 1792723423-e8f6. Their sha256 values match the live listing: 41fb96b3…, c045bfb7…, 816900e0….
- Three committed files were not declared by canvas.json. `NavExpanded.dc.html`, `ProposedThemeDefault.dc.html` and `ProposedThemeOverride.dc.html` moved to `unlisted/`. They are not canvas boards. They are kept for reference only and are not published.
- The saved preserve copy at /mnt/project-files/cortana/canvas-redraw-2026-10-23/preserve-e8f6-2026-10-23/ is also missing the three declared boards, so it is incomplete. It has not been changed. The live artifact is the authority for those three files.
- Regression: `node --test design/b1-canvas/inventory.test.mjs`. It checks that order has no duplicates, that boards and order match, and that declared boards equal the files on disk as sets. It fails on the previous commit with "declared but absent on disk".

## Replay dependencies (HISTORICAL)

The `/_blob` statements in this section describe the tree before de25207 and no longer apply. See "Historical status at de25207".

- 27 listed boards reference the artifact's `/_blob/` images, which do not load under file://. Icons such as the Answer tab mark render blank in local captures. One more file, `unlisted/NavExpanded.dc.html`, also references one, so the tree has 28 in total.
- 164 listed boards load Google Fonts (Space Grotesk, JetBrains Mono) from the network. Local renders use the bundled Space Grotesk file for the same family.
- Replay needs the live artifact's assets, or a local blob map, and network access to Google Fonts. Without them, captures are not comparable to the live app.

## Edits in this branch (relative to e8f6 render sources)

- SourcesPanel.dc.html: source-row name button padding 12px → 6px right; detail line margin -3px 10px 0 38px → 4px 6px -3px 38px; tree grid and column gap.
- ContextPanel.dc.html: header height 48px → 49px, to match the live divider at y=96. Confirmed against live knowledge-1440.png.
- KnowledgeAnswer.dc.html, KnowledgeEvidence.dc.html: SourcesPanel selected="0".
- Inventory: three boards added from the live artifact, three unlisted files moved to `unlisted/`, regression test and this README.

## Not representable in source control

- The live canvas artifact and its version history.
- Live capture PNGs and per-board diff reports, kept in /mnt/project-files/cortana/canvas-redraw-2026-10-23/.
- Platform and demo-state differences kept on purpose: ⌘K vs Ctrl K hint, workspace chip avatar.
