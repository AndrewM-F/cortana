# ADR 0011: Versioned sync replay fencing and recovery

Status: proposed
Date: 2026-11-04
Deciders: Cortana owner; independent security review required before implementation

## Context

The v1 format (`cortana.sync.bundle.v1`) signs the sender, target, header and ciphertext and
encrypts to one target device. Payload entries carry `origin_device`, per-object `revision`, and a
sender-local `journal_id`; the header carries a peer watermark. These fields authenticate bytes,
but do not identify a unique immutable event across restore or prove that the event is current. A
previously valid v1 bundle can therefore replace newer state when replayed. PR #2723 documents why
filtering by watermark would lose recoverable data after sender or receiver restore. Issue #2742
records a local reproducer on `fe524b5b5ba425c59f134b9db762d1794776cb6c`; it is not evidence of a
production incident.

Identity and trust state currently live in the SQLite metadata registry. Adopted devices hold their
own device credential and public trust view, but no account root secret. A counter or trust
generation stored only in that database rolls back with a database backup. ADR 0003 designates the
owner primary as canonical writer. ADR 0008 specifies an owner-operated blind relay with a 14-day
default expiry and bounded mailboxes. This proposal preserves those boundaries and does not promise
indefinite relay retention.

## Decision

Propose a new, explicitly versioned event protocol. This ADR changes no current schema or runtime;
it defines the design and acceptance contract for a later implementation.

### Authored event identity and causality

Each v2 change is an immutable event. Its canonical signed bytes include account ID, origin device
ID, incarnation ID, key version, monotonically increasing per-device stream sequence, previous
stream-event digest, stable event ID, object identity, operation, causal parent event IDs, and
payload or tombstone digest. The origin device signs the event. The exact canonical encoding and
signature domains remain implementation gates.

The origin, event ID, causal parents, payload digest, and signature do not change when forwarded.
A relay wrapper may name the immediate sender/recipient but cannot replace authorship. A receiver
requires referenced causal parent events before applying a descendant. Concurrent branches remain
separate owner-review candidates; the model's canonical projection must be deterministic and retain
all heads, independent of arrival order.

Stream-predecessor and explicit-parent links both establish causality, including their transitive
ancestors across different objects and origins. An object event supersedes every existing head for
that object in its authenticated causal ancestry, including when intervening events concern other
objects; only heads with no ancestor relationship remain concurrent. Checkpoints and compaction
must retain sufficient authenticated ancestry evidence to decide this before discarding history.
The production representation, bounded traversal and proof format remain implementation gates;
the test model walks its retained symbolic history and does not establish their scalability.

Per-device sequence numbers continue across incarnations. A restored sender cannot resume from
SQLite. A valid transition binds the old incarnation's final sequence and exact stream-head digest,
the new incarnation/key, and the next sequence. The old key is accepted only for the declared
history through that signed head. New-incarnation events wait behind missing earlier events, so a
delayed old event cannot overwrite a later event.

### Freshness authority and restore fence

The account authority must retain, outside the Cortana SQLite backup, a rollback-resistant trust
epoch, per-device sequence high-water, the exact authenticated stream-head digest at that high-water,
and enough signed checkpoint/history metadata to prove it. An increment-only counter or a
non-exportable signing key without rollback-resistant state and a head digest is insufficient. The
current SQLite identity registry is not a freshness witness.

The owner primary issues signed trust manifests and incarnation/key transitions. A restored
secondary cannot authorize its own incarnation from its restored registry: it must contact the
current primary/account authority or complete an explicit owner recovery ceremony that proves the
current external checkpoint. Until then, local use may continue, but sync and v2 sequence allocation
pause. The primary compares the restored database sequence/head with the external checkpoint and
recovers the complete missing history from a peer, relay, or owner-held backup before issuing a new
incarnation. If the authority or history is unavailable, remain paused and preserve candidate
states for owner resolution. A non-exportable platform key qualifies only if its associated
monotonic state cannot roll back with the application backup; the cross-platform mechanism is an
implementation gate. If every independent witness and current peer is lost or rolled back, replay
freshness cannot be proven; require an owner trust reset and manual reconciliation.

A restored receiver compares its database frontier and head digest with its independently retained
receive checkpoint and enters `reconciliation_required` on mismatch. It applies no bundle and
advances no acknowledgement until it authenticates the current trust manifest and rebuilds from a
complete signed snapshot plus event history through the checkpoint. Restored values that differ
from the rebuilt state remain recovery candidates. A matching old receipt alone never proves that
restored canonical data contains that event.

### Crash boundary between SQLite and the freshness anchor

The SQLite transaction and external anti-rollback state cannot commit atomically. The implementation
must use a durable write-ahead intent containing the authenticated event and expected previous/next
checkpoint: persist the intent without exposing the canonical mutation, compare-and-set the external
checkpoint, then atomically apply the event, record its receipt, clear the intent, and advance the
acknowledgement. Recovery handles both split states. If the external marker is ahead of SQLite,
rebuild from the exact signed history through that marker; if SQLite has a verified committed event
ahead of the marker, verify its intent/signature/chain and advance the marker idempotently. Until the
two sides match, pause inbound apply and acknowledgement. If the write-ahead intent is absent because
a backup rolled SQLite back, recover the exact event from a peer/relay or fail closed for owner
resolution. No partial canonical mutation becomes acknowledged.

Root and device key lifecycle transitions are authorized by the account root/owner, not by the old
device key alone. Device-key rotation binds old/new versions, incarnation, cutover sequence/head,
the new public key, and proof of possession of the new private key. Revocation blocks new events and
either specifies an authenticated final drain head or quarantines pending history. Root rotation
chains from the prior root. Adopted devices have `sealed_root_secret: None`, so the primary must
explicitly provision each device's new trust view and required purpose-key material in an
owner-authorized envelope bound to its active agreement key, key version, and trust epoch. Do not
copy the root secret to adopted devices; offline devices remain paused until provisioning completes.

### Ordered receipt and atomic apply

For each origin, a receiver stores the contiguous committed sequence and digest, receipt identity
per sequence, and a durable pending inbox for gaps. It checks the current manifest, origin
signature, key/incarnation bounds, event identity, predecessor digest, and causal parents before
apply.

- Applying a contiguous event, recording its receipt, advancing the frontier, and advancing its
  acknowledgement occur in one database transaction.
- An identical committed event is idempotent. The same sequence with a different event identity is
  equivocation: quarantine it and stop that origin stream.
- A future sequence or an event with missing causal parents is durably staged without canonical
  mutation or acknowledgement beyond the contiguous frontier. Request the missing history.
- A malformed, unauthenticated, unauthorized, or chain-inconsistent batch commits none of its
  canonical changes or receipts.
- Pending inbox and quarantine use explicit byte/entry budgets. At capacity, pause inbound apply,
  return backpressure, and do not acknowledge or silently evict data. Owner export/disposition is
  required before accepting more. Concrete production limits are a measurement gate.
- A missing retired prefix can exceed the pending inbox budget: its complete chain must reach the
  signed final head before any of it is applied, so retrying the next event alone cannot free space.
  An owner recovery flow must preserve pending bytes and obtain and verify the complete chain and
  its causal dependencies against that head before applying it. It must define bounded durable
  staging, crash recovery, and capacity handling; if sufficient storage or history is unavailable,
  keep the stream paused without acknowledgement and request owner disposition. The model only
  demonstrates this backpressure case; it does not implement the recovery flow.
- Compaction removes event payload history only after every required peer has a durable checkpoint
  that still proves identity and order. A scalar watermark alone is insufficient.

### v1, queued bundles, and mixed versions

V1 proves key possession and bundle integrity, not freshness or event identity. A v2 receiver never
auto-applies v1 into canonical state. It validates/decrypts where possible and quarantines the
original bytes plus decoded candidate payload, sender/key identity, time, watermark, and reason.
Quarantine does not advance an acknowledgement or delete the relay copy. An owner-visible recovery
flow may preserve and compare conflicting values and tombstones for explicit salvage; that salvage
is not labelled cryptographically fresh.

Current `rotate_device` replaces the recipient's X25519 agreement key and retains only retired
signing public keys. A queued v1 bundle addressed to the retired agreement key may therefore be
impossible to decrypt. Before rotating a recipient key, migration must decrypt/copy queued v1
bundles into quarantine, retain the old agreement secret in an owner-protected recovery vault for
the compatibility window, or mark the ciphertext undecipherable and require an owner-held
pre-rotation credential/backup or explicit unrecoverable disposition. Preserving ciphertext does
not make its payload recoverable.

An old queued v2 bundle is accepted only when its origin key/incarnation and sequence fall within a
signed drain history whose digest chain reaches the declared final head. Otherwise quarantine it.
ADR 0008's relay expires bundles after its configured period (14 days by default) and may sweep
over-quota bundles; this ADR does not silently override that policy. Before activation, inventory
and drain/export the existing queue within the configured bounds. If relay expiry or eviction
occurs first, report the missing history and require owner disposition. Longer retention needs an
explicit owner decision and an ADR 0008 policy change.

The minimum accepted protocol version is authenticated in the trust transition. V2 never silently
downgrades a peer. V1-only peers remain paused until upgrade or explicit recovery; old relay bundles
and exports are inventoried before cutover. The relay remains ciphertext-only and does not decide
freshness or order.

## Options considered

### Keep watermark/revision ordering and add monotonic comparisons

Small change, but restored identities reuse state and watermarks do not prove complete history.
Reject: either stale content can apply or recoverable earlier pages can be skipped.

### Add sequence/incarnation only inside SQLite

Deterministic before restore, but the backup rolls back the sequence, incarnation, and trust epoch.
Reject as a restore fence.

### Central online sequencing service

Can serialize transitions but adds a hosted dependency, conflicts with ADR 0008's owner-operated
local relay, and prevents offline sync. Reject for current scope.

### Immutable signed events plus external freshness, gap-safe receipt, and quarantine

Proposed direction. It provides an explicit recovery boundary and testable model, at the cost of an
external anti-rollback authority, bounded durable recovery state, and a mixed-version migration.

## Consequences

- [ADR 0013](0013-v1-restore-incarnation-fence.md) fences restores that go through the supported
  restore path in v1. It needs no external authority and does not replace this proposal: raw file
  restores and the signed-event guarantees remain with v2.
- This proposal does not fix #2742. A runtime implementation, migration, recovery UX, relay
  integration, cryptographic review, and restore evidence are still required.
- Offline or stale freshness authority pauses sync. Durable pending/quarantine storage requires
  owner inspection, retry, export, and cleanup; capacity pressure is visible and backpressures peers.
- V1 payloads may be undecipherable after recipient key rotation or relay expiry. Such cases require
  explicit owner disposition; the proposal makes no claim of indefinite recoverability.
- The relay stays unable to prove event freshness. Endpoints own trust, order, restore, and apply.

## Acceptance criteria for implementation

1. Old signed event content and tombstones never replace a later same-origin event; exact duplicates
   are idempotent.
2. Gaps, out-of-order events, missing causal parents, cross-origin descendants, relays, and
   concurrent branches are deterministic; concurrent candidates remain preserved.
3. Sender restore checks an external sequence and head digest, recovers or explicitly quarantines
   missing history, and cannot allocate a new incarnation offline without authority.
4. Receiver restore rebuilds acknowledged data before resuming and preserves differing local values
   as recovery candidates.
5. V1 equal-watermark histories are quarantined without mutation or acknowledgement; decrypted
   candidates are inspectable, while undecryptable payloads are explicitly marked unrecoverable.
6. Rotation, revocation, root-chain provisioning, downgrade prevention, and mixed-version migration
   have implementation tests and independent review.
7. Real signatures, anti-rollback storage, external-marker-ahead and database-ahead crash recovery,
   backup/restore, relay expiry and quota behavior, and multi-device acceptance receive separate
   evidence. The accompanying model does not prove those properties.

## Action items

1. [ ] Choose and independently review cross-platform rollback-resistant authority storage.
2. [ ] Specify v2 canonical encoding, causal parent rules, signature/key-transition chain, and
       checkpoint retention.
3. [ ] Design bounded v1 quarantine and owner recovery without changing live v1 behavior yet.
4. [ ] Resolve ADR 0008 relay expiry/quota policy for any migration longer than the configured
       retention window.
5. [ ] Implement behind an explicit version gate; run restore, relay, mixed-version, key lifecycle,
       and independent cryptographic review before claiming #2742 fixed.
