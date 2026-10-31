# ADR 0010: Cortana Ships to Adea as an Opt-In App Library Add-On

- Status: Accepted (owner decision 2026-09-16, recorded from cortana#2336 and adea#478)
- Deciders: Cortana owner
- Related: [App Library add-on contract](../contracts/app-library-add-on.md),
  [ContextProvider contract](../contracts/context-provider.md),
  [memory contract](../contracts/memory.md), [ADR 0009](0009-native-memory-engines-deferred.md)

## Context

Memory management is not table stakes for an agent development environment. Adea agents must
work fully on the no-provider baseline: no Cortana process in the desktop bundle, no onboarding
prompt, and no Cortana dependency in Adea or Control Plane certification. Adea's App Library
(adea#425) already distributes first-party surfaces under a signed, digest-checked, fail-closed
activation contract. The certification lanes that used to sit in the adea M13 gate and the
Control Plane release gate moved to this repository when the track opened.

Each machine runs its own Local composition (a desktop, or the same composition on the user's VPS).
The hosted side holds only accounts, configuration, and relay brokering.

## Decision

1. **Distribution.** Cortana is the App Library entry `adea.addon.cortana`, described by a signed
   `cortana.addon.v1` manifest. Installing it is the opt-in. The owner approves every requested
   permission at install; activation re-verifies the signed digest against the install record.
2. **Placement.** The add-on installs into the owner-only data root at `addons/cortana`, never into
   the application bundle. The Cortana store, configuration, lane registry, and proposal ledger all
   live under that directory, so removal deletes one directory and leaves no residue.
3. **Transport.** The add-on serves `direct_local` only: loopback HTTP from the Cortana process to
   the co-located Control Plane on the same machine. There is no Runtime Gateway, broker hop, or
   cloud round trip. A Cortana server bound to a non-loopback listener refuses the lane.
4. **Context lane.** The co-located Control Plane's existing Cortana adapter reads
   `POST /v1/provider/local/context` and validates the bundle with its own rules; Cortana emits the
   adapter's `contractVersion: "1.0.0"` shape. One Agent HQ workspace maps to one approved Cortana
   project through an `ExternalWorkspaceMapping` and an agent principal.
5. **Memory writes.** Agents propose; Agent HQ (Octy) approves. A bounded `MemoryWriteProposal`
   becomes provider memory only after an approval that binds the exact proposal digest, from an
   `integration_admin` principal that is not the proposer, and only through an idempotent write
   keyed by the proposal's idempotency key. An unknown write outcome parks the proposal in
   `reconciliation_required` until the authoritative write status resolves it.
6. **Baseline.** Not installed, installed-but-inactive, disabled, and corrupt all resolve to an
   explicit `unavailable` outcome. Consumers keep running on the no-provider baseline.

## Consequences

- The lane and proposal routes exist only when `cortana serve --addon-root <data-root>` runs from an
  installed add-on; a standalone Cortana server is unchanged.
- The release lane signs one manifest per platform artifact with the dedicated add-on key
  `cortana-addon-2026` (`packaging/app-library/signing-key.json`) and publishes both beside the
  desktop release. Adea pins the contract versions in its compatibility matrix. The packaging
  template in `packaging/app-library/` is the unsigned shape with a placeholder digest.
- Uninstall deletes the owner's Cortana data with the add-on. The host offers `memory export` and
  `backup` before removal; nothing is kept behind.
- The candidate review queue (`memory_candidates`) stays Cortana's own review surface. The proposal
  ledger is the provider-boundary flow for consumer-approved writes; both write through the same
  canonical remember path.

## Certification

`tests/addon_certification.rs` carries the moved lanes: packaging, ContextProvider and
ContextBundle (checked against a port of the Control Plane adapter's validator), identity and scope,
local deployment, the failure matrix, provenance and non-mutation, and memory-write. Unit suites in
`crates/core/src/addon.rs`, `local_lane.rs`, and `memory_proposal.rs` cover the state machines.
