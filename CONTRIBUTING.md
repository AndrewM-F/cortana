# Contributing

Cortana is the local-first knowledge store and memory for people and their agents. Read the [README](README.md) for what it does, [AGENTS.md](AGENTS.md) for the layout and commands, and [adea.dev/docs](https://adea.dev/docs/reference/cortana/) for the documentation.

Issues, merge requests, CI and releases live on GitLab at
[gitlab.com/adea-ai/ade/cortana](https://gitlab.com/adea-ai/ade/cortana). GitHub is a read-only mirror
that also hosts the installers. Don't open issues or pull requests there.

## Set up

```sh
git clone https://gitlab.com/adea-ai/ade/cortana.git
cd cortana
bun install
```

You also need Rust and [uv](https://docs.astral.sh/uv/) for the runtime and the Python
connectors. `package.json` and `.mise.toml` pin Bun, Node, and Rust; `uv.lock` pins Python
tools. Don't switch package managers or regenerate `bun.lock` for an
unrelated change.

## Make a change

1. Branch from `main`. Small fixes, docs and chores go on the shared
   `chore/batch` merge request rather than a new one.
2. Open the merge request as a draft. Drafts get no CI, so push as often as you
   like.
3. Give it a Conventional Commits title, such as `fix(scope): ...` or
   `feat: ...`. Merge requests are squashed and release-please builds the
   changelog from the squash commit.
4. Run the checks for what you touched. Merge request CI runs the static checks and builds; the
   test suites run separately, in the nightly
   [test-suite](https://gitlab.com/adea-ai/misc/test-suite) run.

   ```sh
   bun run format:check
   bun run lint
   bun run release:check
   bun run type-check
   bun run test:unit
   ```

Keep each merge request to one concern. Add or update tests with behaviour
changes, and include screenshots for anything a user can see.

## Get it merged

- Before you mark it ready, make sure it has no conflicts with `main` and every
  review thread has a reply and is resolved. A merge request with an open
  thread can't merge.
- Mark it ready and run its merge request pipeline. Merge when required checks pass.
- If a check fails, fix the cause before retrying.

## Releases

Release Please opens a release merge request from Conventional Commits on `main`. For a release tag, GitLab admits the exact commit, starts the desktop build workflow on GitHub, then verifies the builds and publishes them as a Daily. Merging the request alone does not publish installers. A Daily is promoted to Stable after a 96-hour soak and the release checks.

## Security and conduct

Report vulnerabilities privately as described in [SECURITY.md](.github/SECURITY.md),
never in a public issue or merge request. [CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md)
applies to every project space.

By contributing you agree that your work is licensed under the repository's
license.
