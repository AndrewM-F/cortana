# Cortana documentation

Each document covers one durable topic. Current plans and status live in GitLab, not here.

## Start here

| Read this                                     | For                                             |
| --------------------------------------------- | ----------------------------------------------- |
| [Project goal](project-goal.md)               | What Cortana is for and what it promises users  |
| [Getting started](getting-started.md)         | Install and first use                           |
| [Integrations](integrations.md)               | Connecting agents through MCP, HTTP and the CLI |
| [Security and trust model](security-model.md) | Assets and trust boundaries                     |

## How it works

| Read this                                       | For                                        |
| ----------------------------------------------- | ------------------------------------------ |
| [Ingestion](ingestion.md)                       | Source lifecycle and connector rules       |
| [Structured chunking](chunking.md)              | How sources become retrieval units         |
| [Code intelligence](code-intelligence.md)       | Revision-aware code indexes and retrieval  |
| [Query](query.md)                               | Retrieval, context, synthesis and caching  |
| [Memory](memory.md)                             | Native memory lifecycle                    |
| [Derived Obsidian vault](obsidian-vault.md)     | The Obsidian-compatible Markdown export    |
| [Desktop architecture](desktop-architecture.md) | The desktop app and its privilege boundary |
| [Web UI standards](web-ui-standards.md)         | The shared web UI and theme contract       |
| [SolidJS conventions](solid-conventions.md)     | Reactivity and rendering rules             |

## Contracts

| Read this                                             | For                                      |
| ----------------------------------------------------- | ---------------------------------------- |
| [Core entities](contracts/core-entities.md)           | Canonical entities and persistence       |
| [ContextBundle](contracts/context-bundle.md)          | Bundle identity and pinning              |
| [ContextProvider](contracts/context-provider.md)      | Provider compatibility and fixtures      |
| [Connectors](contracts/connectors.md)                 | Connector and reconciliation semantics   |
| [Identity](contracts/identity.md)                     | Workspace, principal and ACL mapping     |
| [Public API](contracts/public-api.md)                 | API compatibility                        |
| [Knowledge graph](contracts/knowledge-graph.md)       | Graph identity and relationships         |
| [Memory](contracts/memory.md)                         | Native memory taxonomy                   |
| [Reflection](contracts/reflection.md)                 | Bounded, non-mutating memory reasoning   |
| [App Library add-on](contracts/app-library-add-on.md) | Packaging Cortana as an Adea add-on      |
| [Reliability and recovery](reliability.md)            | SLOs, durability, chaos catalog, budgets |
| [Managed tiers and migration](managed-tiers.md)       | Managed tier envelopes and migration     |

## Running and releasing

| Read this                                         | For                                                  |
| ------------------------------------------------- | ---------------------------------------------------- |
| [Operations](operations.md)                       | Services, readiness, backup, restore and recovery    |
| [Source rollout](source-rollout.md)               | Turning on a new source                              |
| [Release policy](release-policy.md)               | Channels, promotion and what a desktop release needs |
| [Releases](releases.md)                           | The current release and its evidence                 |
| [Desktop UX audit](desktop-ux-audit.md)           | Packaged-app acceptance                              |
| [Evaluation](evaluation.md)                       | Evaluation methods and evidence                      |
| [Performance baselines](performance-baselines.md) | Measured build and bundle sizes                      |
| [Planning and tracking](planning.md)              | Where plans live and who owns which document         |

## Decisions (ADRs)

| ADR                                                         | Decision                                              | Status   |
| ----------------------------------------------------------- | ----------------------------------------------------- | -------- |
| [0001](architecture/0001-platform-shape.md)                 | Canonical evidence and native memory platform         | Accepted |
| [0002](architecture/0002-derived-code-intelligence.md)      | Derived, revision-aware code intelligence             | Accepted |
| [0003](architecture/0003-multi-device-and-managed-modes.md) | Future multi-device and managed-hosted modes          | Accepted |
| [0004](architecture/0004-device-identity-and-keys.md)       | Device identity and key hierarchy                     | Proposed |
| [0005](architecture/0005-fleet-task-tokens.md)              | Connector fleet task tokens and result envelopes      | Proposed |
| [0006](architecture/0006-tenant-hosted-persistence.md)      | Tenant-aware hosted persistence                       | Proposed |
| [0007](architecture/0007-team-workspaces.md)                | Team workspaces, membership and access                | Proposed |
| [0008](architecture/0008-local-relay.md)                    | Local-only, self-operated sync relay                  | Accepted |
| [0009](architecture/0009-native-memory-engines-deferred.md) | Native memory engine; external engines deferred       | Accepted |
| [0010](architecture/0010-app-library-add-on.md)             | Cortana ships to Adea as an opt-in App Library add-on | Accepted |
| [0011](architecture/0011-sync-replay-fencing.md)            | Versioned sync replay fencing and recovery            | Proposed |
| [0012](architecture/0012-source-account-migration.md)       | Keep and add a Google source during account migration | Proposed |
| [0013](architecture/0013-v1-restore-incarnation-fence.md)   | Restore incarnation fence for sync v1                 | Accepted |

The [managed threat model](architecture/managed-threat-model.md) covers the
managed and multi-device modes. Current work, owners and blockers live in GitLab
[milestones](https://gitlab.com/adea-ai/ade/cortana/-/milestones) and
[issues](https://gitlab.com/adea-ai/ade/cortana/-/issues).

## Where things live

- **GitLab [milestones](https://gitlab.com/adea-ai/ade/cortana/-/milestones) and [issues](https://gitlab.com/adea-ai/ade/cortana/-/issues)** own current status, scope, order, owners, dates, blockers, and acceptance evidence. Docs never keep their own milestone lists, status tables, or backlogs.
- **Product and design docs** say what and why. Specs and contracts say exactly how. ADRs record decisions and their consequences. They can define gates and invariants, but they only claim a gate passes when they link to evidence that lives elsewhere.
- **[Releases](releases.md)** describes the current release. [Evaluation](evaluation.md), [Operations](operations.md), [Source rollout](source-rollout.md), and [Desktop UX audit](desktop-ux-audit.md) define methods and which evidence to keep.

## Documentation rules

- Keep source-backed evidence separate from native memory.
- Keep release/package integrity separate from packaged GUI and operating-system acceptance.
- Keep authorization, validation, ingestion, reconciliation, scheduling, and deletion as distinct actions.
- Mark derived or inferred graph and memory representations explicitly.
- Preserve exact source provenance and stable terminology.
- Link the first meaningful reference to the owning document instead of redefining it.
- Move open implementation work to GitLab issues.
- Record durable architecture changes in ADRs.
- Do not include credentials, private paths, query text, source content, or personal evaluation manifests in documentation or default audit output.

The latest build is on the [releases page](https://gitlab.com/adea-ai/ade/cortana/-/releases/permalink/latest).
