# Scripts

Every script this repository runs by path lives here, grouped by the part of the
system it serves. Package scripts stay in their own `scripts/` directories
(`apps/desktop-electrobun/scripts`, `apps/web/tooling`); this tree is the
repository-level lane.

| Directory   | What lives there                                                                                                                                                                                                                                                                                                                                                                                                                   |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `checks/`   | Repository invariants and the contract tests that assert them: privacy, the web UI contract and bundle budget, the signed model catalog, NOTICE provenance, the loopback rebinding defence, the wire schema and shared NOTICE hand-mirrors, the desktop shadcn wiring, Renovate cascades, toolchain consistency, the CodeQL scopes, header visual order, and the JUnit report gate the lanes call.                                 |
| `ci/`       | Test lanes and CI plumbing: the `js-test-*` grouping, scheduling and diagnostics, `run-js-tests`, `run-unit-lanes` and `unit-lane-runner`, the Cargo JUnit wrapper and converter (`cargo-test-junit.sh`, `libtest-junit.ts`), child-process termination, the Windows CI lane, and the workflow-regression tests for the desktop lane, cache wiring and release jobs.                                                               |
| `desktop/`  | Desktop packaging, signing and smoke: resource preparation, the release hooks and the Windows release wrapper, Windows source export/restore, the EXE candidate, the Windows install check, add-on and model-catalog signing, the runtime bootstrap resource, the static server the packaged app serves from, and the Linux smoke session.                                                                                         |
| `release/`  | Release machinery: version and release-consistency guards, dependency evidence (`sync-dependency-evidence`, `release-package-pins.json`), the MLX runtime (`stage-mlx-runtime`, `mlx-handoff`, `prepare-mlx-release-workspace`), hosted desktop builds and hosted preview publication, and the GitHub installer publisher. The reviewed vendor bytes in `release/hosted-envelope/` are excluded from Ruff and kept byte-identical. |
| `eval/`     | Evaluation and evidence harnesses: the Python acceptance and evidence tools (`benchmark_query`, `evaluate-*`, `offline_acceptance`, `verify-relationship-evidence`) and the browser evidence lanes (knowledge accessibility acceptance/browser/matrix, the M7 visual capture and sharding, the E2E journeys and the graph-map performance check).                                                                                  |
| `ops/`      | Operator tooling: `install-local` and `install-agent-integrations`, worktree setup, the backup/restore and source smoke drills, and the shared-agent auth and MCP drills.                                                                                                                                                                                                                                                          |
| `tooling/`  | Thin entry points that delegate to the host implementations in `tools/host`: `run-lint` (`bun run lint`), `run-with-defaults`, and `orch-command`, which `vite.config.ts` prefixes every cached Vite+ task with.                                                                                                                                                                                                                   |
| `fixtures/` | Data the scripts read: the SwiftCrypto privacy manifest. The synthetic model-catalog keys and the retired-workflow fixtures are in the root `tests/fixtures/`.                                                                                                                                                                                                                                                                     |
| `hooks/`    | The shared `commit-msg` and `pre-push` hooks that `install-hooks` copies into the global hooks directory.                                                                                                                                                                                                                                                                                                                          |
| `tests/`    | Python tests for the template-shared scripts (`preflight`, `sync-repos`), run with `uv run pytest scripts/tests`.                                                                                                                                                                                                                                                                                                                  |

`__init__.py` keeps `scripts` importable as a Python package, which is how
`tests/python` imports `scripts.eval.benchmark_query` and
`scripts.eval.offline_acceptance_contract`.

## Conventions

- Put a script in the directory that names what it serves, and keep its test
  beside it so the relative import stays short. A test that spawns a script by
  path resolves it from its own directory, so the two must move together.
- A script that CI runs is named in `.gitlab-ci.yml` or `.github/workflows/`; a
  script a package runs is named in that package's `package.json`; a script a
  person runs is named in `AGENTS.md` or `.mise.toml`. Update all of them in the
  same change as the move.
- Code that computes the repository root from its own location
  (`new URL('../..', import.meta.url)`, `Path(__file__).resolve().parents[2]`,
  `cd "$(dirname "$0")/../.."`) counts the depth of its group, so it moves with
  the file.
- `scripts/` is scanned whole by `ci/run-js-tests.ts`, `knip.jsonc`,
  `tsconfig`, `.github/code-foundry.yml` and `.adea/backend-checks.json`, so a
  new group folder needs no registration in any of them.

## Template-shared scripts

`check-backend`, `backend-checks.schema.json`, `doctor`, `preflight`,
`sync-repos`, `mr`, `install-hooks`, `hooks/*` and `tests/test_shared_scripts.py`
stay at the root of this directory, or under `hooks/` and `tests/`, because the
template's `sync-agent-config` manages them by exact path and content hash
(`SCRIPT_PATHS` in `adea-ai/factory/template`, `.adea/agent-config.json` here). Do
not move or edit them; fix the template instead.
