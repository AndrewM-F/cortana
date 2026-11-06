# ADR 0012: Preserve and add a Google source during account migration

Status: proposed; not implemented
Date: 2026-11-05
Deciders: Cortana owner; implementation and security review required

## Context

The connector cache is disposable and may be missing even when canonical documents exist. A
cache-scope check therefore cannot establish which account owns existing documents. The runner
normalizes each document to the configured canonical source, and document identity uses that source
and the provider ID without the project. A new account using the same source can overwrite a
matching ID; full-source reconciliation can also delete prior records absent from its snapshot.
Disabling reconciliation alone does not prevent the overwrite.

Configured source names select cache directories, while the optional `source` alias selects the
canonical namespace. Names are globally unique in configuration, but canonical aliases are currently
validated per project. Calendar's initial listing uses a moving five-year cutoff and cannot prove
complete historical coverage. Drive can produce a metadata-only marker when content is unavailable.

## Proposed decision

Offer **preserve and add** as a separate source, not an automatic rebind. Allocate and durably reserve
a fresh source name, canonical namespace and private cache namespace. Check configured aliases and
historical canonical records across all projects before reservation; never copy an old cache or
infer ownership from its absence. Preserve the existing source, records and ACLs. The owner chooses
the new workspace and ACL and may separately disable the old source. The UI and CLI show both source
identities and explain that older data remains, duplicate search results are possible, and disabling
a source does not delete its indexed records.

Before any production use, implement a durable canonical source-binding record containing namespace,
source name, project, connector kind, versioned account and scope evidence, and state such as
`active`, `legacy_unknown` or `retired`. Retain namespace reservations after removal. Existing rows
with no trustworthy binding, including after cache loss or restore, remain `legacy_unknown`; existing
cross-project alias sharing is ambiguous and is not silently reinterpreted. The migration adds no
required document column. A separately reviewed schema may be needed for coverage-scoped deletion.

The runner must compare the durable binding before **any** upsert or reconciliation, including
bounded and no-reconcile runs, and fail closed on unknown or changed scope. The check and writes must
be fenced against concurrent source/configuration changes. The same ownership fence applies at the
canonical store boundary to every writer, including direct ingest and pre-embedded import,
replication, database or source migration, scheduled jobs and alternate binaries. A caller without
valid binding authority cannot bypass it by avoiding the connector runner. Explicit adoption,
replacement and replication need separate, reviewed authorization and conflict contracts.

A new empty namespace may be bound only after authenticated scope evidence and complete preflight
for the **declared coverage** succeed; bounded coverage is not proof of all provider history. A
crash must not leave partially applied data attributed to a different binding. An old client that
ignores this binding cannot be made safe merely by adding a table; require all writers to be stopped
or upgraded, or enforce an independently reviewed cross-version writer fence. This proposal does
not claim protection against older binaries or multi-device restore/replay.

Restoring an older canonical database can roll back both bindings and retired namespace reservations.
Before writes resume, either compare them against an independently retained rollback-resistant
freshness witness or freeze source writes and perform an explicit owner-led reconciliation of
configuration, bindings and existing records. Missing, stale or unprovable evidence stays frozen;
do not infer safety from an empty restored table. The witness and post-restore recovery mechanism
are implementation gates and are not provided by this ADR.
The supported restore operation must establish that freeze durably before replacement and keep it
across crashes until reconciliation completes. A marker stored only in the database being replaced
is insufficient. Direct out-of-band database replacement cannot be detected reliably without an
independent witness; it is unsupported until detection or an enforceable default freeze exists.

## Session and snapshot evidence

Introduce an opt-in, versioned protocol for first-party Google connectors. Its private control
record or sidecar must identify the source, project, account evidence, query and coverage of the
same immutable session that produced the snapshot. Verify subprocess success, the complete bounded
spool, and exactly one supported control record before processing any document. The control record
is an assertion by the connector, not authentication by itself: production must establish a trusted
producer and private, integrity-protected channel and independently validate the provider subject
and the assertion's relationship to the fetching session. Missing, malformed, inconsistent,
untrusted or unsupported evidence fails closed; do not infer identity from stderr, file names,
client IDs or a second credential-file read. Preserve the existing document-only contract for
external connectors without permitting a protected source to silently fall back to it.

Where available, use a validated stable provider subject with its issuer and required audience;
credential or access-token fingerprints are conservative cache-scope evidence, not proof of account
ownership. If a subject cannot be established, do not automatically adopt legacy data. The exact
provider scopes, identity verification, token refresh and credential-file replacement contract are
implementation gates; no live-account verification is claimed here. Account identifiers and
credentials must not appear in logs, public reports or source names.

## Coverage and content

Treat the Calendar window and query as explicit coverage. The initial preserve-and-add path is
additive: retain records not seen in the bounded listing, including events outside its coverage,
and report that automatic deletion is not established. Implement a full additive listing distinct
from the current `--no-reconcile` path, which also applies a document cap. Future scoped deletion
requires durable coverage/membership evidence and tested semantics for moved, cancelled and
recurring events; it must not infer deletion from a moving cutoff or unavailable history.

On a strict Drive rebuild, an unexpected download or extraction failure without a trustworthy
same-scope cached body fails the source before successful snapshot publication. Do not replace an
indexed body with an unavailable-content marker because of that failure. Successfully determined
empty or unsupported content remains a separate explicit product policy. A staged cache reset may
preserve the old cache on failure, but it is not canonical account binding and cannot authorize
reconciliation or same-ID overwrites across accounts.

## User-visible transition and alternatives

1. Detect unknown, changed or unprovable account or coverage and pause the affected source before
   document writes. Explain that the old index and its ACL remain in place.
2. Present a reviewable plan for a fresh source namespace, workspace, ACL, account indicator and
   bounded coverage. The owner confirms creation; no credentials are displayed or exported.
3. Create the reservation and configuration safely, then run the versioned preflight and additive
   ingestion. Interrupted setup must be resumable without reusing another source's namespace.
4. Report both sources and any blocked content. Retiring, adopting or deleting old data is a separate
   explicit operation; it is not implied by adding the new source.

An owner may later request same-source adoption or replacement, but legacy ownership cannot be
proven from source IDs alone. Such a flow requires a separate design for conflict review, backup,
coverage, recovery and explicit destructive confirmation. Preserving old records can consume space
and create duplicates; it favors recoverability over automatic cleanup.

## Acceptance gates

- Synthetic tests cover cache loss, unbound legacy data, cross-project alias and overlapping account
  IDs, identical account scope, changed credentials, interrupted reservation and concurrent writers.
- Every canonical write entry point enforces the same binding authority. Restore tests roll back
  reservations and confirm that writes stay frozen until an independent witness or explicit
  reconciliation establishes the current state; older clients are rejected or operationally
  stopped by the chosen, tested deployment fence.
- The runner rejects absent, duplicated, mismatched or forged/malformed control records before any
  upsert; a private record alone does not authenticate a provider or producer. Bounded and no-cache
  paths use the same binding fence. Tests exercise a token replacement between session creation
  and fetch, token refresh, and mixed-version behavior.
- Calendar tests cover before/inside/outside window, pagination, moved/cancelled events, recurring
  series and explicit coverage changes. No absent out-of-window record is deleted implicitly.
- Drive tests cover cache loss, unavailable content, retries, marker policy and failed snapshots;
  a failed source cannot overwrite or reconcile canonical records.
- Independent security, restore, credential, compatibility and multi-device review precedes any
  production claim. This ADR is a proposal, not an implementation or an authorization to migrate.
