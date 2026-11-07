# ADR 0013: Restore incarnation fence for sync v1

Status: accepted for the supported restore path (`Store::restore`, `cortana restore`, Desktop restore)
Date: 2026-11-06
Relates to: ADR 0011 (v2 event protocol, still proposed), cortana #2768, issue #2742

## Context

Sync v1 numbers a device's journal with SQLite `AUTOINCREMENT` and acknowledges "everything up to
journal N" per peer. Both live in the SQLite image. A restore rolls that image back, so two things
go wrong, and local paired-store probes on the #2768 candidate reproduced both:

1. **Sender restore.** The restored sender issues journal IDs it already used. Receivers that
   recorded "I hold this object up to journal 2" treat the new journal 1 or 2 as a replay and
   silently skip the update.
2. **Receiver restore.** The sender had already been told the receiver holds journal N. The restored
   receiver does not, but the sender never resends it.

Per-object cursors and monotonic watermarks do not help: they are also inside the rolled-back image.
ADR 0011 specifies the full fix (signed events, an external rollback-resistant authority) but is a
new protocol that is not implemented. Until it is, `Store::restore` refused any snapshot or
destination with identity or sync history (interim hold in #2768). This ADR replaces that hold with
recovery for the one path the application controls.

## Decision

A restore is an event, so it generates the fence rather than reading one out of the image.

### Incarnation and generation

Each store has a random `sync.incarnation` (created on first export or import) naming its journal ID
space, and a `sync.generation` restore count (0 = never restored). Every sealed bundle payload now
carries a `fence` (`SyncFence`):

| field                                  | meaning                                                                                          |
| -------------------------------------- | ------------------------------------------------------------------------------------------------ |
| `incarnation`, `generation`            | the sender's journal ID space and restore count                                                  |
| `journal_high_water`                   | highest journal ID the sender ever issued (from `sqlite_sequence`)                               |
| `base_watermark`                       | the sender's acknowledged watermark for this receiver: "you already hold everything at or below" |
| `ack_for_peer`, `ack_peer_incarnation` | what the sender has imported from the receiver, and in which receiver incarnation                |

### Restore

`Store::restore` fences the private staged copy before it replaces the destination, so the new
incarnation lands atomically with the data: a fresh random incarnation, generation = max(source,
destination) + 1, and every peer's `acked_watermark` reset to 0 (no peer has acknowledged anything
in the new incarnation). Imported watermarks and per-object cursors are kept; they describe what the
backup really holds. The next export therefore sends each peer the latest state of every object.

Restore stays refused (before any file is touched) when the snapshot or destination has partial
identity, sync history without an identity, or when a destination holding this device's identity
would be replaced by a snapshot that is not this device's own: that would erase its keys or clone
another device that may still be running.

### Import

`sync_import_bundle` decides before applying anything, in one transaction:

- **Same incarnation.** Normal incremental import, after checking every entry against what this
  device provably received from that incarnation. A per-object cursor only says a later version
  arrived; it does not prove an earlier ID carried the content now claimed. So each received entry's
  digest is also kept by journal ID (`sync_peer_receipts`), and an older entry counts as received
  only when that ID and digest match or the local journal holds the same version.
  - an entry that reuses a received journal ID for different content, or a `journal_high_water`
    below what we already imported together with any entry not provably received, cannot be told
    apart from a rollback outside the fence (a copied database file writing different content at an
    earlier ID). Apply nothing, move no watermark or ack, and keep the decoded bundle in
    `sync_quarantine` for the owner (`sync-bundle quarantine`).
  - a `journal_high_water` below what we already imported where every entry is provably received is
    a replayed bundle (#2742): a no-op that reports `stale_replay`. Its watermark, base and ack are
    stale and move nothing. A hard error here would leave the bundle at the relay and stall every
    later pull.
  - in a bundle that is otherwise current, an entry older than a received version of the same object
    is never applied; it is acknowledged when provably received and otherwise kept in quarantine
    (`quarantined_entries`) while the rest of the bundle applies. A bundle superseded in transit
    therefore lands in quarantine rather than being dropped: v1 cannot tell it from divergent content.
- **Retired incarnation.** A fence whose generation is below the peer's current generation was
  queued before the peer's restore. Do not reopen that incarnation: leave its cursors, watermark
  and ack alone, and reconcile its entries as recovery candidates. A version we already held is old
  history and acknowledged; any other difference goes through the conflict queue, so a version the
  restore lost is preserved even when the restored peer later wrote a newer one.
- **New incarnation (peer restored).** Delete that peer's per-object cursors, reset its imported
  watermark, and reconcile its snapshot as a _recovery_: for entries up to the high water it had
  when we noticed, if the same device authored both versions and ours is newer, keep ours quietly
  (it replays a version the peer lost); otherwise resolve by recency like any concurrent edit and
  preserve the loser in the conflict queue. Nothing is silently overwritten.
- **First incarnation we see, generation 0, from a peer we knew only from before fencing.** Adopt it
  and keep the pre-fencing cursors; its IDs continue. A new incarnation with generation > 0 is never
  adopted this way, so restoring an old (even pre-fencing) backup is always detected.
- **Gap.** If `base_watermark` exceeds our imported watermark the sender believes we hold IDs we do
  not (we were restored, or a bundle was lost). Apply nothing, do not advance, set `needs_resync`.
  Our next bundle carries our new incarnation and real watermark.
- **Acknowledgement.** The sender's ack counts only when `ack_peer_incarnation` names our current
  incarnation. When the peer was restored it is the authority on what it still holds, so it may lower
  our recorded ack; otherwise acks only advance. This is what makes a restored peer's loss resend.

After our own restore, a peer handing back changes this device authored and lost is the same
author's history: newer catches us up, older is stale. It is not raised as a conflict with ourselves.

### Compatibility

Bundles without a fence (older binaries) still apply through `sync_import_entries`, except from a
peer that has ever sent a fence (no downgrade across a restore). The unfenced
`sync_export_entries` refuses to run on a restored store. Old receivers ignore the extra payload key.

## What this does not cover

- Raw file replacement, older binaries restoring a store, or restoring the same snapshot onto two
  machines with the same device identity (each gets its own incarnation, so peers keep resetting
  cursors and surface conflicts instead of losing data, but identity cloning itself is not fixed).
- External relay queues holding bundles from before a restore are handled as a retired incarnation
  (above) only once the receiver has recorded the peer's generation, which every fenced import
  since this change does. A receiver that last imported from the peer before upgrading treats the
  first old-incarnation bundle like a restore; it still preserves differences as conflicts.
- The v2 guarantees of ADR 0011 (signed events, causal parents, rollback-resistant authority). This
  fence needs no external state and is correct only when the restore goes through `Store::restore`.
  The high-water check catches some rollbacks outside it, not all.

## Consequences

- After a restore the next push to each peer is a full latest-state export, and each peer's first
  bundle back carries the same. Large stores resend everything once.
- `sync-bundle status` reports the incarnation, restore generation, per-peer incarnation and whether
  a peer is mid-recovery. `sync-bundle pull` prints when a peer was restored or when this device
  needs to push so the peer resends.
- Conflicts created by recovery use the existing queue and resolve with `sync-bundle resolve`.
