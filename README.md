<p align="center">
  <img src="apps/web/public/app-icon.svg" width="96" height="96" alt="Cortana" />
</p>

<h1 align="center">Cortana</h1>

<p align="center"><strong>Your own knowledge stack, managed.</strong></p>

<p align="center">
  A local-first knowledge base for you and your AI agents. Cortana reads the sources you approve,
  indexes them on your machine and answers with citations, over a desktop app, MCP, HTTP or the CLI.
</p>

<p align="center">
  <a href="https://github.com/AndrewM-F/cortana/releases/latest"><strong>Download</strong></a> ·
  <a href="https://adea.dev/docs/reference/cortana/getting-started/">Get started</a> ·
  <a href="https://adea.dev/docs/reference/cortana/">Docs</a> ·
  <a href="https://gitlab.com/adea-ai/ade/cortana/-/issues">Issues</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/license-Apache%202.0-7c3aed" alt="License: Apache 2.0" />
  <img src="https://img.shields.io/badge/macOS%20%7C%20Windows%20%7C%20Linux-7c3aed" alt="Platforms: macOS, Windows and Linux" />
  <img src="https://img.shields.io/badge/data-stays%20local-7c3aed" alt="Data stays local" />
</p>

<p align="center">
  <img src="https://gitlab.com/adea-ai/misc/site/-/raw/main/public/assets/readme/cortana-ask.webp" width="100%" alt="Asking Cortana how releases work and getting a brief that cites each source document." />
</p>

## Why Cortana

- **Every answer shows its sources.** Cortana answers from your own documents and cites each
  claim, so you and your agents can check it.
- **One knowledge base for all your agents.** Claude Code, Codex, Pi, OpenCode or any MCP client
  asks Cortana for context instead of each keeping its own copy.
- **Your data stays put.** Cortana runs on your machine or your own server. The index is one local
  file. Nothing is uploaded unless you choose a cloud model or a remote vector index.
- **Nothing happens without you.** A new install can only answer queries. Connecting a source,
  syncing it, scheduling sync, using a model and sharing with an agent are each your call.
- **Open source.** Apache 2.0.

## Features

Ask a question and Cortana finds the right passages with hybrid search (vectors plus full text),
then writes an answer that links each claim to its source. With no model set up, you still get
the matching passages.

<table>
<tr>
<td width="50%" valign="middle">

### Browse what it knows

Open any indexed document, see how it was split into chunks, and follow links between related
records.

</td>
<td width="50%">
  <img src="https://gitlab.com/adea-ai/misc/site/-/raw/main/public/assets/readme/cortana-document.webp" width="100%" alt="Opening indexed documents one after another, each with its source, chunks and metadata." />
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### See how it connects

The knowledge graph shows how workspaces, sources and documents relate. Filter by relationship,
origin or confidence and open any node.

</td>
<td width="50%">
  <img src="https://gitlab.com/adea-ai/misc/site/-/raw/main/public/assets/readme/cortana-graph.webp" width="100%" alt="Filtering the knowledge graph and opening a document node." />
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Hand your agents cited context

Agents get a small, token-bounded bundle of cited passages. They can propose what to remember;
you approve, edit or forget each memory, and memories never count as a source.

</td>
<td width="50%">
  <img src="https://gitlab.com/adea-ai/misc/site/-/raw/main/public/assets/readme/cortana-agents.webp" width="100%" alt="The context bundle an agent receives: retrieval mode, token budget and the cited documents." />
</td>
</tr>
</table>

Cortana also checks your hardware, recommends a local embedding model, downloads it and runs it
for you, or you can point it at any OpenAI-compatible endpoint. The Index page shows documents,
cache hits, source health and the model runtime in one place.

## Sources

Local folders and code · GitLab repositories, issues and merge requests · GitHub · Google Drive ·
Gmail · Google Calendar · Apple Notes · Slack · Discord · Buzz · websites ·
anything that writes Cortana's JSONL format

Each source goes through the same steps: authorize it, run a read-only check, try a small sync,
then approve the full sync. A failed or partial run never deletes anything. The
[support matrix](https://adea.dev/docs/reference/cortana/support-matrix/) says which sources are
verified against the live service.

## Connect your agents

```sh
cortana mcp           # MCP over stdio for Claude Code, Codex, Pi, OpenCode and others
cortana serve         # local HTTP API, MCP over HTTP and web UI on 127.0.0.1
cortana context "How do releases work?"   # a cited, token-bounded bundle
```

Shared agents use a scoped key that you can rotate or revoke. See
[Connect Cortana over MCP](https://adea.dev/docs/cookbook/connect-cortana-over-mcp/).

## Install

| Platform                       | How                                                                                                                    |
| ------------------------------ | ---------------------------------------------------------------------------------------------------------------------- |
| macOS (Apple silicon or Intel) | The `.dmg` from the [latest release](https://github.com/AndrewM-F/cortana/releases/latest)                             |
| Windows (x64)                  | The `Setup.exe` from the [latest release](https://github.com/AndrewM-F/cortana/releases/latest)                        |
| Linux (x64 or ARM64)           | The `Setup.tar.gz`, AppImage or `.deb` from the [latest release](https://github.com/AndrewM-F/cortana/releases/latest) |
| From source                    | `./scripts/ops/install-local.sh` (needs Rust, Bun and [uv](https://docs.astral.sh/uv/))                                |

The macOS and Windows installers are not signed yet, so the system warns you before the first start.

Then follow [getting started](https://adea.dev/docs/reference/cortana/getting-started/): create a
workspace, connect one source and ask your first cited question.

## Contributing

Merge requests go to [GitLab](https://gitlab.com/adea-ai/ade/cortana/-/merge_requests). Read
[CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) first. A development task never
authorizes live sources, broad ingestion, recurring sync, embedding changes, backup restores,
remote access or deleting migration data. Ask first.

## License

[Apache 2.0](LICENSE). Third-party notices are in [NOTICE](NOTICE).
