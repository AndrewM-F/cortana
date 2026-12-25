//! Test-only, deterministic model for the proposed ADR-008.
//!
//! This is not Cortana's sync engine. IDs and signatures are symbolic, authentication is modeled
//! by booleans, and no cryptography, SQLite transaction, relay, OS key store, or backup format is
//! exercised. The external freshness anchors are separate from restorable DB snapshots so the
//! model can test required behavior under that explicit assumption.

use std::collections::{BTreeMap, BTreeSet};

const MAX_QUARANTINE_ENTRIES: usize = 3;
const MAX_QUARANTINE_BYTES: usize = 2_048;
const MAX_PENDING_EVENTS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
struct EventRef {
    origin: String,
    sequence: u64,
    event_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Event {
    origin: String,
    incarnation: u64,
    key_version: u32,
    sequence: u64,
    previous_event_id: Option<String>,
    causal_parents: Vec<EventRef>,
    object_id: String,
    value: Option<String>,
    event_id: String,
    authenticated_like: bool,
}

impl Event {
    fn new(
        origin: &str,
        incarnation: u64,
        key_version: u32,
        sequence: u64,
        previous_event_id: Option<&str>,
        object_id: &str,
        value: Option<&str>,
    ) -> Self {
        let mut event = Self {
            origin: origin.to_owned(),
            incarnation,
            key_version,
            sequence,
            previous_event_id: previous_event_id.map(str::to_owned),
            causal_parents: Vec::new(),
            object_id: object_id.to_owned(),
            value: value.map(str::to_owned),
            event_id: String::new(),
            authenticated_like: true,
        };
        event.recompute_id();
        event
    }

    fn with_parent(mut self, parent: &Event) -> Self {
        self.causal_parents.push(EventRef {
            origin: parent.origin.clone(),
            sequence: parent.sequence,
            event_id: parent.event_id.clone(),
        });
        self.recompute_id();
        self
    }

    fn recompute_id(&mut self) {
        let parent_ids = self
            .causal_parents
            .iter()
            .map(|parent| format!("{}:{}:{}", parent.origin, parent.sequence, parent.event_id))
            .collect::<Vec<_>>();
        self.event_id = format!(
            "model-event|{}|{}|{}|{}|{}|{}|{:?}|{:?}",
            self.origin,
            self.incarnation,
            self.key_version,
            self.sequence,
            self.previous_event_id.as_deref().unwrap_or("genesis"),
            self.object_id,
            self.value,
            parent_ids
        );
    }

    fn id_is_canonical(&self) -> bool {
        let mut copy = self.clone();
        copy.recompute_id();
        copy.event_id == self.event_id
    }

    fn raw(&self) -> String {
        format!("signed-like<{self:?}>")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RetiredKey {
    key_version: u32,
    final_sequence: u64,
    final_event_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DeviceGrant {
    current_incarnation: u64,
    current_key_version: u32,
    current_from_sequence: u64,
    active: bool,
    retired: BTreeMap<u64, RetiredKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrustManifest {
    epoch: u64,
    previous_epoch: Option<u64>,
    authenticated_like: bool,
    devices: BTreeMap<String, DeviceGrant>,
    checkpoints: BTreeMap<String, (u64, String)>,
}

impl TrustManifest {
    fn one_device(epoch: u64, device: &str) -> Self {
        Self {
            epoch,
            previous_epoch: epoch.checked_sub(1),
            authenticated_like: true,
            devices: BTreeMap::from([(
                device.to_owned(),
                DeviceGrant {
                    current_incarnation: 1,
                    current_key_version: 1,
                    current_from_sequence: 1,
                    active: true,
                    retired: BTreeMap::new(),
                },
            )]),
            checkpoints: BTreeMap::new(),
        }
    }

    fn digest(&self) -> String {
        // Deterministic symbolic digest only. This is not a cryptographic hash.
        format!(
            "model-manifest|{}|{:?}|{:?}|{:?}",
            self.epoch, self.previous_epoch, self.devices, self.checkpoints
        )
    }

    fn authorizes(&self, event: &Event) -> bool {
        let Some(grant) = self.devices.get(&event.origin) else {
            return false;
        };
        if grant.active
            && event.incarnation == grant.current_incarnation
            && event.key_version == grant.current_key_version
            && event.sequence >= grant.current_from_sequence
        {
            return true;
        }
        let Some(retired) = grant.retired.get(&event.incarnation) else {
            return false;
        };
        retired.key_version == event.key_version
            && event.sequence <= retired.final_sequence
            && (event.sequence != retired.final_sequence
                || event.event_id == retired.final_event_id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct StreamState {
    frontier: u64,
    last_event_id: Option<String>,
    seen: BTreeMap<u64, String>,
    pending: BTreeMap<u64, Event>,
    stopped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParentStatus {
    Ready,
    Missing,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RetiredDrain {
    Ready(Vec<Event>),
    Missing,
    OutOfRange(Event),
    Invalid(Event),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ObjectHeads(BTreeMap<String, Option<String>>);

impl ObjectHeads {
    fn projected_value(&self) -> Option<String> {
        self.0.values().next_back().cloned().flatten()
    }

    fn candidates(&self) -> Vec<(String, Option<String>)> {
        self.0
            .iter()
            .map(|(event_id, value)| (event_id.clone(), value.clone()))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecoveryCandidate {
    object_id: String,
    restored_heads: Vec<(String, Option<String>)>,
    rebuilt_heads: Vec<(String, Option<String>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct QuarantineRecord {
    raw: String,
    reason: &'static str,
    sender: Option<String>,
    key_version: Option<u32>,
    watermark: Option<u64>,
    candidate: Option<(String, Option<String>)>,
}

#[derive(Clone, Debug)]
struct ReceiverDb {
    trust: TrustManifest,
    streams: BTreeMap<String, StreamState>,
    events: BTreeMap<String, Event>,
    events_by_sequence: BTreeMap<(String, u64), String>,
    applied_order: Vec<String>,
    objects: BTreeMap<String, ObjectHeads>,
    legacy_acknowledged: BTreeMap<String, u64>,
    quarantine: Vec<QuarantineRecord>,
    recovery_candidates: Vec<RecoveryCandidate>,
}

/// Kept outside the restorable database. Real monotonic storage is not implemented here.
#[derive(Clone, Debug)]
struct ExternalAnchor {
    trust_epoch: u64,
    manifest_digest: String,
    heads: BTreeMap<String, (u64, String)>,
}

#[derive(Clone, Debug)]
struct Receiver {
    db: ReceiverDb,
    anchor: ExternalAnchor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    Installed,
    SameManifest,
    Applied,
    Duplicate,
    Gap { expected: u64 },
    WaitingForParents,
    Quarantined(&'static str),
    ReconciliationRequired,
    QuarantineFull,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LegacyBundle {
    sender: String,
    key_version: u32,
    watermark: u64,
    object_id: String,
    value: Option<String>,
    authenticated_like: bool,
    raw: String,
}

impl Receiver {
    fn new(trust: TrustManifest) -> Self {
        let digest = trust.digest();
        let trust_epoch = trust.epoch;
        Self {
            db: ReceiverDb {
                trust,
                streams: BTreeMap::new(),
                events: BTreeMap::new(),
                events_by_sequence: BTreeMap::new(),
                applied_order: Vec::new(),
                objects: BTreeMap::new(),
                legacy_acknowledged: BTreeMap::new(),
                quarantine: Vec::new(),
                recovery_candidates: Vec::new(),
            },
            anchor: ExternalAnchor {
                trust_epoch,
                manifest_digest: digest,
                heads: BTreeMap::new(),
            },
        }
    }

    fn reconciliation_required(&self) -> bool {
        if self.db.trust.epoch != self.anchor.trust_epoch
            || self.db.trust.digest() != self.anchor.manifest_digest
        {
            return true;
        }
        let devices = self
            .anchor
            .heads
            .keys()
            .chain(self.db.streams.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        devices.into_iter().any(|device| {
            let external = self.anchor.heads.get(&device);
            let stream = self.db.streams.get(&device);
            let db_head = stream.map_or((0, None), |state| {
                (state.frontier, state.last_event_id.as_deref())
            });
            match external {
                None => db_head.0 != 0,
                Some((sequence, event_id)) => {
                    db_head.0 != *sequence || db_head.1 != Some(event_id.as_str())
                }
            }
        })
    }

    fn install_manifest(&mut self, manifest: TrustManifest) -> Outcome {
        if !manifest.authenticated_like {
            return Outcome::Quarantined("trust transition authentication failed");
        }
        let digest = manifest.digest();
        if manifest.epoch < self.anchor.trust_epoch {
            return Outcome::Quarantined("trust epoch rollback");
        }
        if manifest.epoch == self.anchor.trust_epoch {
            if digest != self.anchor.manifest_digest {
                return Outcome::Quarantined("different manifest at same trust epoch");
            }
            self.db.trust = manifest;
            return Outcome::SameManifest;
        }
        if manifest.previous_epoch != Some(self.anchor.trust_epoch) {
            return Outcome::Quarantined("broken trust transition chain");
        }
        self.anchor.trust_epoch = manifest.epoch;
        self.anchor.manifest_digest = digest;
        self.db.trust = manifest;
        Outcome::Installed
    }

    fn receive_legacy(&mut self, bundle: LegacyBundle) -> Outcome {
        let reason = if bundle.authenticated_like {
            "v1 lacks authenticated event identity and freshness"
        } else {
            "v1 authentication failed"
        };
        self.quarantine(QuarantineRecord {
            raw: bundle.raw,
            reason,
            sender: Some(bundle.sender),
            key_version: Some(bundle.key_version),
            watermark: Some(bundle.watermark),
            candidate: Some((bundle.object_id, bundle.value)),
        })
    }

    fn receive_event(&mut self, event: Event) -> Outcome {
        if self.reconciliation_required() {
            return match self
                .quarantine_event(event, "receiver restore/checkpoint reconciliation required")
            {
                Outcome::QuarantineFull => Outcome::QuarantineFull,
                _ => Outcome::ReconciliationRequired,
            };
        }
        self.receive_event_inner(event)
    }

    fn receive_batch(&mut self, events: &[Event]) -> Outcome {
        if self.reconciliation_required() {
            return Outcome::ReconciliationRequired;
        }
        let mut staged = self.clone();
        for event in events {
            match staged.receive_event_inner(event.clone()) {
                Outcome::Quarantined(_) | Outcome::QuarantineFull => {
                    return self.quarantine(QuarantineRecord {
                        raw: format!("batch<{events:?}>"),
                        reason: "atomic batch rejected",
                        sender: None,
                        key_version: None,
                        watermark: None,
                        candidate: None,
                    });
                }
                Outcome::ReconciliationRequired => {
                    return Outcome::ReconciliationRequired;
                }
                Outcome::Installed
                | Outcome::SameManifest
                | Outcome::Applied
                | Outcome::Duplicate
                | Outcome::Gap { .. }
                | Outcome::WaitingForParents => {}
            }
        }
        *self = staged;
        Outcome::Applied
    }

    fn receive_event_inner(&mut self, event: Event) -> Outcome {
        if !event.authenticated_like || !event.id_is_canonical() {
            return self.quarantine_event(event, "event signature/identity check failed");
        }
        if !self.db.trust.authorizes(&event) {
            return self.quarantine_event(event, "origin key/incarnation is not authorized");
        }
        // Retry any staged history now that capacity or causal parents may have changed before
        // comparing this event with a pending event at the same sequence.
        self.drain_ready_pending();
        let origin = event.origin.clone();
        let (frontier, previous_event_id, stopped, seen_event_id) = {
            let stream = self.db.streams.entry(origin.clone()).or_default();
            (
                stream.frontier,
                stream.last_event_id.clone(),
                stream.stopped,
                stream.seen.get(&event.sequence).cloned(),
            )
        };
        if stopped {
            return self.quarantine_event(event, "origin stream is stopped");
        }
        if let Some(pending) = self
            .db
            .streams
            .get(&origin)
            .and_then(|stream| stream.pending.get(&event.sequence))
            .cloned()
            && pending.event_id != event.event_id
        {
            if self
                .retired_key(&pending)
                .is_some_and(|retired| pending.sequence > retired.final_sequence)
            {
                let sequence = pending.sequence;
                if !matches!(
                    self.quarantine_event(pending, "event exceeds signed retired history head",),
                    Outcome::Quarantined(_)
                ) {
                    // The old event cannot be discarded until quarantine accepts it. Keep both
                    // the sender's retry and pending bytes intact while capacity is full.
                    return Outcome::QuarantineFull;
                }
                self.db
                    .streams
                    .get_mut(&origin)
                    .unwrap()
                    .pending
                    .remove(&sequence);
                // Continue normal handling. If the retired prefix is still missing, the current
                // incarnation event is staged and reports that gap rather than false backpressure.
            } else {
                self.db.streams.get_mut(&origin).unwrap().stopped = true;
                return self.quarantine_event(event, "pending sequence equivocation");
            }
        }
        if event.sequence <= frontier {
            if seen_event_id.as_deref() == Some(event.event_id.as_str()) {
                return Outcome::Duplicate;
            }
            self.db.streams.get_mut(&origin).unwrap().stopped = true;
            return self.quarantine_event(event, "replay/sequence equivocation");
        }
        let expected = frontier + 1;
        let retired = self.retired_key(&event).is_some();
        let parent_status = self.parent_status(&event, &BTreeMap::new());
        if event.sequence > expected || retired || parent_status != ParentStatus::Ready {
            if parent_status == ParentStatus::Invalid {
                return self.quarantine_event(event, "causal parent identity mismatch");
            }
            return self.queue_pending_and_drain(event, expected);
        }
        if event.previous_event_id != previous_event_id {
            self.db.streams.get_mut(&origin).unwrap().stopped = true;
            return self.quarantine_event(event, "stream predecessor digest mismatch");
        }
        self.apply_event(event);
        self.drain_ready_pending();
        Outcome::Applied
    }

    fn queue_pending_and_drain(&mut self, event: Event, expected: u64) -> Outcome {
        let origin = event.origin.clone();
        let existing = self
            .db
            .streams
            .get(&origin)
            .and_then(|stream| stream.pending.get(&event.sequence))
            .cloned();
        if let Some(existing) = existing {
            if existing.event_id == event.event_id {
                return Outcome::Duplicate;
            }
            self.db.streams.entry(origin.clone()).or_default().stopped = true;
            return self.quarantine_event(event, "pending sequence equivocation");
        }
        let pending_count = self
            .db
            .streams
            .values()
            .map(|state| state.pending.len())
            .sum::<usize>();
        if pending_count >= MAX_PENDING_EVENTS {
            return Outcome::QuarantineFull;
        }
        let sequence = event.sequence;
        let event_id = event.event_id.clone();
        self.db
            .streams
            .entry(origin)
            .or_default()
            .pending
            .insert(event.sequence, event.clone());
        let waiting = if event.sequence > expected {
            Outcome::Gap { expected }
        } else {
            Outcome::WaitingForParents
        };
        self.drain_ready_pending();
        if self
            .db
            .streams
            .get(&event.origin)
            .is_some_and(|stream| stream.seen.get(&sequence) == Some(&event_id))
        {
            Outcome::Applied
        } else {
            waiting
        }
    }

    fn parent_status(&self, event: &Event, staged: &BTreeMap<String, Event>) -> ParentStatus {
        let mut missing = false;
        for parent_ref in &event.causal_parents {
            let parent = self
                .db
                .events
                .get(&parent_ref.event_id)
                .or_else(|| staged.get(&parent_ref.event_id));
            match parent {
                Some(parent)
                    if parent.origin == parent_ref.origin
                        && parent.sequence == parent_ref.sequence => {}
                Some(_) => return ParentStatus::Invalid,
                None => missing = true,
            }
        }
        if missing {
            ParentStatus::Missing
        } else {
            ParentStatus::Ready
        }
    }

    fn retired_key(&self, event: &Event) -> Option<RetiredKey> {
        self.db
            .trust
            .devices
            .get(&event.origin)?
            .retired
            .get(&event.incarnation)
            .cloned()
    }

    fn check_retired_drain(
        &self,
        origin: &str,
        start_sequence: u64,
        previous_event_id: Option<String>,
        incarnation: u64,
        retired: &RetiredKey,
    ) -> RetiredDrain {
        if start_sequence > retired.final_sequence {
            return self
                .db
                .streams
                .get(origin)
                .and_then(|stream| stream.pending.get(&start_sequence))
                .cloned()
                .map_or(RetiredDrain::Missing, RetiredDrain::OutOfRange);
        }
        let mut previous = previous_event_id;
        let mut staged = BTreeMap::<String, Event>::new();
        let mut history = Vec::new();
        for sequence in start_sequence..=retired.final_sequence {
            let event = self
                .db
                .streams
                .get(origin)
                .and_then(|stream| stream.pending.get(&sequence))
                .cloned();
            let Some(event) = event else {
                return RetiredDrain::Missing;
            };
            if event.origin != origin
                || event.incarnation != incarnation
                || event.key_version != retired.key_version
                || event.sequence != sequence
                || !event.authenticated_like
                || !event.id_is_canonical()
                || !self.db.trust.authorizes(&event)
                || event.previous_event_id != previous
            {
                return RetiredDrain::Invalid(event);
            }
            match self.parent_status(&event, &staged) {
                ParentStatus::Ready => {}
                ParentStatus::Missing => return RetiredDrain::Missing,
                ParentStatus::Invalid => return RetiredDrain::Invalid(event),
            }
            previous = Some(event.event_id.clone());
            staged.insert(event.event_id.clone(), event.clone());
            history.push(event);
        }
        if history.last().map(|event| event.event_id.as_str())
            != Some(retired.final_event_id.as_str())
        {
            return history
                .last()
                .cloned()
                .map_or(RetiredDrain::Missing, RetiredDrain::Invalid);
        }
        RetiredDrain::Ready(history)
    }

    fn drain_ready_pending(&mut self) {
        loop {
            let origins = self.db.streams.keys().cloned().collect::<Vec<_>>();
            let mut applied_any = false;
            for origin in origins {
                let Some(stream) = self.db.streams.get(&origin) else {
                    continue;
                };
                if stream.stopped {
                    continue;
                }
                let expected = stream.frontier + 1;
                let Some(event) = stream.pending.get(&expected).cloned() else {
                    continue;
                };
                if let Some(retired) = self.retired_key(&event) {
                    match self.check_retired_drain(
                        &origin,
                        expected,
                        stream.last_event_id.clone(),
                        event.incarnation,
                        &retired,
                    ) {
                        RetiredDrain::Ready(history) => {
                            let mut staged = self.clone();
                            for item in history {
                                staged
                                    .db
                                    .streams
                                    .get_mut(&origin)
                                    .unwrap()
                                    .pending
                                    .remove(&item.sequence);
                                staged.apply_event(item);
                            }
                            *self = staged;
                            applied_any = true;
                        }
                        RetiredDrain::Missing => {}
                        RetiredDrain::OutOfRange(bad_event) => {
                            let sequence = bad_event.sequence;
                            if matches!(
                                self.quarantine_event(
                                    bad_event,
                                    "event exceeds signed retired history head",
                                ),
                                Outcome::Quarantined(_)
                            ) {
                                self.db
                                    .streams
                                    .get_mut(&origin)
                                    .unwrap()
                                    .pending
                                    .remove(&sequence);
                                applied_any = true;
                            }
                            // If quarantine is full, retain the pending bytes and apply no later
                            // event at this sequence until an owner frees bounded capacity.
                        }
                        RetiredDrain::Invalid(bad_event) => {
                            self.db.streams.get_mut(&origin).unwrap().stopped = true;
                            // On capacity exhaustion, the event remains in the pending inbox and
                            // is not acknowledged or discarded.
                            let _ = self.quarantine_event(
                                bad_event,
                                "retired history does not reach signed head",
                            );
                        }
                    }
                    continue;
                }
                if self.parent_status(&event, &BTreeMap::new()) == ParentStatus::Missing {
                    continue;
                }
                if self.parent_status(&event, &BTreeMap::new()) == ParentStatus::Invalid
                    || !self.db.trust.authorizes(&event)
                    || !event.id_is_canonical()
                    || event.previous_event_id != stream.last_event_id
                {
                    self.db.streams.get_mut(&origin).unwrap().stopped = true;
                    let _ = self
                        .quarantine_event(event.clone(), "pending event failed chain/trust check");
                    continue;
                }
                self.db
                    .streams
                    .get_mut(&origin)
                    .unwrap()
                    .pending
                    .remove(&expected);
                self.apply_event(event);
                applied_any = true;
            }
            if !applied_any {
                break;
            }
        }
    }

    fn apply_event(&mut self, event: Event) {
        // Stream predecessors and explicit parents both establish causality.
        // Walk their authenticated, committed ancestry: an intervening event
        // for another object must not make an older object head concurrent.
        let mut pending = event
            .causal_parents
            .iter()
            .map(|parent| parent.event_id.clone())
            .collect::<Vec<_>>();
        if let Some(previous) = &event.previous_event_id {
            pending.push(previous.clone());
        }
        let mut ancestors = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !ancestors.insert(id.clone()) {
                continue;
            }
            if let Some(ancestor) = self.db.events.get(&id) {
                if let Some(previous) = &ancestor.previous_event_id {
                    pending.push(previous.clone());
                }
                pending.extend(
                    ancestor
                        .causal_parents
                        .iter()
                        .map(|parent| parent.event_id.clone()),
                );
            }
        }

        let heads = self.db.objects.entry(event.object_id.clone()).or_default();
        for ancestor in ancestors {
            heads.0.remove(&ancestor);
        }
        heads.0.insert(event.event_id.clone(), event.value.clone());

        let origin = event.origin.clone();
        let sequence = event.sequence;
        let event_id = event.event_id.clone();
        let stream = self.db.streams.entry(origin.clone()).or_default();
        stream.frontier = sequence;
        stream.last_event_id = Some(event_id.clone());
        stream.seen.insert(sequence, event_id.clone());
        self.db
            .events_by_sequence
            .insert((origin.clone(), sequence), event_id.clone());
        self.db.applied_order.push(event_id.clone());
        self.db.events.insert(event_id.clone(), event);
        self.anchor.heads.insert(origin, (sequence, event_id));
    }

    fn object_value(&self, object_id: &str) -> Option<String> {
        self.db
            .objects
            .get(object_id)
            .and_then(ObjectHeads::projected_value)
    }

    fn object_candidates(&self, object_id: &str) -> Vec<(String, Option<String>)> {
        self.db
            .objects
            .get(object_id)
            .map_or_else(Vec::new, ObjectHeads::candidates)
    }

    fn quarantine_event(&mut self, event: Event, reason: &'static str) -> Outcome {
        self.quarantine(QuarantineRecord {
            raw: event.raw(),
            reason,
            sender: Some(event.origin.clone()),
            key_version: Some(event.key_version),
            watermark: None,
            candidate: Some((event.object_id.clone(), event.value.clone())),
        })
    }

    fn quarantine(&mut self, record: QuarantineRecord) -> Outcome {
        let current_bytes = self
            .db
            .quarantine
            .iter()
            .map(|item| item.raw.len())
            .sum::<usize>();
        if self.db.quarantine.len() >= MAX_QUARANTINE_ENTRIES
            || current_bytes + record.raw.len() > MAX_QUARANTINE_BYTES
        {
            return Outcome::QuarantineFull;
        }
        let reason = record.reason;
        self.db.quarantine.push(record);
        Outcome::Quarantined(reason)
    }

    fn restore_database(&mut self, backup: &Self) {
        // The external anchor is intentionally not restored with this database snapshot.
        self.db = backup.db.clone();
    }

    fn reconcile_from_history(
        &mut self,
        current_manifest: TrustManifest,
        history: &[Event],
    ) -> bool {
        if !current_manifest.authenticated_like
            || current_manifest.epoch != self.anchor.trust_epoch
            || current_manifest.digest() != self.anchor.manifest_digest
        {
            return false;
        }
        let old_db = self.db.clone();
        let expected_heads = self.anchor.heads.clone();
        let mut rebuilt = Self::new(current_manifest);
        for event in history {
            if matches!(
                rebuilt.receive_event_inner(event.clone()),
                Outcome::Quarantined(_) | Outcome::QuarantineFull | Outcome::ReconciliationRequired
            ) {
                return false;
            }
        }
        rebuilt.drain_ready_pending();
        if rebuilt.anchor.heads != expected_heads {
            return false;
        }
        for (device, (sequence, event_id)) in &rebuilt.db.trust.checkpoints {
            let at_checkpoint = rebuilt
                .db
                .events_by_sequence
                .get(&(device.clone(), *sequence));
            if at_checkpoint != Some(event_id) {
                return false;
            }
        }
        let object_ids = old_db
            .objects
            .keys()
            .chain(rebuilt.db.objects.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        for object_id in object_ids {
            let old_heads = old_db
                .objects
                .get(&object_id)
                .map_or_else(Vec::new, ObjectHeads::candidates);
            let new_heads = rebuilt
                .db
                .objects
                .get(&object_id)
                .map_or_else(Vec::new, ObjectHeads::candidates);
            if old_heads != new_heads {
                rebuilt.db.recovery_candidates.push(RecoveryCandidate {
                    object_id,
                    restored_heads: old_heads,
                    rebuilt_heads: new_heads,
                });
            }
        }
        rebuilt.db.quarantine.extend(old_db.quarantine);
        rebuilt
            .db
            .recovery_candidates
            .extend(old_db.recovery_candidates);
        rebuilt.anchor = self.anchor.clone();
        self.db = rebuilt.db;
        true
    }

    fn advance_anchor_from_committed_database(&mut self) -> bool {
        if self.db.trust.digest() != self.anchor.manifest_digest
            || self.db.trust.epoch != self.anchor.trust_epoch
        {
            return false;
        }
        let mut verified_heads = self.anchor.heads.clone();
        let receipt_positions = self
            .db
            .applied_order
            .iter()
            .enumerate()
            .map(|(index, event_id)| (event_id.as_str(), index))
            .collect::<BTreeMap<_, _>>();
        for (origin, stream) in &self.db.streams {
            let (external_sequence, external_id) = verified_heads
                .get(origin)
                .cloned()
                .unwrap_or((0, String::new()));
            if stream.frontier < external_sequence {
                return false;
            }
            if external_sequence > 0 && stream.seen.get(&external_sequence) != Some(&external_id) {
                return false;
            }
            let mut previous = if external_sequence == 0 {
                None
            } else {
                Some(external_id)
            };
            for sequence in external_sequence + 1..=stream.frontier {
                let Some(event_id) = self.db.events_by_sequence.get(&(origin.clone(), sequence))
                else {
                    return false;
                };
                let Some(event) = self.db.events.get(event_id) else {
                    return false;
                };
                if !event.authenticated_like
                    || !event.id_is_canonical()
                    || !self.db.trust.authorizes(event)
                    || event.previous_event_id != previous
                    || self.parent_status(event, &BTreeMap::new()) != ParentStatus::Ready
                {
                    return false;
                }
                let Some(event_position) = receipt_positions.get(event_id.as_str()) else {
                    return false;
                };
                if event.causal_parents.iter().any(|parent| {
                    receipt_positions
                        .get(parent.event_id.as_str())
                        .is_none_or(|parent_position| parent_position >= event_position)
                }) {
                    return false;
                }
                previous = Some(event.event_id.clone());
            }
            if stream.frontier > external_sequence {
                let Some(head) = &stream.last_event_id else {
                    return false;
                };
                verified_heads.insert(origin.clone(), (stream.frontier, head.clone()));
            }
        }
        let devices = verified_heads
            .keys()
            .chain(self.db.streams.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        if devices.into_iter().any(|device| {
            let external = verified_heads.get(&device);
            let stream = self.db.streams.get(&device);
            let db_head = stream.map_or((0, None), |state| {
                (state.frontier, state.last_event_id.as_deref())
            });
            match external {
                None => db_head.0 != 0,
                Some((sequence, event_id)) => {
                    db_head.0 != *sequence || db_head.1 != Some(event_id.as_str())
                }
            }
        }) {
            return false;
        }
        self.anchor.heads = verified_heads;
        true
    }
}

#[derive(Clone, Debug)]
struct SenderEpochGrant {
    key_version: u32,
    first_sequence: u64,
    final_sequence: Option<u64>,
    final_event_id: Option<String>,
}

#[derive(Clone, Debug)]
struct SenderAnchor {
    device: String,
    incarnation: u64,
    key_version: u32,
    trust_epoch: u64,
    manifest_digest: String,
    high_water: u64,
    head_event_id: Option<String>,
    history_grants: BTreeMap<u64, SenderEpochGrant>,
}

#[derive(Clone, Debug)]
struct SenderDb {
    incarnation: u64,
    key_version: u32,
    trust_epoch: u64,
    manifest_digest: String,
    sequence: u64,
    head_event_id: Option<String>,
    events: Vec<Event>,
    pending_intent: Option<Event>,
}

#[derive(Clone, Debug)]
struct Sender {
    db: SenderDb,
    anchor: SenderAnchor,
}

impl Sender {
    fn new(device: &str) -> Self {
        let initial_manifest = TrustManifest::one_device(1, device);
        let manifest_digest = initial_manifest.digest();
        Self {
            db: SenderDb {
                incarnation: 1,
                key_version: 1,
                trust_epoch: 1,
                manifest_digest: manifest_digest.clone(),
                sequence: 0,
                head_event_id: None,
                events: Vec::new(),
                pending_intent: None,
            },
            anchor: SenderAnchor {
                device: device.to_owned(),
                incarnation: 1,
                key_version: 1,
                trust_epoch: 1,
                manifest_digest,
                high_water: 0,
                head_event_id: None,
                history_grants: BTreeMap::from([(
                    1,
                    SenderEpochGrant {
                        key_version: 1,
                        first_sequence: 1,
                        final_sequence: None,
                        final_event_id: None,
                    },
                )]),
            },
        }
    }

    fn ready(&self) -> bool {
        self.db.incarnation == self.anchor.incarnation
            && self.db.key_version == self.anchor.key_version
            && self.db.trust_epoch == self.anchor.trust_epoch
            && self.db.manifest_digest == self.anchor.manifest_digest
            && self.db.sequence == self.anchor.high_water
            && self.db.head_event_id == self.anchor.head_event_id
            && self.db.pending_intent.is_none()
    }

    fn append(&mut self, object_id: &str, value: Option<&str>) -> Option<Event> {
        let event = self.prepare_event(object_id, value)?;
        if !self.advance_anchor_for_intent() || !self.finalize_pending_intent() {
            return None;
        }
        Some(event)
    }

    fn prepare_event(&mut self, object_id: &str, value: Option<&str>) -> Option<Event> {
        if !self.ready() {
            return None;
        }
        let mut event = Event::new(
            &self.anchor.device,
            self.anchor.incarnation,
            self.anchor.key_version,
            self.anchor.high_water + 1,
            self.anchor.head_event_id.as_deref(),
            object_id,
            value,
        );
        if let Some(parent) = self
            .db
            .events
            .iter()
            .rev()
            .find(|candidate| candidate.object_id == object_id)
        {
            event = event.with_parent(parent);
        }
        self.db.pending_intent = Some(event.clone());
        Some(event)
    }

    fn advance_anchor_for_intent(&mut self) -> bool {
        let Some(event) = self.db.pending_intent.as_ref() else {
            return false;
        };
        if event.incarnation != self.anchor.incarnation
            || event.key_version != self.anchor.key_version
            || event.sequence != self.anchor.high_water + 1
            || event.previous_event_id != self.anchor.head_event_id
            || !event.authenticated_like
            || !event.id_is_canonical()
        {
            return false;
        }
        self.anchor.high_water = event.sequence;
        self.anchor.head_event_id = Some(event.event_id.clone());
        true
    }

    fn finalize_pending_intent(&mut self) -> bool {
        let Some(event) = self.db.pending_intent.clone() else {
            return false;
        };
        if self.anchor.high_water != event.sequence
            || self.anchor.head_event_id.as_deref() != Some(event.event_id.as_str())
            || self.db.sequence + 1 != event.sequence
            || self.db.head_event_id != event.previous_event_id
            || self.db.manifest_digest != self.anchor.manifest_digest
        {
            return false;
        }
        self.db.sequence = event.sequence;
        self.db.head_event_id = Some(event.event_id.clone());
        self.db.events.push(event.clone());
        self.db.pending_intent = None;
        true
    }

    fn recover_authoring_intent(&mut self) -> bool {
        let Some(event) = self.db.pending_intent.as_ref() else {
            return self.ready();
        };
        if self.anchor.high_water + 1 == event.sequence
            && self.anchor.head_event_id == event.previous_event_id
        {
            if !self.advance_anchor_for_intent() {
                return false;
            }
        } else if self.anchor.high_water != event.sequence
            || self.anchor.head_event_id.as_deref() != Some(event.event_id.as_str())
        {
            return false;
        }
        self.finalize_pending_intent() && self.ready()
    }

    fn recover_database_to_current(&mut self, history: &[Event], manifest: &TrustManifest) -> bool {
        if self.db.pending_intent.is_some()
            || !self.valid_history(history)
            || !manifest.authenticated_like
            || manifest.epoch != self.anchor.trust_epoch
            || manifest.digest() != self.anchor.manifest_digest
        {
            return false;
        }
        self.db.events = history.to_vec();
        self.db.sequence = self.anchor.high_water;
        self.db.head_event_id = self.anchor.head_event_id.clone();
        self.db.incarnation = self.anchor.incarnation;
        self.db.key_version = self.anchor.key_version;
        self.db.trust_epoch = self.anchor.trust_epoch;
        self.db.manifest_digest = self.anchor.manifest_digest.clone();
        self.ready()
    }

    fn backup_database(&self) -> SenderDb {
        self.db.clone()
    }

    fn restore_database(&mut self, backup: SenderDb) {
        self.db = backup;
    }

    fn recover_history_and_transition(
        &mut self,
        history: &[Event],
        owner_authorized: bool,
    ) -> Option<TrustManifest> {
        if !owner_authorized || self.db.pending_intent.is_some() || !self.valid_history(history) {
            return None;
        }
        let old_incarnation = self.anchor.incarnation;
        let final_sequence = self.anchor.high_water;
        let final_event_id = self.anchor.head_event_id.clone()?;

        self.db.events = history.to_vec();
        self.db.sequence = final_sequence;
        self.db.head_event_id = Some(final_event_id.clone());
        self.anchor
            .history_grants
            .get_mut(&old_incarnation)?
            .final_sequence = Some(final_sequence);
        self.anchor
            .history_grants
            .get_mut(&old_incarnation)?
            .final_event_id = Some(final_event_id.clone());
        self.anchor.incarnation += 1;
        self.anchor.key_version += 1;
        self.anchor.trust_epoch += 1;
        self.anchor.history_grants.insert(
            self.anchor.incarnation,
            SenderEpochGrant {
                key_version: self.anchor.key_version,
                first_sequence: final_sequence + 1,
                final_sequence: None,
                final_event_id: None,
            },
        );
        self.db.incarnation = self.anchor.incarnation;
        self.db.key_version = self.anchor.key_version;

        let retired = self
            .anchor
            .history_grants
            .iter()
            .filter_map(|(incarnation, grant)| {
                Some((
                    *incarnation,
                    RetiredKey {
                        key_version: grant.key_version,
                        final_sequence: grant.final_sequence?,
                        final_event_id: grant.final_event_id.clone()?,
                    },
                ))
            })
            .collect::<BTreeMap<_, _>>();
        let manifest = TrustManifest {
            epoch: self.anchor.trust_epoch,
            previous_epoch: Some(self.anchor.trust_epoch - 1),
            authenticated_like: true,
            devices: BTreeMap::from([(
                self.anchor.device.clone(),
                DeviceGrant {
                    current_incarnation: self.anchor.incarnation,
                    current_key_version: self.anchor.key_version,
                    current_from_sequence: self.anchor.history_grants[&self.anchor.incarnation]
                        .first_sequence,
                    active: true,
                    retired,
                },
            )]),
            checkpoints: BTreeMap::from([(
                self.anchor.device.clone(),
                (final_sequence, final_event_id),
            )]),
        };
        self.anchor.manifest_digest = manifest.digest();
        self.db.trust_epoch = self.anchor.trust_epoch;
        self.db.manifest_digest = self.anchor.manifest_digest.clone();
        Some(manifest)
    }

    fn valid_history(&self, history: &[Event]) -> bool {
        if history.len() as u64 != self.anchor.high_water {
            return false;
        }
        let mut previous = None;
        for (index, event) in history.iter().enumerate() {
            let grant = self.anchor.history_grants.get(&event.incarnation);
            let authorized_epoch = grant.is_some_and(|grant| {
                event.key_version == grant.key_version
                    && event.sequence >= grant.first_sequence
                    && event.sequence <= grant.final_sequence.unwrap_or(self.anchor.high_water)
                    && (grant.final_sequence != Some(event.sequence)
                        || grant.final_event_id.as_deref() == Some(event.event_id.as_str()))
            });
            if event.origin != self.anchor.device
                || event.sequence != index as u64 + 1
                || !authorized_epoch
                || !event.authenticated_like
                || !event.id_is_canonical()
                || event.previous_event_id != previous
            {
                return false;
            }
            previous = Some(event.event_id.clone());
        }
        previous == self.anchor.head_event_id
    }
}

fn transition_after(old_head: &Event) -> TrustManifest {
    TrustManifest {
        epoch: 2,
        previous_epoch: Some(1),
        authenticated_like: true,
        devices: BTreeMap::from([(
            old_head.origin.clone(),
            DeviceGrant {
                current_incarnation: 2,
                current_key_version: 2,
                current_from_sequence: old_head.sequence + 1,
                active: true,
                retired: BTreeMap::from([(
                    old_head.incarnation,
                    RetiredKey {
                        key_version: old_head.key_version,
                        final_sequence: old_head.sequence,
                        final_event_id: old_head.event_id.clone(),
                    },
                )]),
            },
        )]),
        checkpoints: BTreeMap::from([(
            old_head.origin.clone(),
            (old_head.sequence, old_head.event_id.clone()),
        )]),
    }
}

#[test]
fn retired_prefix_exceeding_pending_capacity_requires_recovery() {
    let mut events: Vec<Event> = Vec::new();
    for sequence in 1..=(MAX_PENDING_EVENTS as u64 + 1) {
        let previous = events.last().map(|event| event.event_id.as_str());
        events.push(Event::new(
            "sender",
            1,
            1,
            sequence,
            previous,
            "doc",
            Some("value"),
        ));
    }
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    assert_eq!(
        receiver.install_manifest(transition_after(events.last().unwrap())),
        Outcome::Installed
    );
    for event in &events[..MAX_PENDING_EVENTS] {
        let _ = receiver.receive_event(event.clone());
    }
    assert_eq!(receiver.db.streams["sender"].frontier, 0);
    assert_eq!(
        receiver.db.streams["sender"].pending.len(),
        MAX_PENDING_EVENTS
    );
    for _ in 0..2 {
        assert_eq!(
            receiver.receive_event(events.last().unwrap().clone()),
            Outcome::QuarantineFull
        );
        assert_eq!(receiver.db.streams["sender"].frontier, 0);
        assert_eq!(
            receiver.db.streams["sender"].pending.len(),
            MAX_PENDING_EVENTS
        );
    }
}

#[test]
fn equal_watermark_v1_histories_and_tombstones_are_quarantined_not_dropped() {
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    let first = LegacyBundle {
        sender: "sender".into(),
        key_version: 1,
        watermark: 7,
        object_id: "doc".into(),
        value: Some("old history A".into()),
        authenticated_like: true,
        raw: "valid-signed-like-v1-A".into(),
    };
    let second = LegacyBundle {
        value: Some("different history B".into()),
        raw: "valid-signed-like-v1-B".into(),
        ..first.clone()
    };
    let tombstone = LegacyBundle {
        value: None,
        raw: "valid-signed-like-v1-tombstone".into(),
        ..first.clone()
    };
    let over_limit = LegacyBundle {
        value: Some("must remain at sender/relay".into()),
        raw: "valid-signed-like-v1-over-limit".into(),
        ..first.clone()
    };

    assert!(matches!(
        receiver.receive_legacy(first),
        Outcome::Quarantined(_)
    ));
    assert!(matches!(
        receiver.receive_legacy(second),
        Outcome::Quarantined(_)
    ));
    assert!(matches!(
        receiver.receive_legacy(tombstone),
        Outcome::Quarantined(_)
    ));
    assert_eq!(receiver.receive_legacy(over_limit), Outcome::QuarantineFull);
    assert_eq!(receiver.object_value("doc"), None);
    assert_eq!(receiver.db.quarantine.len(), 3);
    assert_eq!(
        receiver.db.quarantine[0].candidate,
        Some(("doc".into(), Some("old history A".into())))
    );
    assert_eq!(receiver.db.quarantine[0].sender.as_deref(), Some("sender"));
    assert_eq!(receiver.db.quarantine[0].key_version, Some(1));
    assert_eq!(receiver.db.quarantine[0].watermark, Some(7));
    assert_eq!(receiver.db.quarantine[1].raw, "valid-signed-like-v1-B");
    assert_eq!(
        receiver.db.quarantine[2].candidate,
        Some(("doc".into(), None))
    );
    assert_eq!(receiver.db.legacy_acknowledged.get("sender"), None);
    assert_eq!(receiver.db.quarantine.len(), MAX_QUARANTINE_ENTRIES);
    assert_eq!(receiver.db.streams.get("sender"), None);
}

#[test]
fn out_of_order_gap_duplicate_and_stale_tombstone_replay_are_safe() {
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    let tombstone = Event::new("sender", 1, 1, 1, None, "doc", None);
    let live = Event::new(
        "sender",
        1,
        1,
        2,
        Some(&tombstone.event_id),
        "doc",
        Some("recreated later"),
    );

    assert_eq!(
        receiver.receive_event(live.clone()),
        Outcome::Gap { expected: 1 }
    );
    assert_eq!(receiver.object_value("doc"), None);
    assert_eq!(receiver.db.streams["sender"].frontier, 0);
    assert_eq!(receiver.receive_event(tombstone.clone()), Outcome::Applied);
    assert_eq!(receiver.db.streams["sender"].frontier, 2);
    assert_eq!(receiver.object_value("doc"), Some("recreated later".into()));
    assert_eq!(receiver.receive_event(tombstone), Outcome::Duplicate);
    assert_eq!(receiver.receive_event(live), Outcome::Duplicate);
    assert_eq!(receiver.object_value("doc"), Some("recreated later".into()));
}

#[test]
fn full_pending_inbox_backpressures_without_ack_and_sender_retry_succeeds() {
    let mut events = Vec::new();
    for sequence in 1..=6 {
        let previous = events.last().map(|event: &Event| event.event_id.as_str());
        events.push(Event::new(
            "sender",
            1,
            1,
            sequence,
            previous,
            "doc",
            Some(&format!("value {sequence}")),
        ));
    }
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    for event in &events[1..=MAX_PENDING_EVENTS] {
        assert_eq!(
            receiver.receive_event(event.clone()),
            Outcome::Gap { expected: 1 }
        );
    }
    let not_accepted = events[MAX_PENDING_EVENTS + 1].clone();
    assert_eq!(
        receiver.receive_event(not_accepted.clone()),
        Outcome::QuarantineFull
    );
    assert_eq!(
        receiver.db.streams["sender"].pending.len(),
        MAX_PENDING_EVENTS
    );
    assert!(
        !receiver.db.streams["sender"]
            .pending
            .contains_key(&not_accepted.sequence)
    );

    assert_eq!(receiver.receive_event(events[0].clone()), Outcome::Applied);
    assert_eq!(receiver.db.streams["sender"].frontier, 5);
    // The sender/relay retains the unaccepted event and retries after backpressure clears.
    assert_eq!(receiver.receive_event(not_accepted), Outcome::Applied);
    assert_eq!(receiver.db.streams["sender"].frontier, 6);
    assert_eq!(receiver.object_value("doc"), Some("value 6".into()));
}

#[test]
fn replayed_old_content_does_not_overwrite_a_newer_event() {
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    let old = Event::new("sender", 1, 1, 1, None, "doc", Some("old content"));
    let newer = Event::new(
        "sender",
        1,
        1,
        2,
        Some(&old.event_id),
        "doc",
        Some("new content"),
    );
    assert_eq!(receiver.receive_event(old.clone()), Outcome::Applied);
    assert_eq!(receiver.receive_event(newer), Outcome::Applied);
    assert_eq!(receiver.receive_event(old), Outcome::Duplicate);
    assert_eq!(receiver.object_value("doc"), Some("new content".into()));
}

#[test]
fn sender_restore_requires_external_head_recovery_and_new_authorized_incarnation() {
    let mut sender = Sender::new("sender");
    let first = sender.append("doc", Some("before restore")).unwrap();
    let backup = sender.backup_database();
    let second = sender.append("doc", Some("queued old history")).unwrap();

    sender.restore_database(backup);
    assert!(!sender.ready());
    assert!(sender.append("doc", Some("must wait")).is_none());
    assert!(sender.recover_history_and_transition(&[], true).is_none());
    assert!(
        sender
            .recover_history_and_transition(&[first.clone(), second.clone()], false)
            .is_none()
    );
    let manifest = sender
        .recover_history_and_transition(&[first.clone(), second.clone()], true)
        .unwrap();
    assert_eq!(manifest.checkpoints["sender"], (2, second.event_id.clone()));
    let third = sender.append("doc", Some("after restore")).unwrap();
    assert_eq!(third.sequence, 3);
    assert_eq!(third.incarnation, 2);
    assert_eq!(
        third.previous_event_id.as_deref(),
        Some(second.event_id.as_str())
    );

    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    assert_eq!(receiver.install_manifest(manifest), Outcome::Installed);
    // The new-incarnation event and delayed old queue remain buffered until the old stream is
    // complete, then apply in origin order so the old history cannot overwrite the new value.
    assert_eq!(receiver.receive_event(third), Outcome::Gap { expected: 1 });
    assert_eq!(
        receiver.receive_event(second.clone()),
        Outcome::Gap { expected: 1 }
    );
    assert_eq!(receiver.receive_event(first), Outcome::Applied);
    assert_eq!(receiver.db.streams["sender"].frontier, 3);
    assert_eq!(receiver.object_value("doc"), Some("after restore".into()));
}

#[test]
fn retired_prefix_waits_for_the_signed_final_head_before_any_apply() {
    let first = Event::new("sender", 1, 1, 1, None, "doc", Some("authentic first"));
    let final_event = Event::new(
        "sender",
        1,
        1,
        2,
        Some(&first.event_id),
        "doc",
        Some("authentic final"),
    );
    let forged_prefix = Event::new("sender", 1, 1, 1, None, "doc", Some("forged prefix"));
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    assert_eq!(
        receiver.install_manifest(transition_after(&final_event)),
        Outcome::Installed
    );
    assert_eq!(
        receiver.receive_event(forged_prefix),
        Outcome::WaitingForParents
    );
    assert_eq!(receiver.object_value("doc"), None);
    assert_eq!(receiver.db.streams["sender"].frontier, 0);
    let _ = receiver.receive_event(final_event);
    assert_eq!(receiver.object_value("doc"), None);
    assert_eq!(receiver.db.streams["sender"].frontier, 0);
    assert!(receiver.db.streams["sender"].stopped);
    assert!(!receiver.db.quarantine.is_empty());
    assert_eq!(receiver.db.streams["sender"].pending.len(), 2);
}

#[test]
fn pending_old_incarnation_suffix_after_cutoff_is_quarantined_before_successor() {
    let last_old = Event::new("sender", 1, 1, 1, None, "doc", Some("old final"));
    let beyond_old_head = Event::new(
        "sender",
        1,
        1,
        2,
        Some(&last_old.event_id),
        "doc",
        Some("old key beyond signed cutoff"),
    );
    let new_incarnation = Event::new(
        "sender",
        2,
        2,
        2,
        Some(&last_old.event_id),
        "doc",
        Some("authorized successor"),
    );
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    assert_eq!(
        receiver.receive_event(beyond_old_head.clone()),
        Outcome::Gap { expected: 1 }
    );
    assert_eq!(
        receiver.install_manifest(transition_after(&last_old)),
        Outcome::Installed
    );
    assert_eq!(receiver.receive_event(last_old), Outcome::Applied);
    assert_eq!(receiver.db.streams["sender"].frontier, 1);
    assert!(
        !receiver.db.streams["sender"]
            .pending
            .contains_key(&beyond_old_head.sequence)
    );
    assert!(
        receiver
            .db
            .quarantine
            .iter()
            .any(|record| record.raw.contains("old key beyond signed cutoff"))
    );
    assert_eq!(receiver.receive_event(new_incarnation), Outcome::Applied);
    assert_eq!(receiver.db.streams["sender"].frontier, 2);
    assert_eq!(
        receiver.object_value("doc"),
        Some("authorized successor".into())
    );
}

#[test]
fn successor_before_signed_retired_prefix_is_staged_with_actual_gap() {
    let last_old = Event::new("sender", 1, 1, 1, None, "doc", Some("old final"));
    let beyond_old_head = Event::new(
        "sender",
        1,
        1,
        2,
        Some(&last_old.event_id),
        "doc",
        Some("old key beyond signed cutoff"),
    );
    let new_incarnation = Event::new(
        "sender",
        2,
        2,
        2,
        Some(&last_old.event_id),
        "doc",
        Some("authorized successor"),
    );
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    assert_eq!(
        receiver.receive_event(beyond_old_head.clone()),
        Outcome::Gap { expected: 1 }
    );
    assert_eq!(
        receiver.install_manifest(transition_after(&last_old)),
        Outcome::Installed
    );
    assert_eq!(
        receiver.receive_event(new_incarnation.clone()),
        Outcome::Gap { expected: 1 }
    );
    assert_eq!(receiver.db.streams["sender"].frontier, 0);
    assert_eq!(
        receiver.db.streams["sender"].pending.get(&2),
        Some(&new_incarnation)
    );
    assert!(
        receiver
            .db
            .quarantine
            .iter()
            .any(|record| record.raw == beyond_old_head.raw())
    );

    assert_eq!(receiver.receive_event(last_old), Outcome::Applied);
    assert_eq!(receiver.db.streams["sender"].frontier, 2);
    assert_eq!(receiver.db.streams["sender"].pending.len(), 0);
    assert_eq!(
        receiver.object_value("doc"),
        Some("authorized successor".into())
    );
}

#[test]
fn full_quarantine_retains_expired_pending_bytes_and_backpressures_successor() {
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    for index in 0..MAX_QUARANTINE_ENTRIES {
        assert!(matches!(
            receiver.receive_legacy(LegacyBundle {
                sender: "sender".into(),
                key_version: 1,
                watermark: index as u64,
                object_id: "doc".into(),
                value: Some(format!("quarantine filler {index}")),
                authenticated_like: true,
                raw: format!("filler-{index}"),
            }),
            Outcome::Quarantined(_)
        ));
    }
    let last_old = Event::new("sender", 1, 1, 1, None, "doc", Some("old final"));
    let beyond_old_head = Event::new(
        "sender",
        1,
        1,
        2,
        Some(&last_old.event_id),
        "doc",
        Some("old key beyond signed cutoff"),
    );
    let new_incarnation = Event::new(
        "sender",
        2,
        2,
        2,
        Some(&last_old.event_id),
        "doc",
        Some("authorized successor"),
    );
    assert_eq!(
        receiver.receive_event(beyond_old_head.clone()),
        Outcome::Gap { expected: 1 }
    );
    assert_eq!(
        receiver.install_manifest(transition_after(&last_old)),
        Outcome::Installed
    );
    assert_eq!(receiver.receive_event(last_old), Outcome::Applied);
    assert_eq!(receiver.db.streams["sender"].frontier, 1);
    assert_eq!(
        receiver.receive_event(new_incarnation.clone()),
        Outcome::QuarantineFull
    );
    assert_eq!(receiver.db.streams["sender"].frontier, 1);
    assert_eq!(
        receiver.db.streams["sender"].pending.get(&2),
        Some(&beyond_old_head)
    );

    // Explicit owner disposition frees the bounded quarantine; the sender retries the same
    // authorized successor and staged expired bytes are quarantined before it is applied.
    receiver.db.quarantine.clear();
    assert_eq!(receiver.receive_event(new_incarnation), Outcome::Applied);
    assert_eq!(receiver.db.streams["sender"].frontier, 2);
    assert_eq!(receiver.db.streams["sender"].pending.len(), 0);
    assert_eq!(receiver.db.quarantine.len(), 1);
    assert_eq!(receiver.db.quarantine[0].raw, beyond_old_head.raw());
    assert_eq!(
        receiver.object_value("doc"),
        Some("authorized successor".into())
    );
}

#[test]
fn sender_authoring_intent_recovers_split_commits_or_stalls_if_backup_lost_it() {
    let mut sender = Sender::new("sender");
    let event = sender
        .prepare_event("doc", Some("write-ahead intent"))
        .unwrap();
    assert_eq!(sender.anchor.high_water, 0);
    let intent_backup = sender.backup_database();
    sender.restore_database(intent_backup);
    assert!(sender.recover_authoring_intent());
    assert!(sender.ready());
    assert_eq!(sender.db.events.as_slice(), std::slice::from_ref(&event));
    assert_eq!(sender.anchor.high_water, 1);

    let mut sender = Sender::new("sender");
    let before_intent = sender.backup_database();
    let lost_event = sender
        .prepare_event("doc", Some("not in peer or relay"))
        .unwrap();
    assert!(sender.advance_anchor_for_intent());
    assert_eq!(
        sender.anchor.head_event_id.as_deref(),
        Some(lost_event.event_id.as_str())
    );
    sender.restore_database(before_intent);
    assert!(!sender.ready());
    assert!(!sender.recover_authoring_intent());
    assert!(sender.append("doc", Some("must stay paused")).is_none());
    assert!(sender.db.events.is_empty());
}

#[test]
fn sender_restore_validates_history_across_multiple_incarnations_and_trust_epochs() {
    let mut sender = Sender::new("sender");
    let first = sender.append("doc", Some("incarnation one")).unwrap();
    let second = sender.append("doc", Some("incarnation one final")).unwrap();
    let epoch_one_db = sender.backup_database();
    let first_transition = sender
        .recover_history_and_transition(&[first.clone(), second.clone()], true)
        .unwrap();
    assert_eq!(first_transition.epoch, 2);
    // Restoring a DB with the same stream head but an old trust epoch is still detected.
    sender.restore_database(epoch_one_db);
    assert!(!sender.ready());
    assert!(
        sender
            .append("doc", Some("stale trust must wait"))
            .is_none()
    );
    assert!(
        sender.recover_database_to_current(&[first.clone(), second.clone()], &first_transition)
    );
    assert!(sender.ready());

    let third = sender.append("doc", Some("incarnation two")).unwrap();
    let second_restore_backup = sender.backup_database();
    let fourth = sender.append("doc", Some("incarnation two final")).unwrap();
    sender.restore_database(second_restore_backup);
    assert!(!sender.ready());
    let second_transition = sender
        .recover_history_and_transition(&[first, second, third.clone(), fourth.clone()], true)
        .unwrap();
    assert_eq!(second_transition.epoch, 3);
    assert!(second_transition.devices["sender"].retired.contains_key(&1));
    assert!(second_transition.devices["sender"].retired.contains_key(&2));
    let fifth = sender.append("doc", Some("incarnation three")).unwrap();
    assert_eq!(fifth.sequence, 5);
    assert_eq!(fifth.incarnation, 3);
}

#[test]
fn relayed_causal_event_waits_for_its_original_parent_and_keeps_origin_identity() {
    let mut manifest = TrustManifest::one_device(1, "device-a");
    manifest.devices.insert(
        "device-b".into(),
        TrustManifest::one_device(1, "device-b")
            .devices
            .remove("device-b")
            .unwrap(),
    );
    let mut receiver = Receiver::new(manifest);
    let parent = Event::new("device-a", 1, 1, 1, None, "doc", Some("origin A"));
    let child =
        Event::new("device-b", 1, 1, 1, None, "doc", Some("derived by B")).with_parent(&parent);
    #[derive(Clone)]
    struct TransportEnvelope {
        event: Event,
        forwarder: String,
    }
    let relayed = TransportEnvelope {
        event: child.clone(),
        forwarder: "relay-r".into(),
    };

    assert_eq!(relayed.event.origin, "device-b");
    assert_eq!(relayed.forwarder, "relay-r");
    assert_eq!(relayed.event.event_id, child.event_id);
    assert_eq!(
        receiver.receive_event(relayed.event.clone()),
        Outcome::WaitingForParents
    );
    assert_eq!(receiver.object_value("doc"), None);
    assert_eq!(receiver.receive_event(parent.clone()), Outcome::Applied);
    assert_eq!(receiver.object_value("doc"), Some("derived by B".into()));
    assert_eq!(receiver.object_candidates("doc").len(), 1);
    assert_eq!(receiver.receive_event(relayed.event), Outcome::Duplicate);
}

#[test]
fn same_origin_interleaved_events_supersede_transitive_object_heads() {
    for value in [Some("updated"), None] {
        let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
        let mut previous: Option<Event> = None;
        // Include the 9 -> 10 boundary, where symbolic IDs do not sort by sequence.
        for sequence in 1..=10 {
            let object = if sequence == 8 || sequence == 10 {
                "x"
            } else {
                "y"
            };
            let contents = if sequence == 10 { value } else { Some("old") };
            let event = Event::new(
                "sender",
                1,
                1,
                sequence,
                previous.as_ref().map(|event| event.event_id.as_str()),
                object,
                contents,
            );
            assert_eq!(receiver.receive_event(event.clone()), Outcome::Applied);
            previous = Some(event);
        }
        let heads = receiver.object_candidates("x");
        assert_eq!(heads.len(), 1);
        assert_eq!(heads[0].1.as_deref(), value);
        assert_eq!(receiver.object_value("x").as_deref(), value);
    }
}

#[test]
fn cross_origin_interleaved_events_supersede_transitive_object_heads() {
    for value in [Some("updated"), None] {
        let mut manifest = TrustManifest::one_device(1, "a");
        for origin in ["b", "c"] {
            let grant = TrustManifest::one_device(1, origin)
                .devices
                .remove(origin)
                .unwrap();
            manifest.devices.insert(origin.into(), grant);
        }
        let mut receiver = Receiver::new(manifest);
        let original = Event::new("a", 1, 1, 1, None, "x", Some("old"));
        let bridge = Event::new("b", 1, 1, 1, None, "y", Some("bridge")).with_parent(&original);
        let replacement = Event::new("c", 1, 1, 1, None, "x", value).with_parent(&bridge);
        // Delivery order exercises waiting for causal dependencies as well.
        assert_eq!(
            receiver.receive_event(replacement.clone()),
            Outcome::WaitingForParents
        );
        assert_eq!(receiver.receive_event(bridge), Outcome::WaitingForParents);
        assert_eq!(receiver.receive_event(original), Outcome::Applied);
        let heads = receiver.object_candidates("x");
        assert_eq!(heads.len(), 1);
        assert_eq!(heads[0].0, replacement.event_id);
        assert_eq!(heads[0].1.as_deref(), value);
        assert_eq!(receiver.object_value("x").as_deref(), value);
    }
}

#[test]
fn transitive_successor_preserves_independent_concurrent_head_in_any_order() {
    for value in [Some("updated"), None] {
        let mut manifest = TrustManifest::one_device(1, "a");
        for origin in ["b", "c", "d"] {
            let grant = TrustManifest::one_device(1, origin)
                .devices
                .remove(origin)
                .unwrap();
            manifest.devices.insert(origin.into(), grant);
        }
        let original = Event::new("a", 1, 1, 1, None, "x", Some("old"));
        let bridge = Event::new("b", 1, 1, 1, None, "y", Some("bridge")).with_parent(&original);
        let successor = Event::new("c", 1, 1, 1, None, "x", value).with_parent(&bridge);
        let independent = Event::new("d", 1, 1, 1, None, "x", Some("concurrent"));
        let orders = [
            vec![
                original.clone(),
                bridge.clone(),
                successor.clone(),
                independent.clone(),
            ],
            vec![
                independent.clone(),
                successor.clone(),
                bridge.clone(),
                original.clone(),
            ],
        ];
        let mut results = Vec::new();
        for order in orders {
            let mut receiver = Receiver::new(manifest.clone());
            for event in order {
                assert!(matches!(
                    receiver.receive_event(event),
                    Outcome::Applied | Outcome::WaitingForParents
                ));
            }
            let heads = receiver.object_candidates("x");
            assert_eq!(heads.len(), 2);
            assert!(heads.contains(&(successor.event_id.clone(), value.map(str::to_owned))));
            assert!(heads.contains(&(independent.event_id.clone(), Some("concurrent".into()))));
            assert!(!heads.iter().any(|(id, _)| id == &original.event_id));
            results.push(heads);
        }
        assert_eq!(results[0], results[1]);
    }
}

#[test]
fn concurrent_cross_device_branches_preserve_both_values_in_any_arrival_order() {
    fn two_device_manifest() -> TrustManifest {
        let mut manifest = TrustManifest::one_device(1, "device-a");
        let grant = TrustManifest::one_device(1, "device-b")
            .devices
            .remove("device-b")
            .unwrap();
        manifest.devices.insert("device-b".into(), grant);
        manifest
    }
    let a = Event::new("device-a", 1, 1, 1, None, "doc", Some("branch A"));
    let b = Event::new("device-b", 1, 1, 1, None, "doc", Some("branch B"));
    let mut first = Receiver::new(two_device_manifest());
    let mut second = Receiver::new(two_device_manifest());
    assert_eq!(first.receive_event(a.clone()), Outcome::Applied);
    assert_eq!(first.receive_event(b.clone()), Outcome::Applied);
    assert_eq!(second.receive_event(b.clone()), Outcome::Applied);
    assert_eq!(second.receive_event(a.clone()), Outcome::Applied);
    assert_eq!(
        first.object_candidates("doc"),
        second.object_candidates("doc")
    );
    assert_eq!(first.object_candidates("doc").len(), 2);
    assert_eq!(first.object_value("doc"), second.object_value("doc"));
}

#[test]
fn receiver_restore_rebuilds_when_external_marker_is_ahead_and_retains_old_local_value() {
    let manifest = TrustManifest::one_device(1, "sender");
    let mut receiver = Receiver::new(manifest.clone());
    let first = Event::new("sender", 1, 1, 1, None, "doc", Some("backup value"));
    assert_eq!(receiver.receive_event(first.clone()), Outcome::Applied);
    let backup = receiver.clone();
    let second = Event::new(
        "sender",
        1,
        1,
        2,
        Some(&first.event_id),
        "doc",
        Some("committed after backup"),
    );
    assert_eq!(receiver.receive_event(second.clone()), Outcome::Applied);
    let current_anchor = receiver.anchor.clone();

    receiver.restore_database(&backup);
    receiver.anchor = current_anchor;
    assert!(receiver.reconciliation_required());
    assert_eq!(receiver.object_value("doc"), Some("backup value".into()));
    assert_eq!(
        receiver.receive_event(second.clone()),
        Outcome::ReconciliationRequired
    );
    assert_eq!(receiver.object_value("doc"), Some("backup value".into()));
    assert!(receiver.reconcile_from_history(manifest, &[first, second.clone()]));
    assert!(!receiver.reconciliation_required());
    assert_eq!(
        receiver.object_value("doc"),
        Some("committed after backup".into())
    );
    assert_eq!(receiver.receive_event(second), Outcome::Duplicate);
    assert!(!receiver.db.recovery_candidates.is_empty());
}

#[test]
fn external_marker_ahead_of_sqlite_requires_exact_signed_history() {
    let manifest = TrustManifest::one_device(1, "sender");
    let mut receiver = Receiver::new(manifest.clone());
    let event = Event::new("sender", 1, 1, 1, None, "doc", Some("anchored event"));
    receiver
        .anchor
        .heads
        .insert("sender".into(), (1, event.event_id.clone()));
    assert!(receiver.reconciliation_required());
    assert_eq!(
        receiver.receive_event(event.clone()),
        Outcome::ReconciliationRequired
    );
    assert_eq!(receiver.object_value("doc"), None);
    assert!(!receiver.reconcile_from_history(manifest.clone(), &[]));
    assert!(receiver.reconciliation_required());
    assert!(receiver.reconcile_from_history(manifest, &[event]));
    assert_eq!(receiver.object_value("doc"), Some("anchored event".into()));
    assert!(!receiver.reconciliation_required());
}

#[test]
fn database_ahead_of_external_marker_fails_closed_then_reanchors_from_verified_log() {
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    let old_anchor = receiver.anchor.clone();
    let event = Event::new("sender", 1, 1, 1, None, "doc", Some("committed"));
    assert_eq!(receiver.receive_event(event.clone()), Outcome::Applied);
    receiver.anchor = old_anchor; // Simulate SQLite commit before external checkpoint advancement.

    assert!(receiver.reconciliation_required());
    let next = Event::new(
        "sender",
        1,
        1,
        2,
        Some(&event.event_id),
        "doc",
        Some("next"),
    );
    assert_eq!(
        receiver.receive_event(next.clone()),
        Outcome::ReconciliationRequired
    );
    assert!(receiver.advance_anchor_from_committed_database());
    assert!(!receiver.reconciliation_required());
    assert_eq!(receiver.receive_event(next), Outcome::Applied);
    assert_eq!(receiver.object_value("doc"), Some("next".into()));
}

#[test]
fn db_ahead_with_uncommitted_causal_parent_fails_closed_without_partial_reanchor() {
    let mut manifest = TrustManifest::one_device(1, "device-a");
    let device_b = TrustManifest::one_device(1, "device-b")
        .devices
        .remove("device-b")
        .unwrap();
    manifest.devices.insert("device-b".into(), device_b);
    let mut receiver = Receiver::new(manifest);
    let old_anchor = receiver.anchor.clone();
    let committed_a = Event::new("device-a", 1, 1, 1, None, "a", Some("committed"));
    let missing_parent = Event::new("device-c", 1, 1, 1, None, "c", Some("missing"));
    let broken_child = Event::new(
        "device-b",
        1,
        1,
        1,
        None,
        "b",
        Some("child committed without parent receipt"),
    )
    .with_parent(&missing_parent);

    // Construct the DB-ahead corruption directly: these rows look locally committed, but B's
    // causal parent has no authenticated receipt. The production transaction should make this
    // state impossible; the recovery checker must still refuse to certify it.
    receiver.apply_event(committed_a);
    receiver.apply_event(broken_child);
    receiver.anchor = old_anchor;
    assert!(!receiver.advance_anchor_from_committed_database());
    assert!(receiver.anchor.heads.is_empty());
    assert!(receiver.reconciliation_required());
}

#[test]
fn invalid_batch_commits_neither_first_event_nor_receipt() {
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    let first = Event::new("sender", 1, 1, 1, None, "first", Some("must roll back"));
    let mut second = Event::new(
        "sender",
        1,
        1,
        2,
        Some(&first.event_id),
        "second",
        Some("invalid signature"),
    );
    second.authenticated_like = false;
    assert_eq!(
        receiver.receive_batch(&[first, second]),
        Outcome::Quarantined("atomic batch rejected")
    );
    assert_eq!(receiver.object_value("first"), None);
    assert_eq!(receiver.object_value("second"), None);
    assert_eq!(receiver.db.streams.get("sender"), None);
    assert_eq!(receiver.anchor.heads.get("sender"), None);
}

#[test]
fn same_epoch_manifest_fork_and_old_key_after_cutover_are_rejected() {
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "sender"));
    let mut same_epoch_fork = TrustManifest::one_device(1, "sender");
    same_epoch_fork.devices.get_mut("sender").unwrap().active = false;
    assert_eq!(
        receiver.install_manifest(same_epoch_fork),
        Outcome::Quarantined("different manifest at same trust epoch")
    );

    let old = Event::new("sender", 1, 1, 1, None, "doc", Some("old key"));
    let transition = transition_after(&old);
    assert_eq!(receiver.install_manifest(transition), Outcome::Installed);
    assert_eq!(receiver.receive_event(old.clone()), Outcome::Applied);
    let new = Event::new(
        "sender",
        2,
        2,
        2,
        Some(&old.event_id),
        "doc",
        Some("new key"),
    );
    assert_eq!(receiver.receive_event(new), Outcome::Applied);
    let forged_old = Event::new(
        "sender",
        1,
        1,
        3,
        Some("untrusted"),
        "doc",
        Some("beyond signed drain head"),
    );
    assert!(matches!(
        receiver.receive_event(forged_old),
        Outcome::Quarantined(_)
    ));
    assert_eq!(receiver.object_value("doc"), Some("new key".into()));
}

#[test]
fn revoked_key_can_drain_only_its_authenticated_final_history() {
    let last = Event::new("revoked", 1, 1, 1, None, "doc", Some("before revoke"));
    let manifest = TrustManifest {
        epoch: 2,
        previous_epoch: Some(1),
        authenticated_like: true,
        devices: BTreeMap::from([(
            "revoked".into(),
            DeviceGrant {
                current_incarnation: 2,
                current_key_version: 2,
                current_from_sequence: 2,
                active: false,
                retired: BTreeMap::from([(
                    1,
                    RetiredKey {
                        key_version: 1,
                        final_sequence: 1,
                        final_event_id: last.event_id.clone(),
                    },
                )]),
            },
        )]),
        checkpoints: BTreeMap::from([("revoked".into(), (1, last.event_id.clone()))]),
    };
    let mut receiver = Receiver::new(TrustManifest::one_device(1, "revoked"));
    assert_eq!(receiver.install_manifest(manifest), Outcome::Installed);
    assert_eq!(receiver.receive_event(last.clone()), Outcome::Applied);
    let after_cutoff = Event::new(
        "revoked",
        1,
        1,
        2,
        Some(&last.event_id),
        "doc",
        Some("after revoke"),
    );
    assert!(matches!(
        receiver.receive_event(after_cutoff),
        Outcome::Quarantined(_)
    ));
    assert_eq!(receiver.object_value("doc"), Some("before revoke".into()));
}
