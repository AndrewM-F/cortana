# Cortana

Cortana is your own knowledge stack, managed. It runs a complete retrieval stack on your own machine or server: it reads the sources you approve, embeds and indexes them, keeps the index current, and serves small, cited context to you and your AI agents.

At its center is an agent knowledge base. Approved notes, messages, documents, calendars and code become one evidence store (world knowledge), and a separate native memory holds the bounded conclusions you and your agents choose to keep (working memory).

You can use it on its own through the desktop app (Electrobun), an MCP stdio server, a local HTTP API, or the CLI.

Cortana is not a crawler, a backup service, an agent harness, or a hosted data store. A new install can only answer queries. Connecting a source, syncing it, scheduling sync, using a model, sharing with agents, and writing memory are each a separate choice you make.

## Get started

1. Download the package for your platform from the [latest release](https://gitlab.com/adea-ai/ade/cortana/-/releases/permalink/latest).
2. Launch Cortana Desktop, create a workspace and connect one source.
3. Run a small read-only validation and first sync, then ask one cited question.

## Documentation

Everything else lives at [adea.dev/docs](https://adea.dev/docs/reference/cortana/):

- [Cortana reference](https://adea.dev/docs/reference/cortana/)
- [Support matrix](https://adea.dev/docs/reference/cortana/support-matrix/): platforms, sources, runtimes and backends
- [Architecture](https://adea.dev/docs/architecture/cortana/)
- [Connect Cortana over MCP](https://adea.dev/docs/cookbook/connect-cortana-over-mcp/)
- [Index a folder](https://adea.dev/docs/cookbook/index-a-folder-with-cortana/)
- [Share Cortana with a scoped agent](https://adea.dev/docs/cookbook/share-cortana-with-a-scoped-agent/)

Scope, status and plans live in [GitLab milestones](https://gitlab.com/adea-ai/ade/cortana/-/milestones) and [issues](https://gitlab.com/adea-ai/ade/cortana/-/issues).

## Development

Read [AGENTS.md](AGENTS.md) and [CONTRIBUTING.md](.github/CONTRIBUTING.md) first. Each change gets one
branch from `main` and one draft merge request on
[GitLab](https://gitlab.com/adea-ai/ade/cortana). Required merge request checks must pass before merging; full suites run in nightly qualification.

A development task never authorizes live sources, broad ingestion, recurring sync, embedding
changes, backup restores, remote access, or deleting migration data. Ask first.
