# App Library add-on contract

Contract versions: `cortana.addon.v1` (packaging and lifecycle), `cortana.local-lane.v1` (lane
registry), and `cortana.memory-proposal.v1` (proposal flow). The decision is
[ADR 0010](../architecture/0010-app-library-add-on.md).

## Manifest

A `SignedAddonManifest` holds the manifest, a release `key_id`, and a base64 Ed25519 signature over
the ASCII SHA-256 digest of the manifest's canonical JSON. The template is
[`packaging/app-library/cortana.addon.json`](../../packaging/app-library/cortana.addon.json).

| Field                              | Rule                                                                 |
| ---------------------------------- | -------------------------------------------------------------------- |
| `entry_id`                         | `adea.addon.cortana`; compiled into the host, never catalog-supplied |
| `artifact_digest`                  | SHA-256 of the signed release artifact (filled by the release lane)  |
| `provider_contract_version`        | `cortana.provider.v1`                                                |
| `context_contract_version`         | `cortana.context.v1`                                                 |
| `memory_proposal_contract_version` | `cortana.memory-proposal.v1`                                         |
| `requested_permissions`            | unique; each must be approved by the owner at install                |
| `transports`                       | exactly `["direct_local"]`                                           |
| `install_kind` / `data_location`   | `managed-data-dir` / `addons/cortana`                                |
| `required`                         | `false`; the add-on never gates baseline readiness                   |

Verification order is fail-closed: structure (`manifest_invalid`, `transport_not_local`,
`incompatible`), then key trust (`untrusted_key`), then signature (`signature_invalid`). The
trusted key set comes from the host build, never from the catalog record.

### Release signing

The manifest digest is the lowercase hex SHA-256 of the manifest serialized as compact JSON in the
field order of the table above (`AddonManifest::digest`). The signature is base64 of the 64-byte
Ed25519 signature over that 64-character ASCII digest. `artifact_digest` is the lowercase hex
SHA-256 of the artifact bytes, and the host refuses an artifact that does not match it
(`VerifiedAddonManifest::verify_artifact`, `integrity_failure`).

The release key is `packaging/app-library/signing-key.json`: one `key_id` (`cortana-addon-2026`)
and its raw 32-byte Ed25519 public key in base64. The public key stays empty until the owner
publishes it; an empty or malformed key trusts nothing, so nothing can be signed or installed. The
`sign-addon-manifest` binary (`crates/core`) reads the PKCS#8 PEM private key from
`CORTANA_ADDON_SIGNING_KEY`, signs `AddonManifest::current(<version>, <artifact digest>)`, and
writes the manifest only after it verifies against the configured public key and the artifact.

Each release publishes, per platform, `cortana/<tag>/cortana-addon-<tag>-<platform>` (the
`cortana` runtime; `.exe` on Windows) and its signed manifest
`cortana/<tag>/cortana-addon-<tag>-<platform>.addon.json` under `https://adea.dev/releases/`.
Both are listed, with size and sha256, in `cortana/<tag>/release.json` and in each channel pointer
that names the tag; Adea's installer refuses any add-on file those documents do not list. The
template above is the unsigned shape; the release lane writes the signed copies.

Permissions: `context-read`, `memory-propose`, `memory-write-approved`, `loopback-service`,
`supervised-process`, `connector-egress`.

## Lifecycle

`install` (owner approves all permissions; same signed manifest is idempotent; a different one is
refused with `already_installed_different_version`) → `activate` (re-verifies the digest:
`integrity_failure` on mismatch) ↔ `deactivate` → `uninstall` (refused with `still_active` until
the supervisor has stopped the process; a corrupt record never blocks removal). Uninstall removes
`addons/cortana` and an empty `addons/` parent, and reports any residue; a non-empty residue list is
a certification failure.

The host may name its own pid in `CORTANA_ADDON_PARENT_PID` (a plain pid above 1; anything else
is ignored). `serve --addon-root` then stops itself once it is no longer that process's child: it
sends itself SIGTERM for the graceful shutdown and exits after 5 s if that has not finished. A
host that dies without stopping the add-on therefore never leaves it serving (Unix only).

Availability seen by consumers: `not_installed`, `installed`, `active`, `disabled`, `corrupt`.
Only `active` serves requests; every other state is the no-provider baseline.

## Local lane

`POST /v1/provider/local/context` accepts the Control Plane Cortana adapter request (`objective`,
`operationId?`, `transport: "http"`, `mappedProjectRef`, `scopeDigest`, `principalRef`,
`maximumTokens`, `deadline`, `includeEvidence`, `includeMemory`; unknown fields rejected) and
returns the adapter's bundle (`contractVersion: "1.0.0"`). `bundleDigest` is `sha256:` over the
canonical JSON (code-point sorted keys, no whitespace, absent optionals omitted) of every other
field; each slice carries `sha256:` of its content; `tokenCount` is the sum of slice token counts
and never exceeds `maximumTokens`. Evidence slices carry a citation; memory slices never do and use
`memory:<id>` source refs.

Authorization: the add-on is `active`; the listener is loopback; with a token policy the bearer
principal equals `principalRef`; the principal is active and bound to an active mapping whose
Cortana project equals `mappedProjectRef` and whose recorded consumer scope digest equals
`scopeDigest`; the principal holds `query` (and `memory` when memory is requested).

| Outcome        | HTTP | When                                                           |
| -------------- | ---: | -------------------------------------------------------------- |
| `unavailable`  |  503 | add-on absent, inactive, disabled, corrupt, or retrieval error |
| `incompatible` |  400 | non-loopback listener, non-`http` transport, malformed request |
| `unauthorized` |  403 | mapping, principal, project, or scope digest does not match    |
| `over_budget`  |  413 | `maximumTokens` below the smallest bundle (256)                |
| `insufficient` |  422 | neither evidence nor memory requested                          |
| `timed_out`    |  504 | deadline passed before or during retrieval                     |

A degraded retrieval returns 200 with `degraded: true`. Staleness is detected by the consumer's
revision pins (`corpusRevision`, `memoryRevision`, `embeddingVersion`, `retrievalVersion`).
Retrieval never mutates evidence, memory, the proposal ledger, or consumer state.

## Memory proposals

| Route                                                     | Effect                                 |
| --------------------------------------------------------- | -------------------------------------- |
| `POST /v1/provider/local/memory-proposals`                | submit (agent principal)               |
| `POST /v1/provider/local/memory-proposals/{id}/decision`  | Agent HQ decision (approver principal) |
| `POST /v1/provider/local/memory-proposals/{id}/apply`     | apply an approved proposal             |
| `POST /v1/provider/local/memory-proposals/{id}/reconcile` | resolve `reconciliation_required`      |
| `GET /v1/provider/local/memory-proposals/{id}`            | record plus `MemoryWriteEffect`        |
| `GET /v1/provider/local/memory-proposals`                 | Agent HQ review queue (approver only)  |

Bounds: title 256 B, content 8 KiB, provenance 4 KiB, expiry within 7 days, ACL a non-wildcard
subset of the principal's and mapping's ACL, 1,000 pending per project. The same idempotency key
with the same payload returns the existing record; a different payload is `idempotency_conflict`.

States: `pending_approval` → `approved` | `rejected` | `expired`; `approved` → `applied` |
`write_refused` | `reconciliation_required`; `reconciliation_required` → `applied` (effect landed)
| `approved` (effect confirmed absent) | unchanged (status unknown). `apply` on
`reconciliation_required` is refused; `apply` on `applied` returns the recorded effect without
writing. Decisions require a configured token policy and a bearer principal equal to
`approver_ref`, an `integration_admin` on the proposal's mapping that is not the proposer, and the
exact `proposal_digest`. Writes go through the canonical remember path with dedupe key
`memory-proposal:<idempotency_key>`, workspace scope, durable retention, and the proposal's ACL.
