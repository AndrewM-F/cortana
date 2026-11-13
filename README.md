# Cortana

Cortana is a local-first, agent-native second brain for people and the AI agents that work with them. It turns explicitly approved notes, messages, documents, calendars, code, and other sources into one canonical evidence store; maintains a separate native memory lifecycle for bounded conclusions; and compiles cited, token-bounded context for supported agents.

You can use it on its own through the desktop app (Electrobun), an MCP stdio server, a local HTTP API, or the CLI.

Cortana is not a crawler, a backup service, an agent harness, or a hosted data store. A new install can only answer queries. Connecting a source, syncing it, scheduling sync, using a model, sharing with agents, and writing memory are each a separate choice you make.

## Get started

1. Download the package for your platform from the [latest release](https://gitlab.com/adea-ai/ade/cortana/-/releases/permalink/latest).
2. Launch Cortana Desktop, create a workspace and connect one source.
3. Run a small read-only validation and first sync, then ask one cited question.

## Documentation

Everything else lives at [adea.dev/docs](https://adea.dev/docs/reference/cortana/):

- [Cortana reference](https://adea.dev/docs/reference/cortana/)
- [Architecture](https://adea.dev/docs/architecture/cortana/)
- [Connect Cortana over MCP](https://adea.dev/docs/cookbook/connect-cortana-over-mcp/)
- [Index a folder](https://adea.dev/docs/cookbook/index-a-folder-with-cortana/)
- [Share Cortana with a scoped agent](https://adea.dev/docs/cookbook/share-cortana-with-a-scoped-agent/)

Scope, status and plans live in [GitLab milestones](https://gitlab.com/adea-ai/ade/cortana/-/milestones) and [issues](https://gitlab.com/adea-ai/ade/cortana/-/issues).

## Development

Read [AGENTS.md](AGENTS.md) and [CONTRIBUTING.md](CONTRIBUTING.md) first. Each change gets one
branch from `main` and one draft merge request on
[GitLab](https://gitlab.com/adea-ai/ade/cortana). Tests run on the merge train before anything
lands on `main`.

A development task never authorizes live sources, broad ingestion, recurring sync, embedding
changes, backup restores, remote access, or deleting migration data. Ask first.
