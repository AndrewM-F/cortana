# Getting started

Cortana is a local-first, agent-native second brain. It turns approved notes, messages,
documents, calendars, and code into one searchable evidence store, then exposes the same cited
context through the Desktop app, MCP, HTTP, and CLI.

Cortana starts in query-only mode. It won't sign in to an account, download model
weights, read a source, index anything or schedule a sync until you approve that step. If a
readiness or validation check fails, stop and fix what it reports rather than working around it.

## Choose how to install

- **Desktop app (recommended).** Get the macOS arm64 installer listed in the
  [daily release feed](https://adea.dev/releases/cortana/channels/daily.json). This is the
  easiest way to manage workspaces, sources, services and updates. The build is ad-hoc signed,
  not notarized, so Gatekeeper may block the first launch; the
  [Desktop UX audit](desktop-ux-audit.md) explains how to allow it. Windows and Linux builds are
  not qualified yet.
- **Core archive.** Where a platform archive is published, it gives you the CLI, MCP and HTTP
  service without the desktop app.
- **From source.** Follow the [contributor setup](../CONTRIBUTING.md).

The source version is v0.74.3. <!-- x-release-please-version --> Installing over an existing
copy keeps your configuration, index, backups and secrets, and never starts a sync on its own.
Keep at least one backup location available before you begin.

## The shortest path to a first result

1. **Download Cortana Desktop** from the daily release feed above.
2. **Install and launch.** Approve the optional tooling that Cortana offers to install. Choose a
   local Qwen-compatible embedding runtime if you want local embeddings; choose a cloud provider
   if you do not want local model tooling.
3. **Create one workspace.** Start with a single workspace such as `work`, `personal`, or
   `special`. Workspaces keep source accounts and retrieval scopes understandable; you can add
   more later.
4. **Configure one source.** In **Settings → Sources**, choose a source, assign it to the
   workspace, and use **Authorize** or **Open provider setup**. For Apple Notes, use **Grant Apple
   Notes access** to open macOS Automation privacy settings, then allow Cortana (or the invoking
   terminal) to control Notes. Enter exact folder names in **Include Apple Notes folders** or
   **Exclude Apple Notes folders**; create separate Apple Notes sources when folders belong to
   different workspaces. Credentials stay outside the renderer and are never written into the
   index.
5. **Test the connection before syncing.** Select **Test connection**. This bounded check is
   read-only: it does not embed, index, reconcile, or delete anything.
6. **Run one bounded initial sync.** After validation succeeds, confirm **Initial sync** with the
   smallest budget. Review the progress and source status, then ask a known question and confirm
   that the answer includes citations.

Apple Notes can be split across workspaces with exact folder filters. For example, create one
`work` source that includes a `Work` folder, one `side-project` source that includes a
`Side project` folder, and a personal source that excludes both. If an embedding run is interrupted, Cortana
persists completed documents and resumes only the unfinished tail on the next bounded run.

If you are using the CLI instead of Desktop, confirm the installed version before changing any
configuration:

```bash
cortana --version
cortana doctor
cortana readiness --max-backup-age-hours 48
```

Readiness is read-only. A failure means stop and correct the reported issue; do not increase source
limits, enable a scheduler, or delete the index to force a green result.

Stop after step 6 if you only need a local searchable brain. Recurring sync, shared agent access
and cloud models are separate decisions, each with its own checks. For a first trial, keep the
default source budget. A sampled validation is not permission for reconciliation or recurring
sync.

## What you get

- An Obsidian-inspired Desktop workspace for browsing workspaces, sources, documents, and bounded
  relationships.
- Hybrid retrieval that combines lexical, semantic, IDF, and recency signals with ACL filtering,
  provenance, neighboring context, and citation-ready output.
- A portable agent skill plus MCP, HTTP, and CLI interfaces using the same retrieval contract.
- Incremental, content-addressed embedding reuse for local Qwen or OpenAI-compatible cloud
  embedding providers.
- Query-only background services, backups, audit metadata, and explicit progress/cancellation for
  source jobs.

## What Cortana does not do automatically

- It does not crawl every configured source on first launch.
- It does not enable recurring ingestion when a validation is sampled, incomplete, stale, or
  missing.
- It does not write memories implicitly from source ingestion. Native memory is explicit and
  provenance-bearing so agents can decide what is durable.

## After the first query

- [Desktop guide](../apps/desktop/README.md): settings, services, tray behavior, updates, and
  native boundaries.
- [Ingestion guide](ingestion.md): source-specific authorization, budgets, cursors, ACLs, and
  reconciliation.
- [Query guide](query.md): context bundles, synthesis, embeddings, cache behavior, and fallback.
- [Agent integrations](integrations.md): install the skill and connect MCP, HTTP, or CLI clients.
- [Operations guide](operations.md): readiness, backups, recovery, authentication, and service
  management.

You're set up when the app launches, one source passes **Test connection**, one bounded
**Initial sync** completes, and a query returns the expected document with a citation.

## If something is not ready

Keep the installation query-only and open the relevant status panel. Readiness and source
validation fail closed on purpose. Don't raise limits to make a check pass, delete the index, or
turn on a scheduler before the source has a complete validation at the budget you want.
