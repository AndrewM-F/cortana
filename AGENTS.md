# Agent instructions

Cortana is a local-first knowledge store and memory for people and their agents. It is a Rust
runtime with a Python connector package, a Solid web app, and an Electrobun desktop shell.

<!-- adea-agent-config:docs:start -->

## Documentation

All Adea documentation lives in `adea-ai/misc/docs` and is published at <https://adea.dev/docs/>.
This repository keeps none of it.

- Do not add a documentation page, ADR, plan or runbook here. Write it in the docs repository, in
  its own merge request, and link it from here.
- The README is for someone deciding whether to download: an overview, the core features with
  screenshots, install steps, then short build and contributing notes that link out. Do not
  commit new images for it: hotlink the site's renders or reuse captures already in the repository.
- A code comment explains why a line is the way it is when the code cannot say it. Anything longer
  is a docs page.
- `docs/` may hold machine-read inputs, dated audit records and internal runbooks only. Its
  `README.md` says which they are and points at <https://adea.dev/docs/>. Do not add a page there.
- If a fact is not read by a machine and is not an audit record, do not write it down. Prefer
  deleting stale documentation to updating it.

<!-- adea-agent-config:docs:end -->

## Safety

- Never authorize live sources, start broad ingestion, install recurring sync, change embedding
  generations, restore backups, expose remote access, or delete migration data unless the task
  explicitly asks for it.
- Never commit secrets, tokens, private keys, `.env` files, personal paths, or real source
  content. Test fixtures use synthetic data.
- Never discard or rewrite someone else's changes.
- Never bypass hooks, tests, or required checks. A skipped check is not a passing check; say
  why it could not run.

## Shared web UI and theme

- In `apps/web`, import components from `@adea-ai/ui/components/*`, shared helpers from `@adea-ai/ui/lib/*`, and the theme stylesheet from `@adea-ai/ui/theme.css`. Do not recreate shared components, generic class helpers, or variants locally.
- Use shared controls for interactive elements. Do not import or re-export the bare shared `Button`; use `ActionButton` or an interactive `ListRow` for actions. Every app-rendered shared `ActionButton` (including aliases, local re-exports, and values passed through an `as` prop) and every interactive `ListRow` (`as="button"`, `as="a"`, or with `onClick`) must have a helpful explicit `tooltip` prop; punctuation-only placeholders and prop spreads do not satisfy this help contract. Shared compound controls such as `SideRail` own their own help. A semantic shared `FieldSet` needs a shared `FieldLegend` child or explicit `aria-label`/`aria-labelledby`; use the shared `FieldGroup` for layout-only grouping. Do not add raw interactive HTML controls (including `<details>` and `<summary>`) or dynamically select native controls.
- Let `@adea-ai/ui` own theme tokens and shared component visuals. App CSS may style native domain content and layout with shared tokens; it must not redefine theme tokens or visually restyle shared components through custom classes or `data-slot` selectors. Do not set padding or block sizing on shared controls; choose their shared size variant. Keep width and flex placement in the app layout, and keep a shared control's root display mode; put grid/block/flex arrangement on an inner domain wrapper. A contextual `display: none` may hide a shared control when needed.
- Do not use JSX inline styles or `classList` in the application; use shared layout primitives for geometry and static object-form classes for conditional classes. Do not weaken shared UI rules in overrides or add class exemptions. The rules above are the contract.
- Run `bun scripts/checks/check-web-ui-contract.ts`, `bun test scripts/checks/check-web-ui-contract.test.ts`, and `bunx oxlint --deny-warnings apps/web/src` when changing the web UI or its contract.

## Solid 2 and ui-sdk

`apps/web` is Solid 2 (`solid-js` and `@solidjs/web` 2.x) on `@adea-ai/ui`, whose behaviour
primitives come from ui-sdk (`@ui-sdk/solid` over `@ui-sdk/core`).

- Before using ui-sdk, follow the ui-sdk skill if it's installed (`.agents/skills/ui-sdk`), and read
  `apps/web/node_modules/@ui-sdk/solid/docs/llms.txt`. To build a new component, also search
  `node_modules/@ui-sdk/solid/docs/core.md` by heading, and read `rendering.md` next to it.
- Before writing reactive code, read `apps/web/node_modules/solid-js/skills/solid-2.0/SKILL.md`. The
  1.x APIs (one-argument `createEffect`, `createComputed`, `batch`, `onMount`, `splitProps`,
  `Suspense`, `classList`, `solid-js/web`, `solid-js/store`, `Context.Provider`) do not exist any
  more.
- Writes reach readers on the next flush, signal and store reads alike. Component tests use the
  helpers in `apps/web/src/test/render.ts`, whose `render` and `fireEvent` flush for you; a test
  that writes a signal or store itself calls `flush()` before it asserts.

## Repository map

- `src/`, `crates/`: Rust runtime, core, retrieval, server and MCP workspace members.
- `src/cortana/`: Python connector package; `pyproject.toml` and `uv.lock` own its tools.
- `apps/web/`: Solid app and consumer integration; `apps/desktop-electrobun/` is the Desktop shell and `apps/desktop/core/` its Rust bridge.
- `tests/`, `eval/`: cross-language contracts and evaluation evidence; Rust integration tests sit in `tests/`, Python tests in `tests/python/`.
- `scripts/`: isolated JS lanes, browser journeys and release checks.
- Desktop build, run and test: [Cortana development](https://adea.dev/docs/reference/cortana/development/).

## Tools and commands

Use committed `bun.lock`, `uv.lock` and Cargo lockfiles. `package.json` pins
Node 26.15.0 and Bun 1.5.0; `.mise.toml` selects the same Bun and Rust
1.100.1 with the same Node version. Report which pins you use when reproducing a
check.

From the repository root:

```sh
bun run format:check       # Oxfmt
bun run lint               # web UI contract and Oxlint
bun run release:check      # manifests and release fixtures share one version
bun run typecheck          # TypeScript: tooling, web app and desktop shell
bun run type-check         # Python mypy, then typecheck; no Rust check
bun run test               # isolated JavaScript suites
bun run test:unit          # lockfile, JS, Python, release versions, Rust eval and web build
bun run test:integration   # Python integration lane
bun run test:smoke         # Python smoke lane
bun run test:eval          # Rust evaluation integration test
bun run build              # production web build and bundle budget
bun run desktop:core:test   # desktop bridge tests
bun run desktop:core:clippy # desktop bridge clippy
bun run desktop:electrobun:test
```

Root Cargo defaults include the runtime and four member crates; the desktop bridge
(`apps/desktop/core`) is its own workspace with its own desktop commands. The JS runner defaults to at most four
parallel groups, bounded by CPU availability, the CI CPU quota in `ADEA_CI_CPUS`
when set, and group count; `CORTANA_TEST_MAX_PARALLEL=1` helps diagnose flaky runs. The `test:unit` runner
also validates the Cargo lockfile, runs Rust evaluation and builds the production
web app alongside JavaScript, non-integration Python and release-version checks. Use the relevant
lane rather than treating the TypeScript-only `typecheck` as full repository validation.
For README or AGENTS.md edits, run Markdown formatting; code and browser suites apply when their implementation or contract changes.

## Design ownership and visual evidence

Cortana consumes published `@adea-ai/ui` and `@adea-ai/themes` versions in its
manifests. UI owns controls, accessibility, typography, spacing and token application;
Themes owns palettes and provenance. Cortana owns domain behavior and app layout.
Follow the Shared web UI and theme section above.

For visual or interaction changes, build and preview the production web app, then
follow that document's `scripts/eval/capture-m7-visuals.ts` and
`node scripts/eval/e2e-journeys.ts` instructions. Retain its dark-theme, breakpoint,
keyboard, zoom, contrast and Axe coverage. The M7 visual workflow exercises Chromium
and WebKit. Browser demo evidence does not establish packaged native acceptance.

## Design canvas sync

This repository's Claude design canvas is the Cortana App canvas
(`https://claude.ai/artifact/8taxEWNmorL69bc58MpS79`). It must match what is on
`main`: any drift between the canvas and the shipped code is a design bug.

When an MR changes anything a user can see (screens, states, layout and copy),
fill in the **Design canvas** section of the MR template: list each changed view
with its verbatim copy and the source files. After the MR merges, the canvas is
republished from `main`. MRs with no user-visible change tick the "No
user-visible change" box instead.

## Tests

Adea's tests live in [adea-ai/misc/test-suite](https://gitlab.com/adea-ai/misc/test-suite), and this
repository's CI runs no tests: the nightly test-suite run does.

- Before writing, moving or fixing a test, read test-suite's `AGENTS.md` and its `adea-testing`
  skill (`.agents/skills/adea-testing/SKILL.md`). It decides where a test goes and how to write it.
- End-to-end, integration, smoke, browser, packed, release and script tests go in test-suite under
  `projects/cortana/`, at the path they would have here.
- Only a hermetic unit test of one module (no database, server, subprocess, temp tree, browser or
  other repository) may be added here, and only when it helps local development.
- Rust `#[cfg(test)]` modules stay inside their source file. Rust `tests/*.rs`, `tests/python` and
  `tests/powershell` suites go to test-suite.
- Run moved tests from test-suite with this checkout beside it: `bun run t cortana <suite>`
  (`bun run t list` shows the suites).
- A change here that breaks a test in test-suite ships with a test-suite MR in the same push.
- Tests that have not moved yet stay here until their move merges. Change them in place, and never
  skip or delete one to get green.

## Merge requests

GitLab is the forge: issues, merge requests, CI and releases all live at
[gitlab.com/adea-ai/ade/cortana](https://gitlab.com/adea-ai/ade/cortana). GitHub is a read-only mirror.
Never push branches or open pull requests there.

- Check the open merge requests before you open one. Small fixes, docs and
  chores go as commits on the repo's `chore/batch` merge request.
- Open every merge request as a draft. Drafts get no CI, so push work in
  progress as often as you like.
- Use a Conventional Commits title. Merge requests are squashed, and
  release-please builds the changelog from the squash commit.
- Before you mark it ready, make sure it has no conflicts with `main` and every
  review thread is resolved. CI should never run twice on the same change.
- After marking ready, run the merge request pipeline and merge when required checks pass.
- If a check fails, fix the cause before retrying.

### Review threads

- Reviewers (people, Codex, GitLab Duo) post each change request as its own
  resolvable thread: a diff-line comment, "Start thread", or a submitted review.
  With glab:
  `glab api --method POST projects/<id>/merge_requests/<iid>/discussions -f body=...`,
  adding `position[...]` from the merge request's `diff_refs` for a line comment.
  `glab mr note` posts a comment that can't be resolved, so don't use it.
- Read every note before you mark a merge request ready, after every push, and
  before you call it done:
  `glab api projects/<id>/merge_requests/<iid>/discussions`. `glab mr view`
  misses them. Codex posts from the maintainer's account, so a note that looks
  like yours may be a review.
- Fix P1, P2 and "blocker" findings. For each thread, fix it and reply with the
  commit, or reply with why not, then resolve it. Never resolve a thread without
  a reply.
- Reviewers sometimes post after the merge. Fix findings that still apply in a
  new merge request.

<!-- adea-agent-config:policy:start -->

## Policy

The Free plan has no server-side push rules or merge request title validation. CI enforces the same
rules, so a paid plan is not required:

- **Branch:** `type/short-description`, lowercase kebab-case, for example `feat/auth-sso` or
  `chore/batch`. `release-please--`, `renovate/` and `dependabot/` branches are allowed. `main`,
  uppercase, spaces and `..` are rejected by the `branch-name` job.
- **MR title:** `type(scope)!: summary`, for example `feat(auth): add SSO`. `Draft:`/`WIP:`
  prefixes are allowed; `release-please` and Renovate titles match. The `mr-title` job uses the
  same `ADEA_TITLE_REGEX` as the Premium title validation.
- **Commits:** Conventional Commits, for example `fix(voice): stop the timeout`. Merge commits and
  `Revert "..."` are allowed. The `commit-message` job checks every non-merge commit in the MR.
- **Repository shape:** `repo-shape` requires README, AGENTS, LICENSE, Renovate, mise, GitLab
  templates, the ci-templates include and `.gitignore`. A project that intentionally differs sets
  `ADEA_REPO_SHAPE_SKIP` (for example `mise files` on 3d/assets).
- **Files:** `file-policy` rejects tracked files over 5 MB and secret-looking names. Add `files` to
  `ADEA_REPO_SHAPE_SKIP` only for a repository whose large files are the product.

Run `scripts/preflight` before `but push` to catch these locally. `scripts/doctor` checks the
local Git, GitButler and glab setup; `scripts/sync-repos` pulls clean checkouts and repairs broken
GitButler workspaces without touching dirty or unpushed work. `scripts/install-hooks` installs the
same commit-msg and pre-push checks in the global hooks directory (it backs up existing hooks).
The template repository's new-project script creates a project from the template and prints its
settings-registry entry.

<!-- adea-agent-config:policy:end -->

## Version control

- Use GitButler (`but`) for every version-control write: branching, committing,
  pushing, pulling and merge requests. Don't run `git checkout`, `git switch`,
  `git stash`, `git commit`, `git push`, `git pull` or `git rebase`.
- Work in the repository's main checkout. Run parallel work as separate
  GitButler branches and dependent work as stacked branches. Don't create git
  worktrees unless the maintainer asks for one.
- Before the first `but push` or `but pr new` on a branch, check its upstream
  with `git rev-parse --abbrev-ref <branch>@{upstream}`. If it names the default
  branch (for example `origin/main`), run `git branch --unset-upstream <branch>`
  first so the push creates `origin/<branch>`.
- Leave uncommitted changes you didn't make alone, and don't edit the same
  files until you know whose they are.

<!-- adea-agent-config:shared:start -->

## Shared agent configuration

The `## Policy` section, this section, the scripts under `scripts/` (with their tests in
`scripts/tests/`) and the `[tasks.*]` entries in `.mise.toml` are managed by this template. Do not
hand-edit them in a project repository. Change them here and let the scheduled
`agent-config-sync` job open a draft `chore/batch` MR; the `agent-config-audit` job reports drift
daily. `mise run agent-config-check` runs the same check locally and needs a GitLab token with
`api` scope.

When you work in an adea-ai repository:

- Use the repository's GitLab pipelines and the shared GitLab templates as the source of truth
  for CI and release automation. Do not use old provider configs or docs from repository history.
- Use `but` for every version-control write. Never run `git commit`, `git push`, `git checkout`,
  `git stash` or `git rebase`, and never create a worktree without the maintainer's approval.
- Treat another agent's uncommitted files and applied branches as theirs. Do not stash, restore,
  unapply, reset or force-push them. If a commit is blocked by their conflict, stop and report the
  branch name and SHA instead of resolving it for them.
- Commit only the files you changed, by explicit file ID from `but diff`. Keep small chores on the
  draft `chore/batch` MR rather than opening one MR per fix.
- Run `mise run preflight` before pushing. A GitButler workspace commit is synthetic and is ignored
  by the identity check; pass `--head <branch>` when you need to check a specific stack.
- Never delete or rewrite documentation in a code repository while its destination in
  `adea-ai/misc/docs` is still an unmerged MR. Create the docs pages, pass `bun run lint` and
  `bun run build`, then open the source-repo cleanup separately.
- Backend code (Effect): before adding a contract, service or helper, search for the canonical one
  and reuse its owner module. Declare dependencies and expected failures, follow the lifecycle
  patterns in <https://adea.dev/docs/handbook/backend-checks/>, and run `mise run backend-check`
  while you edit backend code.
- An exception to a backend rule needs a bounded reason, a tracking issue and a test that covers the
  escape. Type checks do not prove semantic duplication or business correctness.
- UI, client, native host, published SDK and future Rust or GPUI code stay outside the blanket Effect
  rules. Do not add Effect or `@effect/*` to them; their own `.adea/backend-checks.json` says so.

<!-- adea-agent-config:shared:end -->
