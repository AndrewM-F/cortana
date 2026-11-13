# Cortana

Cortana is a local-first, agent-native second brain for people and the AI agents that work with them. It turns explicitly approved notes, messages, documents, calendars, code, and other sources into one canonical evidence store; maintains a separate native memory lifecycle for bounded conclusions; and compiles cited, token-bounded context for supported agents.

You can use it on its own through the desktop app (Electrobun), an MCP stdio server, a local HTTP API, or the CLI.

Cortana is not a crawler, a backup service, an agent harness, or a hosted data store. A new install can only answer queries. Connecting a source, syncing it, scheduling sync, using a model, sharing with agents, and writing memory are each a separate choice you make.

## Product model

Cortana separates three authorities and one derived output:

- **Evidence** includes source-backed documents, messages, notes, calendar records, and code. Each item retains stable source identity, provenance, workspace scope, update time, and ACLs.
- **Native memory** stores bounded conclusions deliberately retained by a user or authorized agent. It has its own provenance, confidence, importance, expiry, supersession, redaction, and revision lifecycle.
- **External task state** includes harness scratchpads, Adea ProjectState, Control Plane ContextPackages, workflow checkpoints, and conversation history. Each remains owned by its respective system.
- **ContextBundle** is a disposable, token-bounded compilation of authorized evidence and relevant memory for one query or objective.

The governing rule is:

> Sources teach Cortana. Agents remember into Cortana. Harnesses retrieve bounded context from Cortana.

## Safe first run

1. Download the matching package from the [latest release](https://gitlab.com/adea-ai/ade/cortana/-/releases/permalink/latest).
2. Launch Cortana Desktop and approve only the optional tooling you need.
3. Create a workspace.
4. Configure and authorize one source.
5. Run a bounded read-only validation.
6. Confirm one small non-reconciling initial sync.
7. Browse the indexed document and ask one cited question.

The detailed path is in [Getting started](docs/getting-started.md).

## Core capabilities

### Knowledge ingestion

Cortana normalizes approved sources into one workspace-scoped `Document` contract. Built-in source classes include Google Drive, Gmail, Google Calendar, Apple Notes, GitHub, filesystem/code roots, Slack, Discord, Buzz, and external commands that emit the normalized JSONL contract.

Authorization, discovery, validation, trial sync, complete validation, reconciliation, scheduling, and disabling are distinct lifecycle steps. Only a fresh, complete, configuration-matched snapshot can authorize reconciliation.

### Retrieval and context

Cortana combines semantic vector retrieval with SQLite FTS5 lexical retrieval, query-term coverage, recency, deterministic fusion, canonical-source deduplication, and bounded neighboring context. Embedding failure degrades to marked lexical fallback rather than failing the query or fabricating semantic results.

`context` is the primary agent primitive. It returns:

- numbered source evidence;
- separately labeled native memory;
- applied scope and budget;
- inclusion and omission metrics;
- retrieval mode and degradation warnings;
- estimated token use.

### Native memory

The public memory operations are:

- `remember`: retain one bounded provenance-bearing conclusion;
- `recall`: retrieve authorized active memory;
- `forget`: redact one memory while preserving a minimal tombstone;
- `export_memory`: export bounded visible records and tombstones.

Semantic, episodic, procedural, and preference describe durable content types. Working state is short-lived and normally expiry-bounded. Source ingestion never silently becomes native memory, and memory never satisfies source-citation requirements.

### Desktop operations

The Desktop application provides first-run setup, workspaces, sources, authorization, validation, progress, document and graph browsing, memory controls, provider settings, services, schedules, backups, restore, updates, tray behavior, and native dialogs through a narrow Rust bridge behind the Electrobun host.

The Desktop window is not the source of truth for background services. Closing the window may leave approved local services running; stopping them is explicit.

## Agent interfaces

The MCP server exposes narrow tools for evidence retrieval, context compilation, code and message search, expertise discovery, memory lifecycle, export, and status. HTTP and CLI surfaces use the same store, authorization, retrieval, and memory contracts.

Shared or least-privilege agents must use a scoped bearer principal through MCP or HTTP. The owner-local CLI is not a multi-tenant authorization surface.

See [Agent integrations](docs/integrations.md) and [Query](docs/query.md).

Optional, ACL-scoped Markdown browsing is documented in the
[Derived Obsidian vault guide](docs/obsidian-vault.md). It remains a rebuildable projection and is
never a source, backup, reconciliation, or memory authority.

## Planning and evidence ownership

[GitLab milestones](https://gitlab.com/adea-ai/ade/cortana/-/milestones) and [GitLab issues](https://gitlab.com/adea-ai/ade/cortana/-/issues) are the only authority for current scope, sequencing, ownership, dates, dependencies, blockers, status, and task-level acceptance evidence.

Durable documentation has separate ownership:

- [Project goal](docs/project-goal.md) defines the stable user promise.
- [Documentation map](docs/README.md) explains document ownership.
- [Releases](docs/releases.md) describes the current release.
- [Evaluation](docs/evaluation.md) defines evaluation methods and evidence rules.
- [Operations](docs/operations.md) defines supported operational procedures.
- [Source rollout](docs/source-rollout.md) defines the source-activation procedure.
- [Desktop UX audit](docs/desktop-ux-audit.md) defines packaged-product acceptance.
- [Web UI standards](docs/web-ui-standards.md) defines the current consumer contract for the shared UI and theme packages.
- ADRs record durable architecture decisions.

See [Planning and tracking](docs/planning.md).

## Development

Read [AGENTS.md](AGENTS.md) and [CONTRIBUTING.md](CONTRIBUTING.md) first. Each change gets one
branch from `main` and one draft merge request on
[GitLab](https://gitlab.com/adea-ai/ade/cortana). Tests run on the merge train before anything
lands on `main`.

A development task never authorizes live sources, broad ingestion, recurring sync, embedding
changes, backup restores, remote access, or deleting migration data. Ask first.
