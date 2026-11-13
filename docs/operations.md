# Operations

Operational trust boundaries and incident controls are defined in the [security and trust model](security-model.md).

A user's VPS runs the same Local composition as a desktop: Cortana is installed there as the
[App Library add-on](contracts/app-library-add-on.md) and serves its own machine over loopback.

This guide defines the supported operational model for a local Cortana installation. It does not track current milestone status or open work.

Current operational tasks and blockers belong in [GitLab milestones](https://gitlab.com/adea-ai/ade/cortana/-/milestones) and [GitLab issues](https://gitlab.com/adea-ai/ade/cortana/-/issues). Tagged operational evidence belongs in [Release history](releases.md).

## Operating model

The accepted primary deployment is one local user with:

- an Electrobun Desktop application;
- a local Rust core and HTTP/MCP services;
- an optional local embedding service;
- a Python connector environment;
- a SQLite database in WAL mode;
- per-user service definitions;
- owner-private configuration, credential references, logs, and backups.

The safe installed state is query-only. Server and an optional embedding service may run, while source reads, ingestion, reconciliation, recurring synchronization, provider-backed synthesis, shared principals, restore, and memory writes remain explicit decisions.

## Data and configuration

Keep separate:

- application binaries and packaged resources;
- configuration;
- private environment or secure-storage records;
- SQLite data;
- backups;
- logs;
- service definitions;
- connector caches and temporary spools.

Use restrictive owner permissions. Reject unsafe symlinks and non-regular files where the contract requires them. Publish configuration, service files, and mutable state atomically under the appropriate lock.

Do not copy a live SQLite database as a substitute for the supported backup operation.

## Health and readiness

### Health

Health answers whether a process is alive. It must remain lightweight and must not perform full database integrity, source validation, or provider evaluation.

### Readiness

Readiness is a read-only operational gate. It verifies the configured subset of:

- configuration validity;
- database access and integrity;
- embedding/index fingerprint agreement;
- provider availability;
- API behavior;
- backup freshness and verification;
- source validation and schedule policy;
- query mode and optional grounded provider probe;
- packaged component/version agreement where available.

A readiness failure is a stop condition. It must not repair, migrate, ingest, reconcile, schedule, or delete implicitly.

Typical owner-local checks include:

```bash
cortana --version
cortana doctor
cortana readiness --max-backup-age-hours 48
curl -fsS http://127.0.0.1:7331/healthz
```

Use the exact supported flags from `cortana --help` for the installed version.

## Services

Cortana services are independent:

- core HTTP server;
- local embedding runtime;
- recurring source synchronization;
- backup scheduler.

The Desktop may inspect, install, start, stop, restart, or uninstall approved services without making the window the source of truth.

Operational requirements:

- actions are idempotent;
- data, configuration, credentials, logs, and backups survive ordinary service changes;
- failures name the affected service and provide remediation;
- stale PID or state files are handled safely;
- port conflicts fail visibly;
- start-all does not install or enable recurring synchronization;
- closing Desktop does not silently stop approved agent access;
- stopping a service is explicit and auditable.

## Source operations

Follow [Source rollout](source-rollout.md).

The operator sequence is:

1. configure one source;
2. authorize it;
3. select exact scope;
4. validate read-only;
5. run a bounded non-reconciling trial;
6. inspect progress, indexed evidence, citations, resource use, and backup state;
7. complete validation at the intended budget;
8. separately decide reconciliation and recurring policy.

Never use readiness flags as authorization shortcuts. A passing source gate does not itself permit a schedule or deletion.

## Query and provider operations

Core search and ContextBundle construction do not require a query model.

When changing an embedding provider or model:

- probe the proposed provider;
- compare the configured fingerprint with the active index;
- stage or explicitly migrate the embedding generation;
- rebuild atomically where required;
- retain rollback and backup;
- invalidate derived caches;
- do not treat a model dropdown change as sufficient.

When enabling planner or synthesis:

- use an approved provider and bounded request/response settings;
- run deterministic and approved-corpus evaluation;
- require citation validation;
- preserve extractive fallback;
- record privacy disclosure and opt-in;
- keep provider failure from blocking core retrieval.

## Principals and remote access

With no bearer principals configured, HTTP is loopback-only and uses the implicit local owner.

Shared or remote use requires:

- named principals;
- least-privilege scopes;
- explicit ACL labels;
- secret values stored outside TOML and renderer state;
- rotation and revocation;
- metadata-only audit;
- explicit non-loopback acknowledgement;
- an approved TLS/network boundary.

Scopes are conceptually separate:

- `query`;
- `status`;
- `memory`;
- `admin`.

Do not expose the owner-local CLI as a multi-tenant authorization surface. Shared agents use MCP with a scoped token or bearer-authenticated HTTP.

## App Library add-on

When Adea installs Cortana from the App Library, the host owns the lifecycle
([add-on contract](contracts/app-library-add-on.md)):

- the add-on lives in `<data-root>/addons/cortana`; its config points `data_dir` inside that
  directory, and `cortana serve --addon-root <data-root>` refuses any other `data_dir` and any
  `--allow-remote` bind;
- the host supervises the process as an optional component and stops it before `uninstall`;
- the lane registry (`state/lane.json`) records owner-approved workspace mappings, agent principals,
  and the Adea approver principal; edits take effect on the next request;
- before uninstall the host offers `memory export` and a backup, because removal deletes the
  add-on directory and everything in it;
- a proposal in `reconciliation_required` is resolved with the reconcile route, never by applying
  again; if status stays unknown, check the store's readiness and retry reconcile.

## Backups

Automatic `cortana backup` retention (`--keep`, default 14; 0 disables pruning) applies only to
regular files in the default backup directory named `cortana-YYYYMMDD-HHMMSS.sqlite3`. Reserve
that name pattern for automatically rotated snapshots. Explicitly named backup destinations do not
trigger rotation; pre-restore, embedding-migration and embedding-rebuild recovery copies are not
part of the automatic series and must be managed separately.

Use the supported online SQLite snapshot operation. `cortana backup` creates a consistent snapshot
of the full database, including canonical records, memories, ACL and revision metadata, derived
indexes, and cache tables as stored at backup time. Configuration files and credentials held outside
SQLite are not included and must be preserved separately. The command runs SQLite's integrity check
but does not create a versioned archive envelope or embed an application/schema version.

A backup procedure must:

- keep snapshots in owner-restricted storage and record the creating Cortana release alongside
  each file, because the command does not embed that metadata;
- preserve the configuration and credential material needed to operate the restored installation
  through a separate owner-controlled backup process;
- verify any off-host copy independently before relying on it;
- retain enough history for rollback under the configured policy.

The command reports success only after its snapshot passes SQLite integrity verification and a
check for the earliest Cortana core tables and columns. These checks do not prove the snapshot's
origin or completeness, or that a particular Cortana release can open it. Backup creation and
compatibility with a restore target are separate checks.

Backup publication uses a same-directory hard link to avoid replacing a file created concurrently
at the destination. A filesystem that does not support hard links cannot publish this backup. For
an explicitly named backup, choose a compatible destination. Pre-restore and embedding recovery
snapshots are created under the configured data directory, so those operations require compatible
storage there; moving the data directory may be necessary. If temporary-file cleanup fails after
publication, the verified snapshot may already exist at the requested path even though the command
reports an error. Cleanup is best effort, so a temporary file may also remain if removal keeps failing.

## Restore

Restore is destructive and confirmation-gated.

Restoring a snapshot that holds this device's sync identity starts a new journal incarnation
([ADR 0013](architecture/0013-v1-restore-incarnation-fence.md)). Journal IDs after a restore reuse
numbers the backup already issued, so the restore generates a fresh incarnation, resets every peer's
acknowledgement of this device's journal, and keeps what the backup really holds imported. On the
next `sync-bundle push` and `pull` each peer notices the new incarnation, resets its cursors for this
device, and resends what the backup lacks; edits that diverged are kept in the conflict queue
(`sync-bundle conflicts`, `sync-bundle resolve`). Expect one full latest-state export per peer. If
`sync-bundle pull` reports that a peer assumed this device holds changes it does not, push a bundle
to that peer so it resends.

A relay can deliver bundles late, twice, or out of order. `sync-bundle pull` treats a replay of
changes it provably received as a no-op, and reconciles a bundle queued before a peer's restore as
recovery candidates (conflict queue) without reopening that peer's old journal. A bundle that
contradicts what the peer already delivered (its journal went backwards, or reused an ID for
different content, which a copied database file does), or an older version this device cannot
prove it received (including one superseded in transit), is not applied and not dropped: it is kept
in quarantine, `sync-bundle status` counts it under `quarantined_bundles`, and
`sync-bundle quarantine` prints its decoded entries for manual salvage. Find out how the peer was
rolled back before trusting further bundles from it.

The restore is still refused, before staging or creating a recovery copy, when the snapshot or
destination has partial identity or sync history without an identity, or when a snapshot that is not
this device's own would replace this device's identity (that would erase its keys or clone a device
that may still be running). Restore a snapshot taken by this device, or restore into an empty
database path. Local-only and legacy snapshots with no identity or sync history are unchanged.

The CLI serializes restore with its identity, fleet, and bundle commands using the data-directory
`sync.lock`; Desktop additionally requires all installed services to be stopped. Callers of the
library-level `Store::restore` must also quiesce other writers. Direct SQLite file replacement and
older Cortana releases bypass the restore fence and are outside its guarantee; so is restoring one
snapshot onto two machines with the same device identity.

Before restore:

- stop or quiesce mutating writers;
- run `cortana verify /path/to/snapshot.sqlite3` on the input;
- identify the Cortana release that created the snapshot and the release that will open it;
- check disk space and permissions;
- create a recovery copy of the active data;
- record the intended target and rollback path.

Backup files are plain SQLite databases. The verifier checks SQLite integrity and core schema shape;
restore holds a SQLite read transaction while copying the verified source snapshot into a private
staging directory beside the destination. It verifies the staged copy before replacing the active
database. Staging requires space for an additional database copy; depending on journal mode, the
source read can delay writers or checkpoints until staging finishes. Abrupt termination or cleanup
failure can leave the staging directory behind; inspect it only after the restore process has stopped.
Neither step authenticates the snapshot or negotiates application or schema versions. On the next
open, `Store::open` applies the schema additions and backfills implemented by that Cortana release.
There is no reverse-migration path or general forward/backward compatibility guarantee. Prefer the
release that created the snapshot. If you need to use another release, restore a copy into a separate
disposable data directory and confirm that it opens and passes readiness before replacing the
active data.

After restore:

- verify SQLite integrity;
- verify corpus and memory revisions;
- test scoped search and recall;
- verify ACL and principal behavior;
- inspect source and validation status;
- run readiness;
- retain audit evidence.

Restore rejects symlinked inputs and snapshots that fail SQLite integrity verification before
copying them. A structurally valid database that the target release cannot open may pass that
check, so compatibility must be checked with the target release against a disposable copy first.

## Updates

Desktop updates use signed updater artifacts. A supported update verifies:

- manifest and channel;
- archive safety;
- updater signature;
- checksums and package identity;
- nested binaries and platform signing where required;
- application/core/connector version agreement;
- preserved user data and policy;
- restart and service recovery.

Network, manifest, signature, disk, partial-download, or restart failure must leave the prior installation recoverable.

An update must not authorize a source, enable recurring synchronization, expose remote access, or enable synthesis automatically.

## Logs, metrics, and audit

Operational telemetry may include:

- process and service status;
- source and sync-run counts;
- progress and outcomes;
- cache statistics;
- memory lifecycle counts;
- provider degradation;
- latency and errors;
- backup and update state;
- package version.

Default audit and metrics must exclude:

- query text;
- source content;
- memory content;
- bearer values or hashes;
- provider keys;
- credential paths;
- local absolute paths.

Bound log size and retention. Scrub connector stdout/stderr and provider errors before persistence.

## Failure and recovery

General failure rules:

- operations have independent timeouts and resource limits;
- safe idempotent reads may retry with bounded backoff;
- authorization and policy failures fail fast;
- ambiguous destructive effects stop automatic retry;
- partial ingestion never gains reconciliation authority;
- cancellation stops future work and preserves a valid completed prefix;
- corrupt caches are evicted rather than making canonical retrieval fail;
- provider failure degrades explicitly;
- recovery never broadens scope or disables ACLs.

Use disposable drills and temporary indexes for destructive or adversarial validation whenever possible.

## Migration

Hermes or other legacy migration is recovery-first:

1. inventory legacy services, data, credentials, and skills;
2. create and verify Cortana and legacy rollback backups;
3. import or rebuild under explicit workspace and ACL mapping;
4. verify representative retrieval, memory, and recovery;
5. remove only approved obsolete active runtime components;
6. retain migration helpers and explicitly retained legacy data until separate deletion approval.

A successful migration command does not authorize deletion. Hermes migration
publishes files using hard links to prevent overwriting a file created after the
destination check or backup move. The destination filesystem must support hard links;
if it does not, migration fails rather than replacing files. On any publication
failure, Cortana leaves partial outputs and recovery files in place instead of
automatically rolling them back, because another process may have edited them.
The error lists destination, staging, and backup paths. These files may include
credentials: preserve them securely, stop other writers, and inspect them before
manually restoring or removing anything. A failure can leave a partially updated
configuration. An abrupt stop may leave recovery files without an error report.
On Unix, `--force` retains replaced originals in owner-only recovery directories,
including after a successful run. The command and migration report list the
directories, which may be empty. Backup files keep their original modes; access
through existing links or open handles is unchanged. These directories can contain
credentials and are never removed automatically. Stop all other writers, inspect
and securely retain or remove the recovery files under the owner's retention policy.
An open writer may continue changing a retained original until it is stopped.
Forced migration fails on platforms where private recovery storage is unsupported.
Choose a supported destination filesystem before retrying.

## Incident handling

For suspected corruption, credential exposure, unauthorized access, unsafe deletion, or updater compromise:

- stop the affected mutating operation;
- preserve logs and metadata without exposing content;
- revoke or rotate affected credentials;
- isolate remote access;
- create a verified recovery snapshot where safe;
- identify corpus, memory, source, and package revisions;
- open a security or incident issue through the approved private/public channel;
- do not reconcile or restore until the impact and rollback plan are understood.

## Evidence to retain

Operational evidence should include:

- version and platform;
- command or action class without secrets;
- scope and budgets;
- timestamps and outcome;
- revision or package identifiers;
- non-secret errors;
- backup/restore verification;
- reviewer and approval where required;
- linked issue.

## Planning boundary

This guide defines operations. [GitLab milestones](https://gitlab.com/adea-ai/ade/cortana/-/milestones) and [GitLab issues](https://gitlab.com/adea-ai/ade/cortana/-/issues) own current operational work, rollout decisions, owners, blockers, and acceptance status.
