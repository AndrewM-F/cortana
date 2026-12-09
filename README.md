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
  <a href="https://gitlab.com/adea-ai/ade/cortana/-/releases/permalink/latest"><strong>Download</strong></a> ·
  <a href="https://adea.dev/docs/reference/cortana/getting-started/">Get started</a> ·
  <a href="https://adea.dev/docs/reference/cortana/">Docs</a> ·
  <a href="https://gitlab.com/adea-ai/ade/cortana/-/issues">Issues</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/license-Apache%202.0-7c3aed" alt="License: Apache 2.0" />
  <img src="https://img.shields.io/badge/macOS%20%7C%20Linux-7c3aed" alt="Platforms: macOS and Linux" />
  <img src="https://img.shields.io/badge/data-stays%20local-7c3aed" alt="Data stays local" />
</p>

<p align="center">
  <img src="design/b1-canvas/project/knowledge-review/KnowledgeAnswerProvenance.png" width="100%" alt="Cortana answering 'How do releases work?' with a cited evidence brief, the retrieval diagnostics and the four source documents it used." />
</p>

## Why Cortana

- **Every answer shows its sources.** Cortana answers from your own documents and cites each
  claim, so you and your agents can check it.
- **One knowledge base for all your agents.** Claude Code, Codex, Pi, OpenCode or any MCP client
  asks Cortana for context instead of each keeping its own copy.
- **Your data stays put.** Cortana runs on your machine or your own server. The index is one local
  file. Nothing is uploaded unless you choose a cloud model.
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
  <img src="design/b1-canvas/project/knowledge-review/KnowledgeDocumentChunks.png" width="100%" alt="A document open in Cortana with its indexed chunks listed beside it." />
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Memory you control

Agents can propose what to remember. You approve, edit, supersede or forget each memory, and
memories never count as a source citation.

</td>
<td width="50%">
  <img src="design/b1-canvas/project/knowledge-review/SetMemoryTimeline.png" width="100%" alt="The memory timeline with a pending candidate, an active memory and approve, edit, supersede and redact actions." />
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Watch the whole stack

See documents, chunks, cache hits, source health and the local model runtime in one place, and
fix problems without a terminal.

</td>
<td width="50%">
  <img src="design/b1-canvas/project/knowledge-review/IndexStackDashboard.png" width="100%" alt="The Index page: last query, managed runtimes, source sync health and live metrics." />
</td>
</tr>
<tr>
<td width="50%" valign="middle">

### Local models in a few clicks

Cortana checks your hardware, recommends an embedding model, downloads it and runs it for you.
Or point it at any OpenAI-compatible endpoint.

</td>
<td width="50%">
  <img src="design/b1-canvas/project/guided-embedding/SetEmbeddingGuidedVerified.png" width="100%" alt="Guided local model setup with the recommended embedding model installed and verified." />
</td>
</tr>
</table>

## Sources

Local folders and code · GitLab repositories, issues and merge requests · GitHub · Google Drive ·
Gmail · Google Calendar · Apple Notes · Slack · Discord · Buzz · anything that writes Cortana's
JSONL format

Each source goes through the same steps: authorize it, run a read-only check, try a small sync,
then approve the full sync. A failed or partial run never deletes anything. The
[support matrix](https://adea.dev/docs/reference/cortana/support-matrix/) says which sources are
verified against the live service.

## Connect your agents

```sh
cortana mcp           # MCP over stdio for Claude Code, Codex, Pi, OpenCode and others
cortana serve         # local HTTP API and web UI on 127.0.0.1
cortana context "How do releases work?"   # a cited, token-bounded bundle
```

Agents get a small, token-bounded bundle of cited evidence, with memory labeled separately.
Shared agents use a scoped key that you can rotate or revoke. See
[Connect Cortana over MCP](https://adea.dev/docs/cookbook/connect-cortana-over-mcp/).

## Install

| Platform                 | How                                                                                                                    |
| ------------------------ | ---------------------------------------------------------------------------------------------------------------------- |
| macOS (Apple silicon)    | Download the desktop app from the [latest release](https://gitlab.com/adea-ai/ade/cortana/-/releases/permalink/latest) |
| Arch Linux and Omarchy   | The signed [Pacman repository](https://adea.dev/download/#cortana)                                                     |
| Linux x64 (Ubuntu 24.04) | The `Setup.tar.gz` archive from the [releases page](https://gitlab.com/adea-ai/ade/cortana/-/releases)                 |
| From source              | `./scripts/install-local.sh` (needs Rust, Bun and [uv](https://docs.astral.sh/uv/))                                    |

Then follow [getting started](https://adea.dev/docs/reference/cortana/getting-started/): create a
workspace, connect one source and ask your first cited question.

## Contributing

Merge requests go to [GitLab](https://gitlab.com/adea-ai/ade/cortana/-/merge_requests). Read
[CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) first. A development task never
authorizes live sources, broad ingestion, recurring sync, embedding changes, backup restores,
remote access or deleting migration data. Ask first.

## License

[Apache 2.0](LICENSE). Third-party notices are in [NOTICE](NOTICE).
