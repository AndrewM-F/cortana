# Contributing

Cortana is the local-first knowledge store and memory for people and their agents. Read the [README](README.md) for what it does, [AGENTS.md](AGENTS.md) for the layout and commands, and [adea.dev/docs](https://adea.dev/docs/reference/cortana/) for the documentation.

Issues, merge requests, CI and releases live on GitLab at
[gitlab.com/adea-ai/ade/cortana](https://gitlab.com/adea-ai/ade/cortana). GitHub is a read-only mirror
with issues and pull requests turned off.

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
4. Run the checks for what you touched. The full suites run in CI.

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
- Mark it ready. The ready queue starts the merge request pipeline and then adds
  it to the merge train. Tests run on the train against the merged result.
- If the train run fails, push a fix and the queue arms it again.
- Nothing merges outside the train.

## Releases

release-please opens a release merge request from the Conventional Commits on `main`. When it merges, CircleCI builds, signs, and uploads the desktop packages to the daily feed. Stable is promoted from daily after the soak. There are no dev releases.

## Security and conduct

Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md),
never in a public issue or merge request. [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
applies to every project space.

By contributing you agree that your work is licensed under the repository's
license.
