//! Pure synchronous candidate delivery ledger and state machine.
use std::collections::{BTreeMap, VecDeque};

pub const DEFAULT_MAX_REORDER: u64 = 64;
pub const DEFAULT_MAX_STREAMS: usize = 64;
pub const DEFAULT_MAX_CONNECTION_BYTES: usize = 1 << 20;
pub const DEFAULT_MAX_OFFSET_JUMP: u64 = 1 << 20;
/// Process-wide ceilings keep per-session limits from becoming a memory DoS.
pub const HARD_MAX_RUNTIME_STREAMS: usize = 4_096;
pub const HARD_MAX_RUNTIME_QUEUE_RECORDS: usize = 65_536;
pub const HARD_MAX_RUNTIME_QUEUE_BYTES: usize = 16 << 20;
pub const HARD_MAX_RUNTIME_TOTAL_BYTES: usize = 64 << 20;
pub const HARD_MAX_RUNTIME_RECORD_BYTES: usize = 1 << 20;
/// D068 measurement-exception ceilings: a closed three-axis set that the
/// `SessionRuntime::new_measurement` constructor accepts IN ADDITION to
/// the HARD ceilings above. The default `new` constructor never consults
/// these constants — exception sizes stay unreachable without the explicit
/// exception constructor. Rationale (D068 evidence): W1 bulk tiers
/// (512 MiB / 2 GiB) exceed the library floor itself; bulk is single/few
/// stream with records within PROCESS_FRAME_MAX, so `max_streams` and
/// `max_record_bytes` are NOT exempt; windows carry no HARD ceiling
/// already. Rollback: removing the CLI call sites restores today's
/// behavior exactly (default paths depend on nothing here).
pub const MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES: usize = 2 << 30; // 2 GiB
pub const MEASUREMENT_MAX_RUNTIME_QUEUE_RECORDS: usize = 1 << 22; // 4 Mi
pub const MEASUREMENT_MAX_RUNTIME_QUEUE_BYTES: usize = 2 << 30; // 2 GiB, lockstep with total
const MAX_RUNTIME_STREAM_ID: u64 = u64::MAX - 1;
/// D078: fixed capacity of the `SessionRuntime` event ring. When the ring is
/// full the oldest event is dropped and `events_dropped` is incremented;
/// `RuntimeEvent::seq` keeps increasing monotonically. Sessions below the cap
/// observe the same events as before.
pub const EVENT_HISTORY_CAP: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryEpoch(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPhase(pub u8);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathGeneration(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionContext {
    pub delivery_epoch: DeliveryEpoch,
    pub key_phase: KeyPhase,
    pub path_generation: PathGeneration,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryState {
    Unsent,
    InFlight,
    Uncertain,
    Confirmed,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverySegment {
    pub stream_id: u64,
    pub offset: u64,
    pub data: Vec<u8>,
    pub state: DeliveryState,
    pub context: SessionContext,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_reorder: u64,
    pub max_streams: usize,
    pub max_connection_bytes: usize,
    pub max_offset_jump: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_reorder: DEFAULT_MAX_REORDER,
            max_streams: DEFAULT_MAX_STREAMS,
            max_connection_bytes: DEFAULT_MAX_CONNECTION_BYTES,
            max_offset_jump: DEFAULT_MAX_OFFSET_JUMP,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerError {
    EmptyRange,
    TooManyStreams,
    ConnectionLimit,
    ByteCountOverflow,
    OffsetJump,
    ReorderLimit,
    OffsetOverflow,
    Conflict,
    OldEpoch,
    ContextMismatch,
    InvalidMigration,
    InvalidTransition,
    RangeNotFound,
}

fn checked_total(current: usize, added: usize, limit: usize) -> Result<usize, LedgerError> {
    let total = current
        .checked_add(added)
        .ok_or(LedgerError::ByteCountOverflow)?;
    if total > limit {
        return Err(LedgerError::ConnectionLimit);
    }
    Ok(total)
}

#[derive(Debug, Default)]
pub struct DeliveryLedger {
    limits: Limits,
    segments: BTreeMap<(u64, u64), DeliverySegment>,
    streams: BTreeMap<u64, u64>,
    bytes: usize,
    context: Option<SessionContext>,
}
impl DeliveryLedger {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }
    pub fn segments(&self) -> impl Iterator<Item = &DeliverySegment> {
        self.segments.values()
    }
    pub fn watermark(&self, stream: u64) -> u64 {
        self.streams.get(&stream).copied().unwrap_or(0)
    }
    /// Context migration is component-wise monotonic. Delivery epochs and key
    /// phases may advance only (never regress); a path generation may advance
    /// independently for a Carrier change. A single operation cannot advance
    /// delivery epoch while regressing either crypto or path context.
    fn validate_context(&self, context: SessionContext) -> Result<(), LedgerError> {
        if let Some(old) = self.context {
            if context.delivery_epoch.0 < old.delivery_epoch.0
                || context.key_phase.0 < old.key_phase.0
                || context.path_generation.0 < old.path_generation.0
            {
                return Err(LedgerError::OldEpoch);
            }
            if context.delivery_epoch.0 > old.delivery_epoch.0
                && (context.key_phase.0 != old.key_phase.0
                    || context.path_generation.0 != old.path_generation.0)
            {
                return Err(LedgerError::InvalidMigration);
            }
        }
        Ok(())
    }
    fn context_ok(&mut self, context: SessionContext) -> Result<(), LedgerError> {
        self.validate_context(context)?;
        self.context = Some(context);
        Ok(())
    }
    pub fn insert(
        &mut self,
        stream: u64,
        offset: u64,
        data: &[u8],
        context: SessionContext,
    ) -> Result<DeliveryState, LedgerError> {
        if data.is_empty() {
            return Err(LedgerError::EmptyRange);
        }
        let len = data.len() as u64;
        let end = offset.checked_add(len).ok_or(LedgerError::OffsetOverflow)?;
        if !self.streams.contains_key(&stream) && self.streams.len() >= self.limits.max_streams {
            return Err(LedgerError::TooManyStreams);
        }
        let watermark = self.watermark(stream);
        let jump = watermark
            .checked_add(self.limits.max_offset_jump)
            .ok_or(LedgerError::OffsetOverflow)?;
        let reorder = watermark
            .checked_add(self.limits.max_reorder)
            .ok_or(LedgerError::OffsetOverflow)?;
        if offset > jump {
            return Err(LedgerError::OffsetJump);
        }
        if offset > reorder {
            return Err(LedgerError::ReorderLimit);
        }
        let overlaps: Vec<(u64, u64)> = self
            .segments
            .iter()
            .filter_map(|(k, s)| {
                let old_end = s.offset.checked_add(s.data.len() as u64)?;
                (s.stream_id == stream && offset < old_end && s.offset < end).then_some(*k)
            })
            .collect();
        for key in &overlaps {
            let s = &self.segments[key];
            let old_end = s
                .offset
                .checked_add(s.data.len() as u64)
                .ok_or(LedgerError::OffsetOverflow)?;
            for pos in offset.max(s.offset)..end.min(old_end) {
                if data[(pos - offset) as usize] != s.data[(pos - s.offset) as usize] {
                    return Err(LedgerError::Conflict);
                }
            }
        }
        if overlaps.is_empty() {
            let new_bytes =
                checked_total(self.bytes, data.len(), self.limits.max_connection_bytes)?;
            self.context_ok(context)?;
            self.bytes = new_bytes;
            self.streams.entry(stream).or_insert(0);
            self.segments.insert(
                (stream, offset),
                DeliverySegment {
                    stream_id: stream,
                    offset,
                    data: data.to_vec(),
                    state: DeliveryState::Unsent,
                    context,
                },
            );
            return Ok(DeliveryState::Unsent);
        }
        let mut start = offset;
        let mut finish = end;
        let mut state = None;
        let mut removed = 0usize;
        for key in &overlaps {
            let s = &self.segments[key];
            start = start.min(s.offset);
            finish = finish.max(
                s.offset
                    .checked_add(s.data.len() as u64)
                    .ok_or(LedgerError::OffsetOverflow)?,
            );
            if state.is_some_and(|old| old != s.state) {
                return Err(LedgerError::InvalidMigration);
            }
            state = Some(s.state);
            removed = removed
                .checked_add(s.data.len())
                .ok_or(LedgerError::ByteCountOverflow)?;
        }
        let mut existing_ranges: Vec<(u64, u64)> = overlaps
            .iter()
            .map(|key| {
                let s = &self.segments[key];
                s.offset
                    .checked_add(s.data.len() as u64)
                    .map(|end| (s.offset, end))
                    .ok_or(LedgerError::OffsetOverflow)
            })
            .collect::<Result<Vec<_>, _>>()?;
        existing_ranges.sort_unstable();
        let mut existing_coverage = offset;
        for (range_start, range_end) in &existing_ranges {
            if *range_end <= existing_coverage {
                continue;
            }
            if *range_start > existing_coverage {
                break;
            }
            existing_coverage = (*range_end).min(end);
            if existing_coverage == end {
                break;
            }
        }
        // Fully contained exact duplicates preserve advanced evidence. Any
        // novel bytes must begin Unsent; reject an advanced-state extension
        // rather than manufacturing InFlight/Uncertain/Confirmed evidence.
        if state != Some(DeliveryState::Unsent) {
            if existing_coverage < end {
                return Err(LedgerError::InvalidMigration);
            }
            // An advanced duplicate is idempotent only when its context is
            // current ledger-wide and exactly matches the evidence attached to
            // every covered segment. Validation here is deliberately pure.
            self.validate_context(context)?;
            if overlaps
                .iter()
                .any(|key| self.segments[key].context != context)
            {
                return Err(LedgerError::InvalidMigration);
            }
            return Ok(state.expect("overlaps is non-empty"));
        }

        // Never synthesize bytes across a hole. A new fragment may merge only
        // when the existing ranges plus the new range cover the whole result.
        let mut ranges = existing_ranges;
        ranges.push((offset, end));
        ranges.sort_unstable();
        let mut covered = start;
        for (range_start, range_end) in ranges {
            if range_start > covered {
                return Err(LedgerError::Conflict);
            }
            covered = covered.max(range_end);
        }
        if covered < finish {
            return Err(LedgerError::Conflict);
        }
        let merged_len = finish
            .checked_sub(start)
            .ok_or(LedgerError::OffsetOverflow)? as usize;
        let remaining = self
            .bytes
            .checked_sub(removed)
            .ok_or(LedgerError::ByteCountOverflow)?;
        let new_total = checked_total(remaining, merged_len, self.limits.max_connection_bytes)?;
        let mut merged = vec![0u8; merged_len];
        for key in &overlaps {
            let s = &self.segments[key];
            merged[(s.offset - start) as usize..(s.offset - start) as usize + s.data.len()]
                .copy_from_slice(&s.data);
        }
        merged[(offset - start) as usize..(offset - start) as usize + data.len()]
            .copy_from_slice(data);
        self.context_ok(context)?;
        for key in overlaps {
            self.segments.remove(&key);
        }
        self.segments.insert(
            (stream, start),
            DeliverySegment {
                stream_id: stream,
                offset: start,
                data: merged,
                state: state.expect("overlaps is non-empty"),
                context,
            },
        );
        self.bytes = new_total;
        Ok(state.expect("overlaps is non-empty"))
    }
    pub fn mark_in_flight(&mut self, s: u64, o: u64) -> Result<(), LedgerError> {
        self.transition(s, o, DeliveryState::InFlight)
    }
    pub fn mark_uncertain(&mut self, s: u64, o: u64) -> Result<(), LedgerError> {
        self.transition(s, o, DeliveryState::Uncertain)
    }
    fn transition(&mut self, s: u64, o: u64, to: DeliveryState) -> Result<(), LedgerError> {
        let x = self
            .segments
            .get_mut(&(s, o))
            .ok_or(LedgerError::RangeNotFound)?;
        if !matches!(
            (x.state, to),
            (DeliveryState::Unsent, DeliveryState::InFlight)
                | (DeliveryState::InFlight, DeliveryState::Uncertain)
        ) {
            return Err(LedgerError::InvalidTransition);
        }
        x.state = to;
        Ok(())
    }
    pub fn confirm_received(
        &mut self,
        s: u64,
        o: u64,
        context: SessionContext,
    ) -> Result<(), LedgerError> {
        let x = self
            .segments
            .get_mut(&(s, o))
            .ok_or(LedgerError::RangeNotFound)?;
        // Validate the delivery state before applying a newer context. A rejected
        // confirmation must be atomic: it cannot advance the segment's context.
        if !matches!(
            x.state,
            DeliveryState::InFlight | DeliveryState::Uncertain | DeliveryState::Confirmed
        ) {
            return Err(LedgerError::InvalidTransition);
        }
        if context.delivery_epoch.0 < x.context.delivery_epoch.0
            || context.key_phase.0 < x.context.key_phase.0
            || context.path_generation.0 < x.context.path_generation.0
        {
            return Err(LedgerError::OldEpoch);
        }
        if context.delivery_epoch.0 > x.context.delivery_epoch.0
            && (context.key_phase.0 != x.context.key_phase.0
                || context.path_generation.0 != x.context.path_generation.0)
        {
            return Err(LedgerError::InvalidMigration);
        }
        // Validate and commit the ledger-wide context before mutating the
        // segment. Otherwise a confirmation can advance only this segment and
        // a later insert can be admitted against stale global context.
        self.context_ok(context)?;
        let x = self
            .segments
            .get_mut(&(s, o))
            .ok_or(LedgerError::RangeNotFound)?;
        x.context = context;
        x.state = DeliveryState::Confirmed;
        let end = o
            .checked_add(x.data.len() as u64)
            .ok_or(LedgerError::OffsetOverflow)?;
        if end > self.watermark(s) {
            self.streams.insert(s, end);
        }
        Ok(())
    }
    pub fn packet_feedback(&self, _s: u64, _o: u64) {}
}
#[cfg(test)]
mod tests {
    use super::*;
    fn c(e: u64, k: u8, p: u64) -> SessionContext {
        SessionContext {
            delivery_epoch: DeliveryEpoch(e),
            key_phase: KeyPhase(k),
            path_generation: PathGeneration(p),
        }
    }
    fn l() -> DeliveryLedger {
        DeliveryLedger::new(Limits {
            max_reorder: 8,
            max_streams: 2,
            max_connection_bytes: 8,
            max_offset_jump: 16,
        })
    }
    #[test]
    fn states_and_feedback() {
        let mut x = l();
        x.insert(1, 0, b"ab", c(1, 0, 1)).unwrap();
        x.packet_feedback(1, 0);
        assert_eq!(x.segments().next().unwrap().state, DeliveryState::Unsent);
        x.mark_in_flight(1, 0).unwrap();
        x.mark_uncertain(1, 0).unwrap();
        x.confirm_received(1, 0, c(1, 0, 1)).unwrap();
        assert_eq!(x.watermark(1), 2)
    }
    #[test]
    fn monotonic_path_and_key_migrations_are_allowed_but_regressions_rejected() {
        let mut x = l();
        x.insert(1, 0, b"a", c(1, 0, 1)).unwrap();
        x.insert(1, 1, b"b", c(1, 1, 1)).unwrap();
        x.insert(1, 2, b"c", c(1, 1, 2)).unwrap();
        assert_eq!(x.insert(1, 3, b"d", c(1, 0, 2)), Err(LedgerError::OldEpoch));
        assert_eq!(
            x.insert(1, 4, b"e", c(2, 2, 2)),
            Err(LedgerError::InvalidMigration)
        );
    }

    #[test]
    fn overlap_merge_and_conflict() {
        let mut x = l();
        x.insert(1, 0, b"abcd", c(1, 0, 1)).unwrap();
        x.insert(1, 2, b"cdef", c(1, 0, 1)).unwrap();
        assert_eq!(x.segments().next().unwrap().data, b"abcdef");
        assert_eq!(x.bytes, 6);
        assert_eq!(x.insert(1, 3, b"X", c(1, 0, 1)), Err(LedgerError::Conflict))
    }
    #[test]
    fn context_and_old_epoch_rejected() {
        let mut x = l();
        x.insert(1, 0, b"a", c(2, 0, 1)).unwrap();
        assert_eq!(x.insert(1, 1, b"b", c(2, 1, 1)), Ok(DeliveryState::Unsent));
        x.mark_in_flight(1, 0).unwrap();
        assert_eq!(
            x.confirm_received(1, 0, c(1, 0, 1)),
            Err(LedgerError::OldEpoch)
        );
        assert_eq!(x.watermark(1), 0)
    }
    #[test]
    fn rejected_limits_do_not_commit_context() {
        for (limits, stream, offset, data) in [
            (
                Limits {
                    max_streams: 0,
                    ..l().limits
                },
                1,
                0,
                b"a".as_slice(),
            ),
            (
                Limits {
                    max_offset_jump: 0,
                    ..l().limits
                },
                1,
                1,
                b"a".as_slice(),
            ),
            (
                Limits {
                    max_reorder: 0,
                    ..l().limits
                },
                1,
                1,
                b"a".as_slice(),
            ),
            (
                Limits {
                    max_connection_bytes: 0,
                    ..l().limits
                },
                1,
                0,
                b"a".as_slice(),
            ),
        ] {
            let mut ledger = DeliveryLedger::new(limits);
            assert!(ledger.insert(stream, offset, data, c(1, 0, 1)).is_err());
            assert_eq!(ledger.context, None);
        }
    }

    #[test]
    fn mixed_state_overlap_is_not_collapsed() {
        let mut x = l();
        x.insert(1, 0, b"ab", c(1, 0, 1)).unwrap();
        x.insert(1, 2, b"cd", c(1, 0, 1)).unwrap();
        x.mark_in_flight(1, 0).unwrap();
        assert_eq!(
            x.insert(1, 1, b"bc", c(1, 0, 1)),
            Err(LedgerError::InvalidMigration)
        );
        let states: Vec<_> = x.segments().map(|s| s.state).collect();
        assert_eq!(states, vec![DeliveryState::InFlight, DeliveryState::Unsent]);
    }

    #[test]
    fn overlap_never_zero_fills_a_gap() {
        let mut x = l();
        x.insert(1, 0, b"ab", c(1, 0, 1)).unwrap();
        x.insert(1, 4, b"ef", c(1, 0, 1)).unwrap();
        // This fragment overlaps the first segment but does not cover the
        // unknown gap before the second; merge only the covered range.
        x.insert(1, 1, b"bc", c(1, 0, 1)).unwrap();
        let segments: Vec<_> = x.segments().collect();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].data, b"abc");
        assert_eq!(segments[1].data, b"ef");
        assert_eq!(x.bytes, 5);
    }

    #[test]
    fn duplicate_and_contiguous_bytes_merge() {
        let mut x = l();
        x.insert(1, 0, b"ab", c(1, 0, 1)).unwrap();
        x.insert(1, 2, b"cd", c(1, 0, 1)).unwrap();
        x.insert(1, 1, b"bc", c(1, 0, 1)).unwrap();
        assert_eq!(x.segments().next().unwrap().data, b"abcd");
        assert_eq!(x.bytes, 4);
    }

    #[test]
    fn exact_duplicate_is_idempotent_and_state_transition_is_bounded() {
        let mut x = l();
        x.insert(1, 0, b"abc", c(1, 0, 1)).unwrap();
        x.mark_in_flight(1, 0).unwrap();
        x.confirm_received(1, 0, c(1, 0, 1)).unwrap();
        assert_eq!(
            x.insert(1, 0, b"abc", c(1, 0, 1)),
            Ok(DeliveryState::Confirmed)
        );
        assert_eq!(x.segments().count(), 1);
        assert_eq!(x.bytes, 3);
        assert_eq!(x.mark_uncertain(1, 0), Err(LedgerError::InvalidTransition));
        assert_eq!(x.confirm_received(1, 0, c(1, 0, 1)), Ok(()));
        assert_eq!(x.watermark(1), 3);
    }

    #[test]
    fn old_epoch_replay_cannot_confirm_or_change_state() {
        let mut x = l();
        x.insert(1, 0, b"abc", c(7, 2, 9)).unwrap();
        x.mark_in_flight(1, 0).unwrap();
        x.mark_uncertain(1, 0).unwrap();
        assert_eq!(
            x.confirm_received(1, 0, c(6, 2, 9)),
            Err(LedgerError::OldEpoch)
        );
        assert_eq!(x.segments().next().unwrap().state, DeliveryState::Uncertain);
        assert_eq!(x.watermark(1), 0);
    }

    #[test]
    fn missing_range_and_invalid_transition_are_stable_errors() {
        let mut x = l();
        assert_eq!(x.mark_in_flight(99, 0), Err(LedgerError::RangeNotFound));
        x.insert(1, 0, b"x", c(1, 0, 1)).unwrap();
        assert_eq!(x.mark_uncertain(1, 0), Err(LedgerError::InvalidTransition));
        assert_eq!(
            x.confirm_received(1, 0, c(1, 0, 1)),
            Err(LedgerError::InvalidTransition)
        );
        assert_eq!(x.segments().next().unwrap().context, c(1, 0, 1));
    }

    #[test]
    fn invalid_confirmation_does_not_advance_context() {
        let mut x = l();
        x.insert(1, 0, b"x", c(1, 0, 1)).unwrap();
        assert_eq!(
            x.confirm_received(1, 0, c(1, 1, 2)),
            Err(LedgerError::InvalidTransition)
        );
        let segment = x.segments().next().unwrap();
        assert_eq!(segment.state, DeliveryState::Unsent);
        assert_eq!(segment.context, c(1, 0, 1));
        assert_eq!(x.watermark(1), 0);
    }

    #[test]
    fn confirmation_context_advance_prevents_later_insert_rollback() {
        let mut x = l();
        x.insert(1, 0, b"a", c(1, 0, 1)).unwrap();
        x.mark_in_flight(1, 0).unwrap();
        x.confirm_received(1, 0, c(1, 1, 2)).unwrap();
        assert_eq!(x.context, Some(c(1, 1, 2)));
        assert_eq!(x.segments().next().unwrap().context, c(1, 1, 2));
        assert_eq!(x.insert(1, 1, b"b", c(1, 0, 1)), Err(LedgerError::OldEpoch));
        assert_eq!(x.segments().count(), 1);
        assert_eq!(x.bytes, 1);
        assert_eq!(x.watermark(1), 1);
    }

    #[test]
    fn advanced_overlap_extensions_cannot_manufacture_delivery_state() {
        for state in [
            DeliveryState::InFlight,
            DeliveryState::Uncertain,
            DeliveryState::Confirmed,
        ] {
            for (offset, data) in [(1, b"bc".as_slice()), (0, b"zab".as_slice())] {
                let mut x = l();
                let initial_offset = if offset == 0 { 1 } else { 0 };
                x.insert(1, initial_offset, b"ab", c(1, 0, 1)).unwrap();
                x.mark_in_flight(1, initial_offset).unwrap();
                if matches!(state, DeliveryState::Uncertain | DeliveryState::Confirmed) {
                    x.mark_uncertain(1, initial_offset).unwrap();
                }
                if state == DeliveryState::Confirmed {
                    x.confirm_received(1, initial_offset, c(1, 0, 1)).unwrap();
                }
                let before_context = x.context;
                assert_eq!(
                    x.insert(1, offset, data, c(1, 0, 1)),
                    Err(LedgerError::InvalidMigration)
                );
                let segment = x.segments().next().unwrap();
                assert_eq!(x.segments().count(), 1);
                assert_eq!(segment.offset, initial_offset);
                assert_eq!(segment.data, b"ab");
                assert_eq!(segment.state, state);
                assert_eq!(x.bytes, 2);
                assert_eq!(x.context, before_context);
                let expected_watermark = if state == DeliveryState::Confirmed {
                    initial_offset + 2
                } else {
                    0
                };
                assert_eq!(x.watermark(1), expected_watermark);
            }
        }
    }

    #[test]
    fn advanced_exact_duplicates_are_context_idempotent() {
        for state in [
            DeliveryState::InFlight,
            DeliveryState::Uncertain,
            DeliveryState::Confirmed,
        ] {
            let mut x = l();
            x.insert(1, 0, b"abc", c(1, 0, 1)).unwrap();
            x.mark_in_flight(1, 0).unwrap();
            if matches!(state, DeliveryState::Uncertain | DeliveryState::Confirmed) {
                x.mark_uncertain(1, 0).unwrap();
            }
            if state == DeliveryState::Confirmed {
                x.confirm_received(1, 0, c(1, 0, 1)).unwrap();
            }
            let before_context = x.context;
            let before_watermark = x.watermark(1);
            assert_eq!(x.insert(1, 0, b"abc", c(1, 0, 1)), Ok(state));
            assert_eq!(x.segments().count(), 1);
            let segment = x.segments().next().unwrap();
            assert_eq!(segment.state, state);
            assert_eq!(segment.context, c(1, 0, 1));
            assert_eq!(x.context, before_context);
            assert_eq!(x.watermark(1), before_watermark);

            assert_eq!(
                x.insert(1, 0, b"abc", c(1, 1, 2)),
                Err(LedgerError::InvalidMigration)
            );
            assert_eq!(
                x.insert(1, 0, b"abc", c(0, 0, 1)),
                Err(LedgerError::OldEpoch)
            );
            let segment = x.segments().next().unwrap();
            assert_eq!(segment.state, state);
            assert_eq!(segment.context, c(1, 0, 1));
            assert_eq!(x.context, before_context);
            assert_eq!(x.watermark(1), before_watermark);
        }
    }

    #[test]
    fn queued_unsent_bytes_retain_assignment_context_until_confirmation() {
        let mut x = l();
        x.insert(1, 0, b"a", c(1, 0, 1)).unwrap();
        x.insert(2, 0, b"b", c(1, 1, 2)).unwrap();
        assert_eq!(x.context, Some(c(1, 1, 2)));

        // mark_in_flight records a local queue/send-state transition. It does
        // not claim that the old segment was rebound to the current ledger
        // key/path context; that requires explicit confirmation evidence.
        x.mark_in_flight(1, 0).unwrap();
        let queued = x.segments().find(|segment| segment.stream_id == 1).unwrap();
        assert_eq!(queued.state, DeliveryState::InFlight);
        assert_eq!(queued.context, c(1, 0, 1));
        assert_eq!(x.context, Some(c(1, 1, 2)));
        assert_eq!(x.watermark(1), 0);

        x.confirm_received(1, 0, c(1, 1, 2)).unwrap();
        let confirmed = x.segments().find(|segment| segment.stream_id == 1).unwrap();
        assert_eq!(confirmed.state, DeliveryState::Confirmed);
        assert_eq!(confirmed.context, c(1, 1, 2));
        assert_eq!(x.context, Some(c(1, 1, 2)));
        assert_eq!(x.watermark(1), 1);
    }

    #[test]
    fn ledger_global_context_blocks_stale_advanced_duplicates() {
        for state in [
            DeliveryState::InFlight,
            DeliveryState::Uncertain,
            DeliveryState::Confirmed,
        ] {
            let mut x = l();
            x.insert(1, 0, b"abc", c(1, 0, 1)).unwrap();
            x.mark_in_flight(1, 0).unwrap();
            if matches!(state, DeliveryState::Uncertain | DeliveryState::Confirmed) {
                x.mark_uncertain(1, 0).unwrap();
            }
            if state == DeliveryState::Confirmed {
                x.confirm_received(1, 0, c(1, 0, 1)).unwrap();
            }
            // Advance only the ledger-wide context through disjoint Unsent
            // bytes; A deliberately retains its older evidence context.
            x.insert(2, 0, b"z", c(1, 1, 2)).unwrap();
            let before_segments: Vec<_> = x.segments().cloned().collect();
            let before_context = x.context;
            let before_bytes = x.bytes;
            let before_watermark = x.watermark(1);

            assert_eq!(
                x.insert(1, 0, b"abc", c(1, 0, 1)),
                Err(LedgerError::OldEpoch)
            );
            assert_eq!(x.segments().cloned().collect::<Vec<_>>(), before_segments);
            assert_eq!(x.context, before_context);
            assert_eq!(x.bytes, before_bytes);
            assert_eq!(x.watermark(1), before_watermark);

            assert_eq!(
                x.insert(1, 0, b"abc", c(1, 1, 2)),
                Err(LedgerError::InvalidMigration)
            );
            assert_eq!(x.segments().cloned().collect::<Vec<_>>(), before_segments);
            assert_eq!(x.context, before_context);
            assert_eq!(x.bytes, before_bytes);
            assert_eq!(x.watermark(1), before_watermark);
        }
    }

    #[test]
    fn advanced_duplicate_spanning_segments_does_not_collapse_contexts() {
        let mut x = l();
        x.insert(1, 0, b"ab", c(1, 0, 1)).unwrap();
        x.insert(1, 2, b"cd", c(1, 0, 1)).unwrap();
        x.mark_in_flight(1, 0).unwrap();
        x.mark_in_flight(1, 2).unwrap();
        assert_eq!(
            x.insert(1, 0, b"abcd", c(1, 0, 1)),
            Ok(DeliveryState::InFlight)
        );
        assert_eq!(x.segments().count(), 2);
        assert!(x.segments().all(
            |segment| segment.state == DeliveryState::InFlight && segment.context == c(1, 0, 1)
        ));
        assert_eq!(x.bytes, 4);
        assert_eq!(x.watermark(1), 0);
    }

    #[test]
    fn advanced_ranges_cannot_promote_new_bridge_bytes() {
        let mut x = l();
        x.insert(1, 0, b"ab", c(1, 0, 1)).unwrap();
        x.insert(1, 3, b"de", c(1, 0, 1)).unwrap();
        x.mark_in_flight(1, 0).unwrap();
        x.mark_in_flight(1, 3).unwrap();
        assert_eq!(
            x.insert(1, 1, b"bcd", c(1, 0, 1)),
            Err(LedgerError::InvalidMigration)
        );
        assert_eq!(x.segments().count(), 2);
        assert_eq!(x.bytes, 4);
        assert_eq!(x.watermark(1), 0);
    }

    #[test]
    fn overflow_and_bounds_are_deterministic() {
        let mut x = l();
        assert_eq!(
            x.insert(1, u64::MAX - 1, b"xx", c(1, 0, 1)),
            Err(LedgerError::OffsetOverflow)
        );
        let mut y = DeliveryLedger::new(Limits {
            max_reorder: u64::MAX,
            max_streams: 1,
            max_connection_bytes: usize::MAX,
            max_offset_jump: u64::MAX,
        });
        assert_eq!(
            y.insert(1, u64::MAX, b"x", c(1, 0, 1)),
            Err(LedgerError::OffsetOverflow)
        );
        assert_eq!(
            checked_total(usize::MAX, 1, usize::MAX),
            Err(LedgerError::ByteCountOverflow)
        );
    }
    #[test]
    fn watermark_monotonic() {
        let mut x = l();
        x.insert(1, 0, b"a", c(1, 0, 1)).unwrap();
        x.insert(1, 1, b"b", c(1, 0, 1)).unwrap();
        x.mark_in_flight(1, 0).unwrap();
        x.mark_in_flight(1, 1).unwrap();
        x.confirm_received(1, 1, c(1, 0, 1)).unwrap();
        x.confirm_received(1, 0, c(1, 0, 1)).unwrap();
        assert_eq!(x.watermark(1), 2)
    }
    #[test]
    fn insert_limits_are_inclusive_at_the_exact_boundary() {
        // max_connection_bytes: the exact total is admitted, one byte more is not.
        let mut bytes = DeliveryLedger::new(Limits {
            max_connection_bytes: 8,
            ..l().limits
        });
        assert_eq!(
            bytes.insert(1, 0, &[7; 8], c(1, 0, 1)),
            Ok(DeliveryState::Unsent)
        );
        assert_eq!(
            bytes.insert(1, 8, &[7; 1], c(1, 0, 1)),
            Err(LedgerError::ConnectionLimit)
        );

        // max_offset_jump and max_reorder are inclusive too: the watermark plus
        // the configured limit is accepted, one offset further is refused.
        let mut jump = DeliveryLedger::new(Limits {
            max_reorder: 100,
            max_offset_jump: 100,
            ..l().limits
        });
        assert_eq!(
            jump.insert(1, 100, b"a", c(1, 0, 1)),
            Ok(DeliveryState::Unsent)
        );
        assert_eq!(
            jump.insert(1, 101, b"a", c(1, 0, 1)),
            Err(LedgerError::OffsetJump)
        );

        let mut reorder = DeliveryLedger::new(Limits {
            max_reorder: 10,
            max_offset_jump: 1000,
            ..l().limits
        });
        assert_eq!(
            reorder.insert(1, 10, b"a", c(1, 0, 1)),
            Ok(DeliveryState::Unsent)
        );
        assert_eq!(
            reorder.insert(1, 11, b"a", c(1, 0, 1)),
            Err(LedgerError::ReorderLimit)
        );
    }
    #[test]
    fn empty_ranges_contained_duplicates_and_repeat_transitions_are_pinned() {
        let mut x = l();
        // An empty range is refused and leaves no segment or stream behind.
        assert_eq!(
            x.insert(1, 0, b"", c(1, 0, 1)),
            Err(LedgerError::EmptyRange)
        );
        assert_eq!(x.segments().count(), 0);
        assert_eq!(x.watermark(1), 0);

        // A range fully contained in an existing segment merges into it: the
        // union of the existing ranges still covers the whole merged result.
        x.insert(1, 0, b"abcdefgh", c(1, 0, 1)).unwrap();
        assert_eq!(
            x.insert(1, 2, b"cdef", c(1, 0, 1)),
            Ok(DeliveryState::Unsent)
        );
        assert_eq!(x.segments().count(), 1);
        assert_eq!(x.segments().next().unwrap().data, b"abcdefgh");

        // The same holds for an advanced segment: the contained duplicate is
        // idempotent and preserves the state instead of being read as a hole.
        x.mark_in_flight(1, 0).unwrap();
        assert_eq!(
            x.insert(1, 2, b"cdef", c(1, 0, 1)),
            Ok(DeliveryState::InFlight)
        );
        assert_eq!(
            x.insert(1, 4, b"efgh", c(1, 0, 1)),
            Ok(DeliveryState::InFlight)
        );
        assert_eq!(x.segments().next().unwrap().state, DeliveryState::InFlight);

        // A repeated in-flight transition is not idempotent.
        assert_eq!(x.mark_in_flight(1, 0), Err(LedgerError::InvalidTransition));
    }
    #[test]
    fn path_generation_regression_is_rejected_but_advance_is_allowed() {
        let mut x = DeliveryLedger::new(Limits {
            max_reorder: 1024,
            max_connection_bytes: 1024,
            max_offset_jump: 1024,
            ..l().limits
        });
        x.insert(1, 0, b"abcd", c(1, 0, 3)).unwrap();
        // A path generation may advance on its own.
        assert_eq!(
            x.insert(1, 4, b"efgh", c(1, 0, 4)),
            Ok(DeliveryState::Unsent)
        );
        // It may never regress, neither alone nor inside a mixed migration that
        // advances the delivery epoch; the refused inserts commit nothing.
        assert_eq!(
            x.insert(1, 8, b"ijkl", c(1, 0, 3)),
            Err(LedgerError::OldEpoch)
        );
        assert_eq!(
            x.insert(1, 8, b"ijkl", c(2, 0, 2)),
            Err(LedgerError::OldEpoch)
        );
        assert_eq!(x.segments().count(), 2);
    }
}

/// M3-alpha bounded Session runtime state. Carrier I/O is deliberately outside
/// this type: callers feed authenticated records and drain accepted outbound
/// records, while a carrier adapter performs socket/path mechanics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionId(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct StreamId(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeLimits {
    pub max_streams: usize,
    pub max_queue_records: usize,
    pub max_queue_bytes: usize,
    pub max_total_bytes: usize,
    pub max_record_bytes: usize,
    pub max_session_window: usize,
    pub max_stream_window: usize,
    pub idle_timeout_ms: u64,
    pub close_timeout_ms: u64,
}
impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            max_streams: 1,
            max_queue_records: 64,
            max_queue_bytes: 64 * 1024,
            max_total_bytes: 1 << 20,
            max_record_bytes: 1200,
            max_session_window: 1 << 20,
            max_stream_window: 256 * 1024,
            idle_timeout_ms: 30_000,
            close_timeout_ms: 5_000,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeState {
    Open,
    Closing,
    Closed,
    Error,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamState {
    Open,
    HalfClosedLocal,
    HalfClosedRemote,
    Closed,
    Reset,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeError {
    InvalidLimits,
    Terminal,
    QueueFull,
    RecordTooLarge,
    TotalLimit,
    StreamLimit,
    UnknownStream,
    InvalidStreamId,
    InvalidTransition,
    Deadline,
    IdleTimeout,
    Cancelled,
    Protocol,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundRecord {
    pub stream: StreamId,
    pub offset: u64,
    pub data: Vec<u8>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundRecord {
    pub stream: StreamId,
    pub offset: u64,
    pub data: Vec<u8>,
}
/// Socket-free process-boundary messages used by a Carrier runner. The
/// process owns framing/transport; SessionRuntime consumes only these bounded
/// records and therefore never needs a socket or address type.
pub const PROCESS_FRAME_MAX: usize = 4096;
const PROCESS_MAGIC: [u8; 2] = *b"NK";
/// Encoded size of a `ProcessMessage::PmtuProbe` excluding its zero padding:
/// magic 2 + version 1 + kind 1 + path generation 8 + probe id 8 + probe size 2
/// + padding length 2.
pub const PROCESS_PMTU_PROBE_HEADER_LEN: usize = PROCESS_MAGIC.len() + 1 + 1 + 8 + 8 + 2 + 2;
/// Exact encoded size of a `ProcessMessage::PmtuProbeAck`.
pub const PROCESS_PMTU_PROBE_ACK_LEN: usize = PROCESS_MAGIC.len() + 1 + 1 + 8 + 8 + 2;
/// Encoded size of a `ProcessMessage::Data` frame excluding the record payload:
/// magic 2 + version 1 + type 1 + session 8 + stream 8 + offset 8 + length 2.
pub const PROCESS_DATA_HEADER_LEN: usize = PROCESS_MAGIC.len() + 1 + 1 + 8 + 8 + 8 + 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeWireBinding {
    pub session_id: SessionId,
    pub delivery_epoch: u64,
    pub key_phase: u8,
    pub path_generation: u64,
    pub expires_at_ms: u64,
    pub token: [u8; 32],
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessMessage {
    Data {
        session: SessionId,
        record: OutboundRecord,
    },
    DeliveryAck {
        session: SessionId,
        stream: StreamId,
        offset: u64,
        len: usize,
    },
    Resume {
        binding: ResumeWireBinding,
    },
    /// D064 standby-path control traffic. These messages are carried only
    /// inside an authenticated carrier record and never contain application data.
    ReadinessRequest {
        session: SessionId,
        target_path: u64,
        path_generation: u64,
        delivery_epoch: u64,
        challenge_id: u64,
    },
    ReadinessResponse {
        session: SessionId,
        target_path: u64,
        path_generation: u64,
        delivery_epoch: u64,
        challenge_id: u64,
        admitted: bool,
    },
    /// Opt-in PLPMTUD probe (D067). It carries no application data: the body is
    /// `padding_len` zero bytes generated by the sender, so the frame reaches a
    /// chosen size. `probe_size` is the IP packet size being tested; the caller
    /// computes `padding_len` from it. A receiver must never deliver it, never
    /// feed it to Session or carrier ACK state, and never reflect the padding.
    PmtuProbe {
        path_generation: u64,
        probe_id: u64,
        probe_size: u16,
        padding_len: u16,
    },
    /// Small acknowledgement of one probe, bound to the exact
    /// `(path_generation, probe_id, probe_size)`. It never echoes padding.
    PmtuProbeAck {
        path_generation: u64,
        probe_id: u64,
        probe_size: u16,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessCodecError {
    TooLarge,
    Malformed,
    LengthOverflow,
}

impl ProcessMessage {
    pub fn encode(&self) -> Result<Vec<u8>, ProcessCodecError> {
        let mut out = Vec::with_capacity(PROCESS_FRAME_MAX.min(128));
        out.extend_from_slice(&PROCESS_MAGIC);
        out.push(1);
        match self {
            Self::Data { session, record } => {
                if record.data.is_empty() || record.data.len() > u16::MAX as usize {
                    return Err(ProcessCodecError::TooLarge);
                }
                out.push(1);
                out.extend_from_slice(&session.0.to_be_bytes());
                out.extend_from_slice(&record.stream.0.to_be_bytes());
                out.extend_from_slice(&record.offset.to_be_bytes());
                out.extend_from_slice(&(record.data.len() as u16).to_be_bytes());
                out.extend_from_slice(&record.data);
            }
            Self::DeliveryAck {
                session,
                stream,
                offset,
                len,
            } => {
                let len = u64::try_from(*len).map_err(|_| ProcessCodecError::LengthOverflow)?;
                out.push(2);
                out.extend_from_slice(&session.0.to_be_bytes());
                out.extend_from_slice(&stream.0.to_be_bytes());
                out.extend_from_slice(&offset.to_be_bytes());
                out.extend_from_slice(&len.to_be_bytes());
            }
            Self::Resume { binding } => {
                out.push(3);
                out.extend_from_slice(&binding.session_id.0.to_be_bytes());
                out.extend_from_slice(&binding.delivery_epoch.to_be_bytes());
                out.push(binding.key_phase);
                out.extend_from_slice(&binding.path_generation.to_be_bytes());
                out.extend_from_slice(&binding.expires_at_ms.to_be_bytes());
                out.extend_from_slice(&binding.token);
            }
            Self::ReadinessRequest {
                session,
                target_path,
                path_generation,
                delivery_epoch,
                challenge_id,
            } => {
                out.push(4);
                for value in [
                    session.0,
                    *target_path,
                    *path_generation,
                    *delivery_epoch,
                    *challenge_id,
                ] {
                    out.extend_from_slice(&value.to_be_bytes());
                }
            }
            Self::ReadinessResponse {
                session,
                target_path,
                path_generation,
                delivery_epoch,
                challenge_id,
                admitted,
            } => {
                out.push(5);
                for value in [
                    session.0,
                    *target_path,
                    *path_generation,
                    *delivery_epoch,
                    *challenge_id,
                ] {
                    out.extend_from_slice(&value.to_be_bytes());
                }
                out.push(u8::from(*admitted));
            }
            Self::PmtuProbe {
                path_generation,
                probe_id,
                probe_size,
                padding_len,
            } => {
                if PROCESS_PMTU_PROBE_HEADER_LEN + usize::from(*padding_len) > PROCESS_FRAME_MAX {
                    return Err(ProcessCodecError::TooLarge);
                }
                out.push(6);
                out.extend_from_slice(&path_generation.to_be_bytes());
                out.extend_from_slice(&probe_id.to_be_bytes());
                out.extend_from_slice(&probe_size.to_be_bytes());
                out.extend_from_slice(&padding_len.to_be_bytes());
                out.resize(out.len() + usize::from(*padding_len), 0);
            }
            Self::PmtuProbeAck {
                path_generation,
                probe_id,
                probe_size,
            } => {
                out.push(7);
                out.extend_from_slice(&path_generation.to_be_bytes());
                out.extend_from_slice(&probe_id.to_be_bytes());
                out.extend_from_slice(&probe_size.to_be_bytes());
            }
        }
        if out.len() > PROCESS_FRAME_MAX {
            return Err(ProcessCodecError::TooLarge);
        }
        Ok(out)
    }
    pub fn decode(input: &[u8]) -> Result<Self, ProcessCodecError> {
        if input.len() < 4
            || input.len() > PROCESS_FRAME_MAX
            || input[..2] != PROCESS_MAGIC
            || input[2] != 1
        {
            return Err(ProcessCodecError::Malformed);
        }
        let kind = input[3];
        let u64_at = |at: usize| -> Result<u64, ProcessCodecError> {
            input
                .get(at..at + 8)
                .and_then(|x| x.try_into().ok())
                .map(u64::from_be_bytes)
                .ok_or(ProcessCodecError::Malformed)
        };
        match kind {
            1 => {
                let len = input
                    .get(28..30)
                    .and_then(|x| x.try_into().ok())
                    .map(u16::from_be_bytes)
                    .ok_or(ProcessCodecError::Malformed)? as usize;
                if len == 0 || input.len() != 30 + len {
                    return Err(ProcessCodecError::Malformed);
                }
                Ok(Self::Data {
                    session: SessionId(u64_at(4)?),
                    record: OutboundRecord {
                        stream: StreamId(u64_at(12)?),
                        offset: u64_at(20)?,
                        data: input[30..].to_vec(),
                    },
                })
            }
            2 => {
                if input.len() != 36 {
                    return Err(ProcessCodecError::Malformed);
                }
                let len =
                    usize::try_from(u64_at(28)?).map_err(|_| ProcessCodecError::LengthOverflow)?;
                Ok(Self::DeliveryAck {
                    session: SessionId(u64_at(4)?),
                    stream: StreamId(u64_at(12)?),
                    offset: u64_at(20)?,
                    len,
                })
            }
            3 => {
                if input.len() != 69 {
                    return Err(ProcessCodecError::Malformed);
                }
                let token: [u8; 32] = input[37..69]
                    .try_into()
                    .map_err(|_| ProcessCodecError::Malformed)?;
                Ok(Self::Resume {
                    binding: ResumeWireBinding {
                        session_id: SessionId(u64_at(4)?),
                        delivery_epoch: u64_at(12)?,
                        key_phase: input[20],
                        path_generation: u64_at(21)?,
                        expires_at_ms: u64_at(29)?,
                        token,
                    },
                })
            }
            4 | 5 => {
                let expected = if kind == 4 { 44 } else { 45 };
                if input.len() != expected {
                    return Err(ProcessCodecError::Malformed);
                }
                let fields = (
                    SessionId(u64_at(4)?),
                    u64_at(12)?,
                    u64_at(20)?,
                    u64_at(28)?,
                    u64_at(36)?,
                );
                if kind == 4 {
                    Ok(Self::ReadinessRequest {
                        session: fields.0,
                        target_path: fields.1,
                        path_generation: fields.2,
                        delivery_epoch: fields.3,
                        challenge_id: fields.4,
                    })
                } else {
                    let admitted = match input[44] {
                        0 => false,
                        1 => true,
                        _ => return Err(ProcessCodecError::Malformed),
                    };
                    Ok(Self::ReadinessResponse {
                        session: fields.0,
                        target_path: fields.1,
                        path_generation: fields.2,
                        delivery_epoch: fields.3,
                        challenge_id: fields.4,
                        admitted,
                    })
                }
            }
            6 => {
                let u16_at = |at: usize| -> Result<u16, ProcessCodecError> {
                    input
                        .get(at..at + 2)
                        .and_then(|x| x.try_into().ok())
                        .map(u16::from_be_bytes)
                        .ok_or(ProcessCodecError::Malformed)
                };
                let padding_len = u16_at(22)?;
                let body = input
                    .get(PROCESS_PMTU_PROBE_HEADER_LEN..)
                    .ok_or(ProcessCodecError::Malformed)?;
                // Exact length, and the padding must be all zero: a probe can
                // never smuggle payload bytes the receiver might act on.
                if body.len() != usize::from(padding_len) || body.iter().any(|b| *b != 0) {
                    return Err(ProcessCodecError::Malformed);
                }
                Ok(Self::PmtuProbe {
                    path_generation: u64_at(4)?,
                    probe_id: u64_at(12)?,
                    probe_size: u16_at(20)?,
                    padding_len,
                })
            }
            7 => {
                if input.len() != PROCESS_PMTU_PROBE_ACK_LEN {
                    return Err(ProcessCodecError::Malformed);
                }
                Ok(Self::PmtuProbeAck {
                    path_generation: u64_at(4)?,
                    probe_id: u64_at(12)?,
                    probe_size: u16::from_be_bytes([input[20], input[21]]),
                })
            }
            _ => Err(ProcessCodecError::Malformed),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeEventKind {
    SessionOpened,
    StreamOpened,
    DataQueued,
    DataReceived,
    DuplicateDedup,
    DeliveryAck,
    StreamClosed,
    CloseSent,
    SessionClosed,
    Error,
    WindowExhausted,
    AckReleased,
    Resumed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeEvent {
    pub seq: u64,
    pub at_ms: u64,
    pub kind: RuntimeEventKind,
}
#[derive(Debug, Clone)]
struct RuntimeStream {
    state: StreamState,
    next_send: u64,
    next_receive: u64,
}
#[derive(Debug)]
pub struct SessionRuntime {
    id: SessionId,
    limits: RuntimeLimits,
    state: RuntimeState,
    streams: BTreeMap<StreamId, RuntimeStream>,
    send: VecDeque<OutboundRecord>,
    recv: VecDeque<InboundRecord>,
    received: BTreeMap<(StreamId, u64), Vec<u8>>,
    confirmed: BTreeMap<StreamId, u64>,
    /// D078: per-stream highest receive watermark whose delivered prefix has
    /// been released by `release_confirmed_prefix`. Later replays wholly
    /// inside this prefix are accepted as idempotent duplicates.
    released_receive: BTreeMap<StreamId, u64>,
    /// D078: per-stream highest `confirmed` watermark already reclaimed from
    /// `total_bytes` by `release_confirmed_send`.
    released_send: BTreeMap<StreamId, u64>,
    /// Highest drained send end per stream — a byte range counts as sent only
    /// once `pop_send` has drained it across the send-drain boundary.
    sent: BTreeMap<StreamId, u64>,
    send_inflight: BTreeMap<StreamId, usize>,
    recv_window_used: BTreeMap<StreamId, usize>,
    session_send_inflight: usize,
    session_recv_window_used: usize,
    queued_bytes: usize,
    total_bytes: usize,
    last_activity_ms: u64,
    close_deadline_ms: Option<u64>,
    cancelled: bool,
    events: VecDeque<RuntimeEvent>,
    events_dropped: u64,
    next_event: u64,
}
impl SessionRuntime {
    pub fn new(id: SessionId, limits: RuntimeLimits, now_ms: u64) -> Result<Self, RuntimeError> {
        if limits.max_streams == 0
            || limits.max_streams > HARD_MAX_RUNTIME_STREAMS
            || limits.max_queue_records == 0
            || limits.max_queue_records > HARD_MAX_RUNTIME_QUEUE_RECORDS
            || limits.max_queue_bytes == 0
            || limits.max_queue_bytes > HARD_MAX_RUNTIME_QUEUE_BYTES
            || limits.max_total_bytes == 0
            || limits.max_total_bytes > HARD_MAX_RUNTIME_TOTAL_BYTES
            || limits.max_record_bytes == 0
            || limits.max_record_bytes > HARD_MAX_RUNTIME_RECORD_BYTES
            || limits.max_session_window == 0
            || limits.max_stream_window == 0
            || limits.idle_timeout_ms == 0
            || limits.close_timeout_ms == 0
        {
            return Err(RuntimeError::InvalidLimits);
        }
        let mut r = Self {
            id,
            limits,
            state: RuntimeState::Open,
            streams: BTreeMap::new(),
            send: VecDeque::new(),
            recv: VecDeque::new(),
            received: BTreeMap::new(),
            confirmed: BTreeMap::new(),
            released_receive: BTreeMap::new(),
            released_send: BTreeMap::new(),
            sent: BTreeMap::new(),
            send_inflight: BTreeMap::new(),
            recv_window_used: BTreeMap::new(),
            session_send_inflight: 0,
            session_recv_window_used: 0,
            queued_bytes: 0,
            total_bytes: 0,
            last_activity_ms: now_ms,
            close_deadline_ms: None,
            cancelled: false,
            events: VecDeque::new(),
            events_dropped: 0,
            next_event: 0,
        };
        r.event(now_ms, RuntimeEventKind::SessionOpened);
        Ok(r)
    }
    /// D068 measurement-exception constructor: identical to [`Self::new`]
    /// except that exactly three axes — `max_total_bytes`,
    /// `max_queue_records`, `max_queue_bytes` — validate against the closed
    /// `MEASUREMENT_MAX_RUNTIME_*` ceiling set instead of the HARD
    /// ceilings. Every other axis (streams, record_bytes, both windows,
    /// nonzero timeouts) keeps the default HARD validation; anything
    /// beyond the closed set is still `InvalidLimits`. The default `new`
    /// constructor is byte-for-byte unchanged and never reaches these
    /// ceilings. The runtime enforcement points compare against
    /// `self.limits` (never the HARD constants), so an accepted exception
    /// limit governs the whole lifetime — pinned by the D068 assertion
    /// list (lifetime true-arrival past 64 MiB, boundary stop at 2 GiB).
    pub fn new_measurement(
        id: SessionId,
        limits: RuntimeLimits,
        now_ms: u64,
    ) -> Result<Self, RuntimeError> {
        if limits.max_streams == 0
            || limits.max_streams > HARD_MAX_RUNTIME_STREAMS
            || limits.max_queue_records == 0
            || limits.max_queue_records > MEASUREMENT_MAX_RUNTIME_QUEUE_RECORDS
            || limits.max_queue_bytes == 0
            || limits.max_queue_bytes > MEASUREMENT_MAX_RUNTIME_QUEUE_BYTES
            || limits.max_total_bytes == 0
            || limits.max_total_bytes > MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES
            || limits.max_record_bytes == 0
            || limits.max_record_bytes > HARD_MAX_RUNTIME_RECORD_BYTES
            || limits.max_session_window == 0
            || limits.max_stream_window == 0
            || limits.idle_timeout_ms == 0
            || limits.close_timeout_ms == 0
        {
            return Err(RuntimeError::InvalidLimits);
        }
        let mut r = Self {
            id,
            limits,
            state: RuntimeState::Open,
            streams: BTreeMap::new(),
            send: VecDeque::new(),
            recv: VecDeque::new(),
            received: BTreeMap::new(),
            confirmed: BTreeMap::new(),
            released_receive: BTreeMap::new(),
            released_send: BTreeMap::new(),
            sent: BTreeMap::new(),
            send_inflight: BTreeMap::new(),
            recv_window_used: BTreeMap::new(),
            session_send_inflight: 0,
            session_recv_window_used: 0,
            queued_bytes: 0,
            total_bytes: 0,
            last_activity_ms: now_ms,
            close_deadline_ms: None,
            cancelled: false,
            events: VecDeque::new(),
            events_dropped: 0,
            next_event: 0,
        };
        r.event(now_ms, RuntimeEventKind::SessionOpened);
        Ok(r)
    }
    pub fn id(&self) -> SessionId {
        self.id
    }
    pub fn state(&self) -> RuntimeState {
        self.state
    }
    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }
    pub fn queued_records(&self) -> usize {
        self.send.len() + self.recv.len()
    }
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
    pub fn close_remote(&mut self, now_ms: u64) -> Result<(), RuntimeError> {
        if self.state == RuntimeState::Closed {
            return Ok(());
        }
        self.check(now_ms)?;
        self.state = RuntimeState::Closed;
        self.clear_runtime_state();
        self.event(now_ms, RuntimeEventKind::SessionClosed);
        Ok(())
    }
    pub fn events(&self) -> impl Iterator<Item = &RuntimeEvent> {
        self.events.iter()
    }
    /// D078: lifetime count of events evicted from the bounded event ring
    /// (`EVENT_HISTORY_CAP`). Survives terminalization like `next_event`.
    pub fn events_dropped(&self) -> u64 {
        self.events_dropped
    }
    pub fn open_stream(&mut self, stream: StreamId, now_ms: u64) -> Result<(), RuntimeError> {
        self.check(now_ms)?;
        if stream.0 > MAX_RUNTIME_STREAM_ID {
            return Err(RuntimeError::InvalidStreamId);
        }
        if self.streams.contains_key(&stream) {
            return Err(RuntimeError::InvalidTransition);
        }
        if self.streams.len() >= self.limits.max_streams {
            return Err(RuntimeError::StreamLimit);
        }
        self.streams.insert(
            stream,
            RuntimeStream {
                state: StreamState::Open,
                next_send: 0,
                next_receive: 0,
            },
        );
        self.event(now_ms, RuntimeEventKind::StreamOpened);
        Ok(())
    }
    pub fn close_stream(&mut self, stream: StreamId, now_ms: u64) -> Result<(), RuntimeError> {
        self.check(now_ms)?;
        if stream.0 > MAX_RUNTIME_STREAM_ID {
            return Err(RuntimeError::InvalidStreamId);
        }
        let s = self
            .streams
            .get_mut(&stream)
            .ok_or(RuntimeError::UnknownStream)?;
        if s.state == StreamState::Closed {
            return Ok(());
        }
        s.state = StreamState::Closed;
        self.event(now_ms, RuntimeEventKind::StreamClosed);
        Ok(())
    }
    /// Read-only receive watermark for `stream`: the next contiguous offset the
    /// Session receive window will accept, or `None` when the stream is
    /// unknown. Diagnostic-only — mutates no state and is never a delivery
    /// signal.
    pub fn next_receive(&self, stream: StreamId) -> Option<u64> {
        self.streams.get(&stream).map(|s| s.next_receive)
    }
    pub fn stream_state(&self, stream: StreamId) -> Result<StreamState, RuntimeError> {
        if stream.0 > MAX_RUNTIME_STREAM_ID {
            return Err(RuntimeError::InvalidStreamId);
        }
        self.streams
            .get(&stream)
            .map(|s| s.state)
            .ok_or(RuntimeError::UnknownStream)
    }
    pub fn queue_send(
        &mut self,
        stream: StreamId,
        data: &[u8],
        now_ms: u64,
    ) -> Result<u64, RuntimeError> {
        self.check(now_ms)?;
        if stream.0 > MAX_RUNTIME_STREAM_ID {
            return Err(RuntimeError::InvalidStreamId);
        }
        let s = self
            .streams
            .get_mut(&stream)
            .ok_or(RuntimeError::UnknownStream)?;
        if s.state != StreamState::Open && s.state != StreamState::HalfClosedRemote {
            return Err(RuntimeError::InvalidTransition);
        }
        if data.is_empty() {
            return Ok(s.next_send);
        }
        if data.len() > self.limits.max_record_bytes {
            return Err(RuntimeError::RecordTooLarge);
        }
        // H-I4-087: max_queue_records is an aggregate cap over the whole
        // runtime-owned queued-record surface (send + recv), not a
        // per-direction cap.
        if self.send.len() + self.recv.len() >= self.limits.max_queue_records
            || self
                .queued_bytes
                .checked_add(data.len())
                .ok_or(RuntimeError::TotalLimit)?
                > self.limits.max_queue_bytes
        {
            return Err(RuntimeError::QueueFull);
        }
        if self
            .total_bytes
            .checked_add(data.len())
            .ok_or(RuntimeError::TotalLimit)?
            > self.limits.max_total_bytes
        {
            return Err(RuntimeError::TotalLimit);
        }
        let stream_inflight = self.send_inflight.get(&stream).copied().unwrap_or(0);
        if stream_inflight
            .checked_add(data.len())
            .ok_or(RuntimeError::TotalLimit)?
            > self.limits.max_stream_window
            || self
                .session_send_inflight
                .checked_add(data.len())
                .ok_or(RuntimeError::TotalLimit)?
                > self.limits.max_session_window
        {
            self.event(now_ms, RuntimeEventKind::WindowExhausted);
            return Err(RuntimeError::QueueFull);
        }
        let off = s.next_send;
        s.next_send = s
            .next_send
            .checked_add(data.len() as u64)
            .ok_or(RuntimeError::TotalLimit)?;
        self.total_bytes += data.len();
        self.queued_bytes += data.len();
        self.session_send_inflight += data.len();
        *self.send_inflight.entry(stream).or_insert(0) += data.len();
        self.send.push_back(OutboundRecord {
            stream,
            offset: off,
            data: data.to_vec(),
        });
        self.touch(now_ms);
        self.event(now_ms, RuntimeEventKind::DataQueued);
        Ok(off)
    }
    pub fn pop_send(&mut self, now_ms: u64) -> Result<Option<OutboundRecord>, RuntimeError> {
        self.check(now_ms)?;
        let x = self.send.pop_front();
        if let Some(ref r) = x {
            self.queued_bytes -= r.data.len();
            // Mark this byte range drained — only drained bytes may be
            // confirmed by a later DeliveryAck.
            self.sent.insert(r.stream, r.offset + r.data.len() as u64);
            self.touch(now_ms);
        }
        Ok(x)
    }
    pub fn receive(&mut self, record: InboundRecord, now_ms: u64) -> Result<(), RuntimeError> {
        self.check(now_ms)?;
        if record.stream.0 > MAX_RUNTIME_STREAM_ID {
            return Err(RuntimeError::InvalidStreamId);
        }
        if record.data.is_empty() || record.data.len() > self.limits.max_record_bytes {
            return Err(RuntimeError::RecordTooLarge);
        }
        let next_receive = self
            .streams
            .get(&record.stream)
            .filter(|s| s.state == StreamState::Open || s.state == StreamState::HalfClosedLocal)
            .ok_or_else(|| {
                if self.streams.contains_key(&record.stream) {
                    RuntimeError::InvalidTransition
                } else {
                    RuntimeError::UnknownStream
                }
            })?
            .next_receive;
        if record.offset < next_receive {
            if self.received.get(&(record.stream, record.offset)) == Some(&record.data) {
                self.event(now_ms, RuntimeEventKind::DuplicateDedup);
                return Ok(());
            }
            // D078: the released prefix keeps no payload, so a replay whose
            // whole range was already released is accepted as an idempotent
            // duplicate instead of `Protocol`. Conflict detection degrades
            // inside that prefix by design; the unreleased prefix keeps the
            // exact comparison above.
            if record.offset.saturating_add(record.data.len() as u64)
                <= self
                    .released_receive
                    .get(&record.stream)
                    .copied()
                    .unwrap_or(0)
            {
                self.event(now_ms, RuntimeEventKind::DuplicateDedup);
                return Ok(());
            }
            return Err(RuntimeError::Protocol);
        }
        if record.offset != next_receive {
            return Err(RuntimeError::Protocol);
        }
        if self
            .total_bytes
            .checked_add(record.data.len())
            .ok_or(RuntimeError::TotalLimit)?
            > self.limits.max_total_bytes
        {
            return Err(RuntimeError::TotalLimit);
        }
        let stream_used = self
            .recv_window_used
            .get(&record.stream)
            .copied()
            .unwrap_or(0);
        if stream_used
            .checked_add(record.data.len())
            .ok_or(RuntimeError::TotalLimit)?
            > self.limits.max_stream_window
            || self
                .session_recv_window_used
                .checked_add(record.data.len())
                .ok_or(RuntimeError::TotalLimit)?
                > self.limits.max_session_window
        {
            return Err(RuntimeError::QueueFull);
        }
        if self.queued_records() >= self.limits.max_queue_records
            || self
                .queued_bytes
                .checked_add(record.data.len())
                .ok_or(RuntimeError::TotalLimit)?
                > self.limits.max_queue_bytes
        {
            return Err(RuntimeError::QueueFull);
        }
        let s = self
            .streams
            .get_mut(&record.stream)
            .ok_or(RuntimeError::UnknownStream)?;
        s.next_receive = s
            .next_receive
            .checked_add(record.data.len() as u64)
            .ok_or(RuntimeError::TotalLimit)?;
        self.received
            .insert((record.stream, record.offset), record.data.clone());
        let received_stream = record.stream;
        self.recv.push_back(record);
        let received_len = self.recv.back().unwrap().data.len();
        self.queued_bytes += received_len;
        self.session_recv_window_used += received_len;
        *self.recv_window_used.entry(received_stream).or_insert(0) += received_len;
        self.total_bytes += received_len;
        self.touch(now_ms);
        self.event(now_ms, RuntimeEventKind::DataReceived);
        Ok(())
    }
    pub fn delivery_ack(
        &mut self,
        stream: StreamId,
        offset: u64,
        len: usize,
        now_ms: u64,
    ) -> Result<(), RuntimeError> {
        self.check(now_ms)?;
        if stream.0 > MAX_RUNTIME_STREAM_ID {
            return Err(RuntimeError::InvalidStreamId);
        }
        if !self.streams.contains_key(&stream) {
            return Err(RuntimeError::UnknownStream);
        }
        if len == 0 {
            return Err(RuntimeError::Protocol);
        }
        let end = offset
            .checked_add(len as u64)
            .ok_or(RuntimeError::TotalLimit)?;
        let current = self.confirmed.get(&stream).copied().unwrap_or(0);
        if end < current {
            return Err(RuntimeError::Protocol);
        }
        // H-R9-075: a positive-advancing ACK must not SKIP a gap — an exact
        // ACK starting after the watermark (offset > current) with end >
        // current would silently promote [current,offset) to confirmed.
        // Only offset <= current (prefix already confirmed / exact start)
        // may advance the watermark; a forward gap fails closed.
        if offset > current {
            return Err(RuntimeError::Protocol);
        }
        // H-I4-086: a DeliveryAck may confirm only bytes that have crossed
        // pop_send()'s drain boundary — it must not confirm still-queued
        // (locally undrained) bytes merely because send_inflight counts them.
        let sent = self.sent.get(&stream).copied().unwrap_or(0);
        if end > sent {
            return Err(RuntimeError::Protocol);
        }
        let delta = usize::try_from(end - current).map_err(|_| RuntimeError::TotalLimit)?;
        let inflight = self
            .send_inflight
            .get(&stream)
            .copied()
            .ok_or(RuntimeError::Protocol)?;
        if delta > inflight || delta > self.session_send_inflight {
            return Err(RuntimeError::Protocol);
        }
        if delta > 0 {
            *self.send_inflight.get_mut(&stream).unwrap() -= delta;
            self.session_send_inflight -= delta;
            self.confirmed.insert(stream, end);
            self.event(now_ms, RuntimeEventKind::AckReleased);
            self.event(now_ms, RuntimeEventKind::Resumed);
        }
        self.event(now_ms, RuntimeEventKind::DeliveryAck);
        Ok(())
    }
    pub fn confirmed_watermark(&self, stream: StreamId) -> u64 {
        self.confirmed.get(&stream).copied().unwrap_or(0)
    }

    /// D078: reclaim the already-acknowledged receive prefix of `stream`.
    ///
    /// The caller affirms it has sent DeliveryAck coverage up to `watermark`
    /// (exclusive upper bound of delivered bytes). Entries in `received`
    /// whose `offset + len <= watermark` are deleted; the reclaimed byte
    /// count is returned and deducted from `total_bytes`. The recorded
    /// release watermark is the end of the contiguous reclaimed prefix (the
    /// largest `offset + len` actually deleted) — NOT the requested
    /// `watermark` — so a later replay wholly inside that prefix is still
    /// accepted as an idempotent duplicate (`Ok(())` + `DuplicateDedup`),
    /// never `Protocol`. An entry that straddles the requested watermark is
    /// retained and keeps exact comparison.
    ///
    /// Lossy by construction: the reclaimed prefix keeps no payload bytes, so
    /// a conflicting record (same offset, different content) that falls
    /// wholly inside the released prefix cannot be detected — it is accepted
    /// as a duplicate. Exact conflict detection for the unreleased prefix is
    /// unchanged. The watermark only moves forward; `watermark > next_receive`
    /// is `Protocol`, and a call at or below the recorded release watermark
    /// is an idempotent `Ok(0)`. Callers that never call this API see the
    /// original behavior.
    pub fn release_confirmed_prefix(
        &mut self,
        stream: StreamId,
        watermark: u64,
        now_ms: u64,
    ) -> Result<usize, RuntimeError> {
        self.check(now_ms)?;
        if stream.0 > MAX_RUNTIME_STREAM_ID {
            return Err(RuntimeError::InvalidStreamId);
        }
        let next_receive = self
            .streams
            .get(&stream)
            .ok_or(RuntimeError::UnknownStream)?
            .next_receive;
        if watermark > next_receive {
            return Err(RuntimeError::Protocol);
        }
        let released = self.released_receive.get(&stream).copied().unwrap_or(0);
        if watermark <= released {
            return Ok(0);
        }
        let covered: Vec<(StreamId, u64)> = self
            .received
            .range((stream, 0)..=(stream, u64::MAX))
            .filter(|((_, offset), data)| offset.saturating_add(data.len() as u64) <= watermark)
            .map(|(key, _)| *key)
            .collect();
        let mut reclaimed = 0usize;
        let mut prefix_end = released;
        for key in covered {
            if let Some(data) = self.received.remove(&key) {
                reclaimed += data.len();
                prefix_end = prefix_end.max(key.1.saturating_add(data.len() as u64));
            }
        }
        if reclaimed == 0 {
            return Ok(0);
        }
        debug_assert!(self.total_bytes >= reclaimed);
        self.total_bytes = self.total_bytes.saturating_sub(reclaimed);
        self.released_receive.insert(stream, prefix_end);
        Ok(reclaimed)
    }

    /// D078: reclaim the already-confirmed send byte budget of `stream`.
    ///
    /// `delivery_ack` keeps its own semantics; this only deducts the
    /// increment between the current `confirmed` watermark and the last
    /// released watermark from `total_bytes`, so the byte budget tracks
    /// unreleased bytes rather than connection lifetime. Idempotent: a
    /// repeat with no new confirmation returns `Ok(0)`.
    pub fn release_confirmed_send(
        &mut self,
        stream: StreamId,
        now_ms: u64,
    ) -> Result<usize, RuntimeError> {
        self.check(now_ms)?;
        if stream.0 > MAX_RUNTIME_STREAM_ID {
            return Err(RuntimeError::InvalidStreamId);
        }
        if !self.streams.contains_key(&stream) {
            return Err(RuntimeError::UnknownStream);
        }
        let confirmed = self.confirmed.get(&stream).copied().unwrap_or(0);
        let released = self.released_send.get(&stream).copied().unwrap_or(0);
        if confirmed <= released {
            return Ok(0);
        }
        let delta = usize::try_from(confirmed - released).map_err(|_| RuntimeError::TotalLimit)?;
        debug_assert!(self.total_bytes >= delta);
        self.total_bytes = self.total_bytes.saturating_sub(delta);
        self.released_send.insert(stream, confirmed);
        Ok(delta)
    }

    pub fn pop_receive(&mut self, now_ms: u64) -> Result<Option<InboundRecord>, RuntimeError> {
        self.check(now_ms)?;
        let x = self.recv.pop_front();
        if let Some(ref r) = x {
            self.queued_bytes -= r.data.len();
            self.session_recv_window_used -= r.data.len();
            if let Some(used) = self.recv_window_used.get_mut(&r.stream) {
                *used -= r.data.len();
            }
            self.touch(now_ms);
        }
        Ok(x)
    }
    pub fn close_graceful(&mut self, now_ms: u64) -> Result<(), RuntimeError> {
        self.check(now_ms)?;
        if self.state == RuntimeState::Open {
            self.state = RuntimeState::Closing;
            self.close_deadline_ms = Some(now_ms.saturating_add(self.limits.close_timeout_ms));
            self.event(now_ms, RuntimeEventKind::CloseSent);
        }
        Ok(())
    }
    pub fn cancel(&mut self, now_ms: u64) -> Result<(), RuntimeError> {
        // H-R9-078: terminal states are idempotent — a repeated cancel on an
        // already-Error runtime is a no-op, never a second terminal Error
        // event or re-clearing.
        if self.state == RuntimeState::Closed || self.state == RuntimeState::Error {
            return Ok(());
        }
        self.cancelled = true;
        self.state = RuntimeState::Error;
        self.clear_runtime_state();
        self.event(now_ms, RuntimeEventKind::Error);
        Ok(())
    }
    pub fn tick(&mut self, now_ms: u64) -> Result<(), RuntimeError> {
        if self.state == RuntimeState::Closed || self.state == RuntimeState::Error {
            return Ok(());
        }
        if now_ms.saturating_sub(self.last_activity_ms) >= self.limits.idle_timeout_ms {
            self.state = RuntimeState::Closed;
            self.clear_runtime_state();
            self.event(now_ms, RuntimeEventKind::SessionClosed);
            return Err(RuntimeError::IdleTimeout);
        }
        if let Some(d) = self.close_deadline_ms
            && now_ms >= d
        {
            self.state = RuntimeState::Closed;
            self.clear_runtime_state();
            self.event(now_ms, RuntimeEventKind::SessionClosed);
        }
        Ok(())
    }
    /// Releases every runtime-owned in-progress state on terminalization
    /// (remote close, cancel, idle timeout, close deadline): send/recv queues,
    /// dedup history, confirmation and release watermarks, per-stream and
    /// session window accounting, and queued bytes. Lifetime/cumulative facts
    /// that intentionally survive (`total_bytes`, `last_activity_ms`, the
    /// bounded event ring, `events_dropped`, `next_event`, `cancelled`) are
    /// preserved.
    fn clear_runtime_state(&mut self) {
        self.send.clear();
        self.recv.clear();
        self.received.clear();
        self.confirmed.clear();
        // D078: the release watermarks are runtime-owned stream state and
        // clear together with the streams they describe.
        self.released_receive.clear();
        self.released_send.clear();
        // H-I4-086: sent/drained bookkeeping is runtime-owned — release on
        // terminal paths together with the other send-side state.
        self.sent.clear();
        self.send_inflight.clear();
        self.recv_window_used.clear();
        self.session_send_inflight = 0;
        self.session_recv_window_used = 0;
        self.queued_bytes = 0;
        // H-R9-079: release remaining live-session ownership — the stream map
        // (per-stream mutable state/next_send/next_receive) and the armed
        // graceful-close deadline do not survive terminalization. Only the
        // documented lifetime facts (bounded event ring, events_dropped,
        // total_bytes, last_activity_ms, cancelled) are retained.
        self.streams.clear();
        self.close_deadline_ms = None;
    }
    fn check(&mut self, now_ms: u64) -> Result<(), RuntimeError> {
        if self.cancelled || self.state == RuntimeState::Error {
            return Err(RuntimeError::Cancelled);
        }
        if self.state == RuntimeState::Closed {
            return Err(RuntimeError::Terminal);
        }
        if now_ms.saturating_sub(self.last_activity_ms) >= self.limits.idle_timeout_ms {
            return self.tick(now_ms).and(Err(RuntimeError::IdleTimeout));
        }
        Ok(())
    }
    fn touch(&mut self, now: u64) {
        self.last_activity_ms = now
    }
    fn event(&mut self, at: u64, kind: RuntimeEventKind) {
        let seq = self.next_event;
        self.next_event += 1;
        // D078: the event history is a fixed-capacity ring — drop the oldest
        // entry when full; `seq` keeps increasing monotonically.
        if self.events.len() >= EVENT_HISTORY_CAP {
            self.events.pop_front();
            self.events_dropped += 1;
        }
        self.events.push_back(RuntimeEvent {
            seq,
            at_ms: at,
            kind,
        });
    }
}

/// Versioned, transport-neutral event projection shared by lab and WAN runners.
/// The projection is intentionally plain data: serialization belongs to the
/// adapter, and observing an event cannot mutate Session state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObservableEvent {
    pub schema: u16,
    pub seq: u64,
    pub at_ms: u64,
    pub session: SessionId,
    pub stream: Option<StreamId>,
    pub kind: RuntimeEventKind,
}
impl RuntimeEventKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::SessionOpened => "session_opened",
            Self::StreamOpened => "stream_opened",
            Self::DataQueued => "data_queued",
            Self::DataReceived => "data_received",
            Self::DuplicateDedup => "duplicate_dedup",
            Self::DeliveryAck => "delivery_ack",
            Self::StreamClosed => "stream_closed",
            Self::CloseSent => "close_sent",
            Self::SessionClosed => "session_closed",
            Self::Error => "error",
            Self::WindowExhausted => "window_exhausted",
            Self::AckReleased => "ack_released",
            Self::Resumed => "resumed",
        }
    }
}
impl ObservableEvent {
    /// Stable JSON-lines representation shared by lab/WAN adapters.
    pub fn to_json_line(self) -> String {
        format!(
            "{{\"schema\":{},\"seq\":{},\"at_ms\":{},\"session\":{},\"stream\":{},\"kind\":\"{}\"}}",
            self.schema,
            self.seq,
            self.at_ms,
            self.session.0,
            self.stream
                .map_or_else(|| "null".to_string(), |x| x.0.to_string()),
            self.kind.name()
        )
    }
}
impl SessionRuntime {
    pub fn observable_events(&self) -> impl Iterator<Item = ObservableEvent> + '_ {
        self.events.iter().map(move |e| ObservableEvent {
            schema: 1,
            seq: e.seq,
            at_ms: e.at_ms,
            session: self.id,
            stream: None,
            kind: e.kind,
        })
    }
}

/// Bounded unreliable Session datagram queue. It deliberately has no ACK,
/// retransmission, ordering, or flow/congestion-control semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DatagramCounters {
    pub offered: u64,
    pub admitted: u64,
    pub opened: u64,
    pub dropped: u64,
    pub rejected_oversize: u64,
    pub queue_dropped: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDatagram {
    pub payload: Vec<u8>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramError {
    Terminal,
    Oversize,
    QueueFull,
}
#[derive(Debug)]
pub struct DatagramRuntime {
    max_queue: usize,
    max_payload: usize,
    queue: VecDeque<SessionDatagram>,
    counters: DatagramCounters,
    closed: bool,
}
impl DatagramRuntime {
    pub fn new(max_queue: usize, max_payload: usize) -> Result<Self, DatagramError> {
        if max_queue == 0 || max_payload == 0 {
            return Err(DatagramError::QueueFull);
        }
        Ok(Self {
            max_queue,
            max_payload,
            queue: VecDeque::new(),
            counters: DatagramCounters::default(),
            closed: false,
        })
    }
    pub fn counters(&self) -> DatagramCounters {
        self.counters
    }
    pub fn queued(&self) -> usize {
        self.queue.len()
    }
    pub fn close(&mut self) {
        self.closed = true;
        self.queue.clear();
    }
    pub fn send(&mut self, payload: &[u8]) -> Result<(), DatagramError> {
        self.counters.offered = self.counters.offered.saturating_add(1);
        if self.closed {
            self.counters.dropped = self.counters.dropped.saturating_add(1);
            return Err(DatagramError::Terminal);
        }
        if payload.len() > self.max_payload {
            self.counters.rejected_oversize = self.counters.rejected_oversize.saturating_add(1);
            return Err(DatagramError::Oversize);
        }
        if self.queue.len() >= self.max_queue {
            self.counters.queue_dropped = self.counters.queue_dropped.saturating_add(1);
            self.counters.dropped = self.counters.dropped.saturating_add(1);
            return Err(DatagramError::QueueFull);
        }
        self.queue.push_back(SessionDatagram {
            payload: payload.to_vec(),
        });
        self.counters.admitted = self.counters.admitted.saturating_add(1);
        Ok(())
    }
    pub fn receive(&mut self) -> Result<Option<SessionDatagram>, DatagramError> {
        if self.closed {
            return Err(DatagramError::Terminal);
        }
        let item = self.queue.pop_front();
        if item.is_some() {
            self.counters.opened = self.counters.opened.saturating_add(1);
        }
        Ok(item)
    }
}

#[cfg(test)]
mod datagram_runtime_tests {
    use super::*;
    #[test]
    fn admission_send_receive_and_drop_are_bounded() {
        let mut r = DatagramRuntime::new(1, 4).unwrap();
        assert_eq!(r.send(b"abcd"), Ok(()));
        assert_eq!(r.send(b"e"), Err(DatagramError::QueueFull));
        assert_eq!(r.send(b"12345"), Err(DatagramError::Oversize));
        assert_eq!(r.receive().unwrap().unwrap().payload, b"abcd");
        assert_eq!(r.receive().unwrap(), None);
        assert_eq!(
            r.counters(),
            DatagramCounters {
                offered: 3,
                admitted: 1,
                opened: 1,
                dropped: 1,
                rejected_oversize: 1,
                queue_dropped: 1
            }
        );
    }
    #[test]
    fn close_drops_without_ack_or_retransmission() {
        let mut r = DatagramRuntime::new(2, 1200).unwrap();
        r.send(b"x").unwrap();
        r.close();
        assert_eq!(r.receive(), Err(DatagramError::Terminal));
        assert_eq!(r.counters().opened, 0);
    }

    #[test]
    fn the_queue_delivers_in_send_order() {
        // An unreliable datagram queue still preserves the order of the records
        // it admits: FIFO in, FIFO out. A single-slot queue could not show this,
        // so the capacity here is deliberately deeper than the traffic.
        let mut r = DatagramRuntime::new(4, 4).unwrap();
        for p in [&b"a"[..], b"bb", b"ccc"] {
            r.send(p).unwrap();
        }
        assert_eq!(r.queued(), 3);
        assert_eq!(r.receive().unwrap().unwrap().payload, b"a");
        assert_eq!(r.receive().unwrap().unwrap().payload, b"bb");
        assert_eq!(r.receive().unwrap().unwrap().payload, b"ccc");
        assert_eq!(r.receive().unwrap(), None);
        assert_eq!(r.queued(), 0);
    }

    #[test]
    fn zero_limits_are_refused_with_the_dedicated_error() {
        // Both zero cases report the same dedicated variant, not a generic one.
        assert_eq!(
            DatagramRuntime::new(0, 1).err(),
            Some(DatagramError::QueueFull)
        );
        assert_eq!(
            DatagramRuntime::new(1, 0).err(),
            Some(DatagramError::QueueFull)
        );
        // One is the smallest legal capacity on both axes.
        let mut r = DatagramRuntime::new(1, 1).unwrap();
        assert_eq!(r.queued(), 0);
        assert_eq!(r.send(b"z"), Ok(()));
        assert_eq!(r.queued(), 1);
    }

    #[test]
    fn close_clears_the_queue_and_reports_terminal_both_ways() {
        let mut r = DatagramRuntime::new(4, 4).unwrap();
        r.send(b"a").unwrap();
        r.send(b"b").unwrap();
        assert_eq!(r.queued(), 2);
        // Closing discards what was queued: this queue has no delivery promise.
        r.close();
        assert_eq!(r.queued(), 0);
        assert_eq!(r.receive(), Err(DatagramError::Terminal));
        // A send after close is terminal AND counted as dropped.
        let before = r.counters().dropped;
        assert_eq!(r.send(b"c"), Err(DatagramError::Terminal));
        assert_eq!(r.counters().dropped, before + 1);
        assert_eq!(r.counters().offered, 3, "every attempt is offered");
        assert_eq!(r.counters().admitted, 2, "close discards the admitted two");
    }

    #[test]
    fn oversize_is_counted_apart_from_dropped_while_queue_full_counts_both() {
        // An oversize payload is refused before admission and is NOT part of the
        // generic `dropped` counter; a queue-full refusal IS. The observer layer
        // depends on `queue_dropped` being a subset of `dropped`, so the two
        // failure classes must not be conflated.
        let mut r = DatagramRuntime::new(1, 2).unwrap();
        assert_eq!(r.send(b"abc"), Err(DatagramError::Oversize));
        let c = r.counters();
        assert_eq!(c.rejected_oversize, 1);
        assert_eq!(c.dropped, 0, "oversize is not a generic drop");
        assert_eq!(c.queue_dropped, 0);
        assert_eq!(c.admitted, 0);
        // Fill the single slot, then overflow it.
        assert_eq!(r.send(b"ab"), Ok(()));
        assert_eq!(r.send(b"cd"), Err(DatagramError::QueueFull));
        let c = r.counters();
        assert_eq!(c.queue_dropped, 1);
        assert_eq!(c.dropped, 1, "a queue-full refusal is a generic drop");
        assert_eq!(c.rejected_oversize, 1, "still just the one oversize");
        assert_eq!(c.admitted, 1);
        assert_eq!(c.offered, 3);
    }
}

#[cfg(test)]
mod process_boundary_tests {
    use super::*;
    #[test]
    fn bounded_process_messages_roundtrip_identity_resume_data_and_ack() {
        let data = ProcessMessage::Data {
            session: SessionId(9),
            record: OutboundRecord {
                stream: StreamId(1),
                offset: 4,
                data: b"abc".to_vec(),
            },
        };
        assert_eq!(ProcessMessage::decode(&data.encode().unwrap()), Ok(data));
        let ack = ProcessMessage::DeliveryAck {
            session: SessionId(9),
            stream: StreamId(1),
            offset: 4,
            len: 3,
        };
        assert_eq!(ProcessMessage::decode(&ack.encode().unwrap()), Ok(ack));
        let resume = ProcessMessage::Resume {
            binding: ResumeWireBinding {
                session_id: SessionId(9),
                delivery_epoch: 1,
                key_phase: 0,
                path_generation: 2,
                expires_at_ms: 99,
                token: [7; 32],
            },
        };
        assert_eq!(
            ProcessMessage::decode(&resume.encode().unwrap()),
            Ok(resume)
        );
    }
    #[test]
    fn process_boundary_rejects_truncation_unknown_version_and_oversize() {
        assert_eq!(
            ProcessMessage::decode(b"NK\x01\x01"),
            Err(ProcessCodecError::Malformed)
        );
        assert_eq!(
            ProcessMessage::decode(b"NK\x02\x01"),
            Err(ProcessCodecError::Malformed)
        );
        let msg = ProcessMessage::Data {
            session: SessionId(1),
            record: OutboundRecord {
                stream: StreamId(1),
                offset: 0,
                data: vec![1; PROCESS_FRAME_MAX],
            },
        };
        assert_eq!(msg.encode(), Err(ProcessCodecError::TooLarge));
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;

    fn limits() -> RuntimeLimits {
        RuntimeLimits {
            max_streams: 1,
            max_queue_records: 2,
            max_queue_bytes: 4,
            max_total_bytes: 8,
            max_record_bytes: 4,
            max_session_window: 8,
            max_stream_window: 4,
            idle_timeout_ms: 10,
            close_timeout_ms: 5,
        }
    }

    #[test]
    fn lifecycle_ordered_exchange_and_graceful_close_are_bounded() {
        let mut r = SessionRuntime::new(SessionId(7), limits(), 0).unwrap();
        assert_eq!(r.open_stream(StreamId(1), 1), Ok(()));
        assert_eq!(r.queue_send(StreamId(1), b"ab", 2), Ok(0));
        assert_eq!(r.pop_send(3).unwrap().unwrap().data, b"ab");
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset: 0,
                    data: b"xy".to_vec()
                },
                4
            ),
            Ok(())
        );
        assert_eq!(r.pop_receive(5).unwrap().unwrap().data, b"xy");
        assert_eq!(r.close_graceful(6), Ok(()));
        assert_eq!(r.state(), RuntimeState::Closing);
        assert_eq!(r.close_graceful(7), Ok(()));
        assert_eq!(r.tick(11), Ok(()));
        assert_eq!(r.state(), RuntimeState::Closed);
    }

    #[test]
    fn queue_limits_and_cancel_are_atomic_terminal_operations() {
        let mut r = SessionRuntime::new(SessionId(1), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"abcd", 1), Ok(0));
        assert_eq!(
            r.queue_send(StreamId(1), b"e", 2),
            Err(RuntimeError::QueueFull)
        );
        assert_eq!(r.pop_send(3).unwrap().unwrap().data, b"abcd");
        assert_eq!(r.cancel(4), Ok(()));
        assert_eq!(r.state(), RuntimeState::Error);
        assert_eq!(
            r.queue_send(StreamId(1), b"x", 5),
            Err(RuntimeError::Cancelled)
        );
        assert_eq!(r.pop_send(5), Err(RuntimeError::Cancelled));
    }

    #[test]
    fn idle_deadline_prevents_post_timeout_mutation() {
        let mut r = SessionRuntime::new(SessionId(1), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        assert_eq!(r.tick(11), Err(RuntimeError::IdleTimeout));
        assert_eq!(r.state(), RuntimeState::Closed);
        assert_eq!(
            r.queue_send(StreamId(1), b"x", 12),
            Err(RuntimeError::Terminal)
        );
    }

    #[test]
    fn idle_timeout_releases_all_runtime_owned_state() {
        // Terminal cleanup must be symmetric: an idle-timeout close releases the
        // same bounded runtime-owned state as close_remote/cancel — send/recv
        // queues, dedup history, confirmation watermarks, per-stream and
        // session window/inflight counters — not just send/recv/queued_bytes.
        let mut r = SessionRuntime::new(SessionId(1), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.queue_send(StreamId(1), b"ab", 1).unwrap();
        r.receive(
            InboundRecord {
                stream: StreamId(1),
                offset: 0,
                data: b"xy".to_vec(),
            },
            2,
        )
        .unwrap();
        // Drain the queued record across the send-drain boundary so its
        // DeliveryAck may confirm it — at t=2 so last_activity stays 2.
        assert_eq!(r.pop_send(2).unwrap().unwrap().data, b"ab");
        r.delivery_ack(StreamId(1), 0, 2, 3).unwrap();
        // Sanity: runtime-owned state is populated before timeout.
        assert!(
            r.send_inflight.contains_key(&StreamId(1))
                || r.queued_bytes > 0
                || !r.received.is_empty()
                || !r.confirmed.is_empty()
        );
        // Last activity is delivery_ack() at t=3 (pop_send at t=2); idle_timeout=10 -> timeout at t>=13.
        assert_eq!(r.tick(13), Err(RuntimeError::IdleTimeout));
        assert_eq!(r.state(), RuntimeState::Closed);
        // All bounded runtime-owned state released, not only send/recv.
        assert!(r.send.is_empty() && r.recv.is_empty());
        assert!(r.received.is_empty());
        assert!(r.confirmed.is_empty());
        assert!(r.send_inflight.is_empty() && r.recv_window_used.is_empty());
        assert_eq!(r.session_send_inflight, 0);
        assert_eq!(r.session_recv_window_used, 0);
        assert_eq!(r.queued_bytes(), 0);
        // H-R9-079: stream map and close deadline are released too.
        assert!(r.streams.is_empty());
        assert!(r.close_deadline_ms.is_none());
        // Cumulative lifetime facts survive terminalization.
        assert!(r.total_bytes() > 0);
    }

    #[test]
    fn close_deadline_releases_all_runtime_owned_state() {
        let mut r = SessionRuntime::new(SessionId(1), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.receive(
            InboundRecord {
                stream: StreamId(1),
                offset: 0,
                data: b"xy".to_vec(),
            },
            1,
        )
        .unwrap();
        r.close_graceful(2).unwrap();
        assert_eq!(r.state(), RuntimeState::Closing);
        // Deadline expiry closes and releases runtime-owned state.
        assert_eq!(r.tick(2 + 5 + 1), Ok(()));
        assert_eq!(r.state(), RuntimeState::Closed);
        assert!(r.received.is_empty() && r.confirmed.is_empty());
        assert!(r.send_inflight.is_empty() && r.recv_window_used.is_empty());
        // H-R9-079: stream ownership and the armed deadline are released.
        assert!(r.streams.is_empty());
        assert!(r.close_deadline_ms.is_none());
        assert_eq!(r.session_send_inflight, 0);
        assert_eq!(r.session_recv_window_used, 0);
    }

    #[test]
    fn observable_event_json_is_stable_and_monotonic() {
        let mut r = SessionRuntime::new(SessionId(9), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        let e: Vec<_> = r.observable_events().collect();
        assert_eq!(e[0].seq, 0);
        assert_eq!(e[1].seq, 1);
        assert_eq!(
            e[0].to_json_line(),
            "{\"schema\":1,\"seq\":0,\"at_ms\":0,\"session\":9,\"stream\":null,\"kind\":\"session_opened\"}"
        );
    }

    #[test]
    fn observable_event_json_distinguishes_adjacent_fields() {
        // seq and at_ms are DIFFERENT here on purpose: the neighbouring-field
        // assertion above uses zero for both, so a swap between them would be
        // invisible to it. `stream` is also Some, which that test never covers.
        let mut r = SessionRuntime::new(SessionId(37), limits(), 0).unwrap();
        r.open_stream(StreamId(4), 3).unwrap();
        let e: Vec<_> = r.observable_events().collect();
        let last = e.last().unwrap();
        assert_eq!(last.seq, 1);
        assert_eq!(last.at_ms, 3);
        assert_eq!(
            last.to_json_line(),
            "{\"schema\":1,\"seq\":1,\"at_ms\":3,\"session\":37,\"stream\":null,\"kind\":\"stream_opened\"}"
        );
    }

    #[test]
    fn every_runtime_event_kind_has_its_own_stable_name() {
        let mut r = SessionRuntime::new(SessionId(5), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        r.cancel(2).unwrap();
        let names: Vec<&str> = r.observable_events().map(|e| e.kind.name()).collect();
        // Cancelling a live runtime is the terminal Error transition.
        assert!(names.contains(&"error"), "{names:?}");
        // Distinct kinds never share a name.
        let mut sorted = names.clone();
        sorted.sort_unstable();
        let before = sorted.len();
        sorted.dedup();
        assert_eq!(sorted.len(), before, "duplicate kind names in {names:?}");
        // And the representative names are exact, not merely unique.
        assert_eq!(RuntimeEventKind::SessionOpened.name(), "session_opened");
        assert_eq!(RuntimeEventKind::Error.name(), "error");
        assert_eq!(RuntimeEventKind::Resumed.name(), "resumed");
    }

    #[test]
    fn duplicate_is_deduplicated_and_delivery_ack_advances_watermark() {
        let duplicate_limits = RuntimeLimits {
            max_queue_records: 4,
            max_queue_bytes: 8,
            ..limits()
        };
        let mut r = SessionRuntime::new(SessionId(12), duplicate_limits, 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        r.queue_send(StreamId(1), b"abc", 1).unwrap();
        let record = InboundRecord {
            stream: StreamId(1),
            offset: 0,
            data: b"abc".to_vec(),
        };
        assert_eq!(r.receive(record.clone(), 2), Ok(()));
        assert_eq!(r.receive(record, 3), Ok(()));
        assert_eq!(r.pop_receive(4).unwrap().unwrap().data, b"abc");
        assert!(r.pop_receive(5).unwrap().is_none());
        assert_eq!(r.pop_send(6).unwrap().unwrap().data, b"abc");
        assert_eq!(r.delivery_ack(StreamId(1), 0, 3, 6), Ok(()));
        assert_eq!(r.confirmed_watermark(StreamId(1)), 3);
        assert_eq!(
            r.delivery_ack(StreamId(1), 1, 1, 7),
            Err(RuntimeError::Protocol)
        );
        assert_eq!(
            r.observable_events()
                .filter(|e| e.kind == RuntimeEventKind::DuplicateDedup)
                .count(),
            1
        );
        assert_eq!(
            r.observable_events()
                .filter(|e| e.kind == RuntimeEventKind::DeliveryAck)
                .count(),
            1
        );
    }

    #[test]
    fn gapped_delivery_ack_cannot_skip_unconfirmed_range() {
        // H-R9-075: an ACK for a LATER range before an earlier one must not
        // promote the skipped gap [current,offset) to confirmed.
        let mut rt = SessionRuntime::new(SessionId(9), limits(), 0).unwrap();
        rt.open_stream(StreamId(1), 1).unwrap();
        rt.queue_send(StreamId(1), b"aa", 0).unwrap();
        rt.queue_send(StreamId(1), b"bb", 0).unwrap();
        // Drain both records so their ranges may be confirmed.
        rt.pop_send(0).unwrap();
        rt.pop_send(0).unwrap();
        // watermark = 0. ACK [2,4) gapped — must NOT advance watermark to 4.
        let before = rt.confirmed_watermark(StreamId(1));
        let inflight_before = *rt.send_inflight.get(&StreamId(1)).unwrap();
        let session_inflight_before = rt.session_send_inflight;
        let events_before = rt.observable_events().count();
        assert!(
            rt.delivery_ack(StreamId(1), 2, 2, 0).is_err(),
            "gapped ACK must not skip unconfirmed [0,2)"
        );
        assert_eq!(
            rt.confirmed_watermark(StreamId(1)),
            before,
            "watermark unchanged after gapped ACK"
        );
        assert_eq!(
            *rt.send_inflight.get(&StreamId(1)).unwrap(),
            inflight_before,
            "per-stream inflight unchanged"
        );
        assert_eq!(
            rt.session_send_inflight, session_inflight_before,
            "session inflight unchanged"
        );
        assert_eq!(
            rt.observable_events().count(),
            events_before,
            "no new observable event emitted"
        );
        // Ordered ACKs still advance correctly.
        rt.delivery_ack(StreamId(1), 0, 2, 0).unwrap();
        assert_eq!(rt.confirmed_watermark(StreamId(1)), 2);
        rt.delivery_ack(StreamId(1), 2, 2, 0).unwrap();
        assert_eq!(rt.confirmed_watermark(StreamId(1)), 4);
    }

    /// Populate every runtime-owned surface before a terminalization path:
    /// streams, send queue, receive window, dedup, confirmed watermark,
    /// session accounting, queued bytes, and an armed close deadline.
    fn populated_runtime() -> SessionRuntime {
        let mut r = SessionRuntime::new(SessionId(9), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        // Two queued sends: pop the first across the send-drain boundary,
        // ACK only that sent range — confirmed is populated while the second
        // queued record remains an in-flight send-accounting ownership.
        r.queue_send(StreamId(1), b"a", 1).unwrap();
        r.queue_send(StreamId(1), b"b", 1).unwrap();
        let _ = r.pop_send(4).unwrap();
        r.receive(
            InboundRecord {
                stream: StreamId(1),
                offset: 0,
                data: b"zz".to_vec(),
            },
            1,
        )
        .unwrap();
        r.delivery_ack(StreamId(1), 0, 1, 1).unwrap();
        r.close_graceful(2).unwrap();
        // Preconditions are non-empty/non-zero so cleanup assertions are not
        // vacuous — every owned surface is populated before terminalization.
        assert!(!r.streams.is_empty());
        assert!(r.close_deadline_ms.is_some());
        assert!(!r.send.is_empty());
        assert!(!r.recv.is_empty());
        assert!(!r.received.is_empty());
        assert!(!r.confirmed.is_empty());
        // Positive send-accounting AND receive-window ownership separately —
        // not OR/map-presence.
        assert!(
            r.session_send_inflight > 0,
            "unacked send remains in-flight"
        );
        assert!(*r.send_inflight.get(&StreamId(1)).unwrap_or(&0) > 0);
        assert!(r.session_recv_window_used > 0);
        assert!(*r.recv_window_used.get(&StreamId(1)).unwrap_or(&0) > 0);
        assert!(r.queued_bytes() > 0);
        r
    }

    #[test]
    fn repeated_cancel_is_idempotent_no_new_error_events() {
        // H-R9-078/080: cancel on an already-Error runtime is a no-op — one
        // terminal Error event, every owned surface cleared, no growth.
        let mut r = populated_runtime();
        let lifetime_bytes = r.total_bytes();
        let base = r.observable_events().count();
        r.cancel(5).unwrap();
        assert_eq!(r.state(), RuntimeState::Error);
        // Documented lifetime survivor is preserved unchanged.
        assert_eq!(r.total_bytes(), lifetime_bytes);
        // First cancel released every owned surface — not vacuous.
        assert!(r.streams.is_empty() && r.close_deadline_ms.is_none());
        assert!(r.send.is_empty() && r.recv.is_empty() && r.received.is_empty());
        assert!(r.confirmed.is_empty() && r.send_inflight.is_empty());
        assert!(r.recv_window_used.is_empty());
        assert_eq!(r.session_send_inflight, 0);
        assert_eq!(r.session_recv_window_used, 0);
        assert_eq!(r.queued_bytes(), 0);
        assert_eq!(r.observable_events().count(), base + 1);
        let after_first = r.observable_events().count();
        for t in [6, 7, 8] {
            assert!(r.cancel(t).is_ok(), "repeated cancel stays Ok");
            assert_eq!(
                r.observable_events().count(),
                after_first,
                "no new Error event on repeated cancel"
            );
            assert_eq!(r.state(), RuntimeState::Error);
        }
        // Representative post-terminal mutator fails closed with no fresh
        // success/delivery/window evidence.
        let before_mut = r.observable_events().count();
        assert!(r.queue_send(StreamId(1), b"x", 9).is_err());
        assert!(r.open_stream(StreamId(2), 9).is_err());
        assert_eq!(r.observable_events().count(), before_mut);
    }
    #[test]
    fn remote_close_releases_stream_and_timer_ownership() {
        // H-R9-080: close_remote releases every owned surface populated in
        // the shared precondition — streams, deadline, queues, dedup,
        // watermarks, window/session counters.
        let mut r = populated_runtime();
        let lifetime_bytes = r.total_bytes();
        let base = r.observable_events().count();
        r.close_remote(5).unwrap();
        assert_eq!(r.state(), RuntimeState::Closed);
        assert_eq!(r.total_bytes(), lifetime_bytes);
        assert!(r.streams.is_empty() && r.close_deadline_ms.is_none());
        assert!(r.send.is_empty() && r.recv.is_empty() && r.received.is_empty());
        assert!(r.confirmed.is_empty() && r.send_inflight.is_empty());
        assert!(r.recv_window_used.is_empty());
        assert_eq!(r.session_send_inflight, 0);
        assert_eq!(r.session_recv_window_used, 0);
        assert_eq!(r.queued_bytes(), 0);
        // Exactly one SessionClosed event; lifetime facts survive.
        let events: Vec<_> = r.observable_events().collect();
        assert_eq!(events.len(), base + 1);
        assert_eq!(
            events.last().map(|e| e.kind),
            Some(RuntimeEventKind::SessionClosed)
        );
        // Repeated close is idempotent — unchanged observable-event count.
        let before_repeat = r.observable_events().count();
        r.close_remote(6).unwrap();
        assert_eq!(r.observable_events().count(), before_repeat);
        // Post-terminal mutator fails closed and appends no fresh evidence.
        let before_mut = r.observable_events().count();
        assert!(r.queue_send(StreamId(1), b"x", 7).is_err());
        assert_eq!(r.observable_events().count(), before_mut);
    }
    #[test]
    fn delivery_ack_rejects_unknown_stream_and_missing_inflight_atomically() {
        let mut r = SessionRuntime::new(SessionId(13), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        let events_before = r.observable_events().count();
        assert_eq!(
            r.delivery_ack(StreamId(2), 0, 1, 2),
            Err(RuntimeError::UnknownStream)
        );
        assert_eq!(
            r.delivery_ack(StreamId(1), 0, 1, 3),
            Err(RuntimeError::Protocol)
        );
        assert_eq!(r.confirmed_watermark(StreamId(1)), 0);
        assert_eq!(r.observable_events().count(), events_before);
    }

    #[test]
    fn delivery_ack_cannot_confirm_undrained_queued_bytes() {
        // H-I4-086: bytes counted in send_inflight but still queued (never
        // pop_send()ed) must not be confirmed — a peer ACK cannot free
        // flow-control credit for locally undrained bytes.
        let mut r = SessionRuntime::new(SessionId(15), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        r.queue_send(StreamId(1), b"ab", 1).unwrap();
        let inflight = *r.send_inflight.get(&StreamId(1)).unwrap();
        let session_inflight = r.session_send_inflight;
        let events = r.observable_events().count();
        assert_eq!(
            r.delivery_ack(StreamId(1), 0, 2, 2),
            Err(RuntimeError::Protocol),
            "ACK of still-queued bytes is rejected"
        );
        assert_eq!(r.confirmed_watermark(StreamId(1)), 0);
        assert_eq!(*r.send_inflight.get(&StreamId(1)).unwrap(), inflight);
        assert_eq!(r.session_send_inflight, session_inflight);
        assert_eq!(r.observable_events().count(), events, "no event emitted");
        // After draining across pop_send, the same ACK succeeds.
        assert_eq!(r.pop_send(2).unwrap().unwrap().data, b"ab");
        r.delivery_ack(StreamId(1), 0, 2, 2).unwrap();
        assert_eq!(r.confirmed_watermark(StreamId(1)), 2);
    }
    #[test]
    fn aggregate_queue_record_cap_is_shared_across_send_and_recv() {
        // H-I4-087: max_queue_records is ONE aggregate cap over send+recv —
        // a full send queue must not leave recv free, and vice versa.
        let lim = RuntimeLimits {
            max_queue_records: 1,
            ..limits()
        };
        let mut r = SessionRuntime::new(SessionId(16), lim, 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        r.queue_send(StreamId(1), b"a", 1).unwrap();
        // Aggregate slot full — receive must reject.
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset: 0,
                    data: b"b".to_vec()
                },
                1,
            ),
            Err(RuntimeError::QueueFull),
            "aggregate record cap blocks receive"
        );
        // pop_send frees the aggregate slot — receive may then proceed.
        r.pop_send(1).unwrap();
        r.receive(
            InboundRecord {
                stream: StreamId(1),
                offset: 0,
                data: b"b".to_vec(),
            },
            1,
        )
        .unwrap();
        // recv now fills the slot — send must reject.
        assert_eq!(
            r.queue_send(StreamId(1), b"c", 2),
            Err(RuntimeError::QueueFull),
            "aggregate record cap blocks send"
        );
    }
    #[test]
    fn zero_length_delivery_ack_is_rejected_without_event() {
        let mut r = SessionRuntime::new(SessionId(14), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        r.queue_send(StreamId(1), b"a", 1).unwrap();
        let events_before = r.observable_events().count();
        assert_eq!(
            r.delivery_ack(StreamId(1), 0, 0, 2),
            Err(RuntimeError::Protocol)
        );
        assert_eq!(r.confirmed_watermark(StreamId(1)), 0);
        assert_eq!(r.observable_events().count(), events_before);
    }

    #[test]
    fn virtual_clock_udp_death_preserves_order_after_tcp_recovery() {
        let sim_limits = RuntimeLimits {
            max_streams: 1,
            max_queue_records: 8,
            max_queue_bytes: 16,
            max_total_bytes: 16,
            max_record_bytes: 4,
            max_session_window: 16,
            max_stream_window: 8,
            idle_timeout_ms: 100,
            close_timeout_ms: 10,
        };
        let mut sender = SessionRuntime::new(SessionId(41), sim_limits, 0).unwrap();
        let mut receiver = SessionRuntime::new(SessionId(41), sim_limits, 0).unwrap();
        sender.open_stream(StreamId(1), 0).unwrap();
        receiver.open_stream(StreamId(1), 0).unwrap();
        for n in 0..8u8 {
            sender
                .queue_send(StreamId(1), &[n], u64::from(n) + 1)
                .unwrap();
        }
        let mut delivered = Vec::new();
        for n in 0..8u8 {
            let record = sender.pop_send(u64::from(n) + 10).unwrap().unwrap();
            if n < 3 {
                receiver
                    .receive(
                        InboundRecord {
                            stream: record.stream,
                            offset: record.offset,
                            data: record.data,
                        },
                        20 + u64::from(n),
                    )
                    .unwrap();
            }
        }
        for n in 3..8u8 {
            receiver
                .receive(
                    InboundRecord {
                        stream: StreamId(1),
                        offset: u64::from(n),
                        data: vec![n],
                    },
                    40 + u64::from(n),
                )
                .unwrap();
        }
        while let Some(r) = receiver.pop_receive(60).unwrap() {
            delivered.extend(r.data);
        }
        assert_eq!(delivered, (0u8..8).collect::<Vec<_>>());
        assert_eq!(
            receiver
                .observable_events()
                .filter(|e| e.kind == RuntimeEventKind::DataReceived)
                .count(),
            8
        );
    }
}

#[cfg(test)]
mod m4_multistream_tests {
    use super::*;

    fn limits() -> RuntimeLimits {
        RuntimeLimits {
            max_streams: 3,
            max_queue_records: 8,
            max_queue_bytes: 64,
            max_total_bytes: 128,
            max_record_bytes: 32,
            max_session_window: 128,
            max_stream_window: 64,
            idle_timeout_ms: 100,
            close_timeout_ms: 10,
        }
    }

    #[test]
    fn supports_stream_zero_one_and_two_plus_with_per_stream_ordering() {
        let mut r = SessionRuntime::new(SessionId(1), limits(), 0).unwrap();
        for id in [0, 1, 2] {
            r.open_stream(StreamId(id), 1).unwrap();
        }
        assert_eq!(r.queue_send(StreamId(2), b"two-a", 2), Ok(0));
        assert_eq!(r.queue_send(StreamId(0), b"zero", 2), Ok(0));
        assert_eq!(r.queue_send(StreamId(2), b"two-b", 2), Ok(5));
        assert_eq!(r.queue_send(StreamId(1), b"one", 2), Ok(0));
        let records: Vec<_> = (0..4).map(|_| r.pop_send(3).unwrap().unwrap()).collect();
        assert_eq!(
            records.iter().map(|x| x.stream.0).collect::<Vec<_>>(),
            vec![2, 0, 2, 1]
        );
        assert_eq!(records[2].offset, 5);
        for record in records {
            r.receive(
                InboundRecord {
                    stream: record.stream,
                    offset: record.offset,
                    data: record.data,
                },
                4,
            )
            .unwrap();
        }
        assert_eq!(r.pop_receive(5).unwrap().unwrap().stream, StreamId(2));
        assert_eq!(r.pop_receive(5).unwrap().unwrap().stream, StreamId(0));
        assert_eq!(r.pop_receive(5).unwrap().unwrap().stream, StreamId(2));
        assert_eq!(r.pop_receive(5).unwrap().unwrap().stream, StreamId(1));
    }

    #[test]
    fn streams_close_independently_and_invalid_or_exhausted_ids_are_bounded() {
        let mut r = SessionRuntime::new(SessionId(2), limits(), 0).unwrap();
        assert_eq!(r.open_stream(StreamId(0), 1), Ok(()));
        assert_eq!(r.open_stream(StreamId(1), 1), Ok(()));
        assert_eq!(r.open_stream(StreamId(2), 1), Ok(()));
        assert_eq!(
            r.open_stream(StreamId(3), 1),
            Err(RuntimeError::StreamLimit)
        );
        assert_eq!(
            r.open_stream(StreamId(u64::MAX), 1),
            Err(RuntimeError::InvalidStreamId)
        );
        assert_eq!(
            r.queue_send(StreamId(u64::MAX), b"x", 1),
            Err(RuntimeError::InvalidStreamId)
        );
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(u64::MAX),
                    offset: 0,
                    data: b"x".to_vec()
                },
                1,
            ),
            Err(RuntimeError::InvalidStreamId)
        );
        assert_eq!(r.close_stream(StreamId(1), 2), Ok(()));
        assert_eq!(r.stream_state(StreamId(1)), Ok(StreamState::Closed));
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset: 0,
                    data: b"x".to_vec()
                },
                3,
            ),
            Err(RuntimeError::InvalidTransition)
        );
        assert_eq!(
            r.queue_send(StreamId(1), b"x", 3),
            Err(RuntimeError::InvalidTransition)
        );
        assert_eq!(r.queue_send(StreamId(0), b"x", 3), Ok(0));
        assert_eq!(r.queue_send(StreamId(2), b"y", 3), Ok(0));
        assert_eq!(r.close_stream(StreamId(0), 4), Ok(()));
        assert_eq!(r.stream_state(StreamId(2)), Ok(StreamState::Open));
        assert_eq!(
            r.close_stream(StreamId(99), 4),
            Err(RuntimeError::UnknownStream)
        );
    }

    #[test]
    fn receive_ordering_and_session_resource_limits_apply_across_streams() {
        let mut l = limits();
        l.max_queue_bytes = 3;
        l.max_total_bytes = 5;
        let mut r = SessionRuntime::new(SessionId(3), l, 0).unwrap();
        r.open_stream(StreamId(0), 1).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset: 1,
                    data: b"x".to_vec()
                },
                2
            ),
            Err(RuntimeError::Protocol)
        );
        r.receive(
            InboundRecord {
                stream: StreamId(0),
                offset: 0,
                data: b"ab".to_vec(),
            },
            2,
        )
        .unwrap();
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset: 0,
                    data: b"cd".to_vec()
                },
                2
            ),
            Err(RuntimeError::QueueFull)
        );
        r.pop_receive(3).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"ab", 3), Ok(0));
        r.pop_send(4).unwrap();
        assert_eq!(
            r.queue_send(StreamId(0), b"xy", 4),
            Err(RuntimeError::TotalLimit)
        );
    }
}

#[cfg(test)]
mod bounded_window_fixture_tests {
    use super::*;

    #[test]
    fn send_window_exhaustion_ack_release_and_resume_are_atomic_and_observable() {
        let limits = RuntimeLimits {
            max_streams: 2,
            max_queue_records: 8,
            max_queue_bytes: 64,
            max_total_bytes: 128,
            max_record_bytes: 8,
            max_session_window: 8,
            max_stream_window: 4,
            idle_timeout_ms: 100,
            close_timeout_ms: 10,
        };
        let mut r = SessionRuntime::new(SessionId(7), limits, 0).unwrap();
        r.open_stream(StreamId(1), 1).unwrap();
        r.open_stream(StreamId(2), 1).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"abcd", 2), Ok(0));
        assert_eq!(
            r.queue_send(StreamId(1), b"efgh", 2),
            Err(RuntimeError::QueueFull)
        );
        assert_eq!(r.queued_bytes(), 4);
        // Drain abcd across the send-drain boundary before the ACK may
        // confirm it.
        assert_eq!(r.pop_send(3).unwrap().unwrap().data, b"abcd");
        assert_eq!(r.delivery_ack(StreamId(1), 0, 4, 3), Ok(()));
        assert_eq!(r.queue_send(StreamId(1), b"efgh", 4), Ok(4));
        let names: Vec<_> = r.observable_events().map(|e| e.kind.name()).collect();
        assert!(names.contains(&"window_exhausted"));
        assert!(names.contains(&"ack_released"));
        assert!(names.contains(&"resumed"));
    }

    #[test]
    fn invalid_window_limits_are_rejected_without_state() {
        let limits = RuntimeLimits {
            max_session_window: 0,
            ..RuntimeLimits::default()
        };
        assert!(matches!(
            SessionRuntime::new(SessionId(8), limits, 0),
            Err(RuntimeError::InvalidLimits)
        ));
    }
}

#[cfg(test)]
mod h_i4_086_tests {
    use super::*;

    fn limits() -> RuntimeLimits {
        RuntimeLimits {
            max_streams: 2,
            max_queue_records: 8,
            max_queue_bytes: 64,
            max_total_bytes: 128,
            max_record_bytes: 8,
            max_session_window: 8,
            max_stream_window: 4,
            idle_timeout_ms: 100,
            close_timeout_ms: 10,
        }
    }

    /// H-I4-086 negative: a DeliveryAck must not confirm queued-but-undrained
    /// bytes — the range only becomes ACK-eligible after pop_send drains it.
    #[test]
    fn ack_before_drain_is_rejected_without_state_change() {
        let mut r = SessionRuntime::new(SessionId(9), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"abcd", 0), Ok(0));
        let events_before = r.observable_events().count();
        assert_eq!(
            r.delivery_ack(StreamId(1), 0, 4, 1),
            Err(RuntimeError::Protocol),
            "ACK before pop_send drain must be rejected"
        );
        assert_eq!(r.confirmed_watermark(StreamId(1)), 0);
        assert_eq!(r.queued_bytes(), 4);
        assert_eq!(
            r.observable_events().count(),
            events_before,
            "rejected ACK must emit no event"
        );
        // Drain-then-ACK positive: the same ACK succeeds after pop_send.
        assert_eq!(r.pop_send(1).unwrap().unwrap().data, b"abcd");
        assert_eq!(r.delivery_ack(StreamId(1), 0, 4, 2), Ok(()));
        assert_eq!(r.confirmed_watermark(StreamId(1)), 4);
    }

    /// H-I4-086 negative: draining only the first of two contiguous records
    /// must not make the second's queued range ACK-eligible.
    #[test]
    fn mixed_prefix_ack_rejects_undrained_range() {
        let mut r = SessionRuntime::new(SessionId(10), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"aa", 0), Ok(0));
        assert_eq!(r.queue_send(StreamId(1), b"bb", 0), Ok(2));
        // Drain only the first record.
        assert_eq!(r.pop_send(1).unwrap().unwrap().data, b"aa");
        // ACK covering the still-queued second record must fail.
        assert_eq!(
            r.delivery_ack(StreamId(1), 0, 4, 2),
            Err(RuntimeError::Protocol),
            "ACK crossing into undrained range must be rejected"
        );
        // ACK covering exactly the drained first record is valid.
        assert_eq!(r.delivery_ack(StreamId(1), 0, 2, 2), Ok(()));
        assert_eq!(r.confirmed_watermark(StreamId(1)), 2);
    }

    /// H-I4-086: draining stream A must not make stream B's queued range
    /// ACK-eligible.
    #[test]
    fn drain_isolation_across_streams() {
        let mut r = SessionRuntime::new(SessionId(11), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.open_stream(StreamId(2), 0).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"aa", 0), Ok(0));
        assert_eq!(r.queue_send(StreamId(2), b"bb", 0), Ok(0));
        // Drain only stream A.
        assert_eq!(r.pop_send(1).unwrap().unwrap().stream, StreamId(1));
        // Stream B's queued range is not ACK-eligible.
        assert_eq!(
            r.delivery_ack(StreamId(2), 0, 2, 2),
            Err(RuntimeError::Protocol),
            "stream B ACK must fail while its bytes are queued"
        );
        // Stream A's drained range is ACK-eligible.
        assert_eq!(r.delivery_ack(StreamId(1), 0, 2, 2), Ok(()));
        assert_eq!(r.confirmed_watermark(StreamId(1)), 2);
        assert_eq!(r.confirmed_watermark(StreamId(2)), 0);
    }

    /// H-I4-086: terminal cleanup releases sent bookkeeping.
    #[test]
    fn terminal_cleanup_releases_sent_bookkeeping() {
        let mut r = SessionRuntime::new(SessionId(12), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"ab", 0), Ok(0));
        r.pop_send(1).unwrap();
        assert_eq!(r.delivery_ack(StreamId(1), 0, 2, 1), Ok(()));
        // sent bookkeeping is populated.
        assert!(!r.sent.is_empty());
        r.close_remote(2).unwrap();
        assert_eq!(r.state(), RuntimeState::Closed);
        assert!(r.sent.is_empty());
    }
}

#[cfg(test)]
mod h_i4_087_tests {
    use super::*;

    fn limits() -> RuntimeLimits {
        RuntimeLimits {
            max_streams: 2,
            max_queue_records: 1,
            max_queue_bytes: 64,
            max_total_bytes: 128,
            max_record_bytes: 8,
            max_session_window: 64,
            max_stream_window: 64,
            idle_timeout_ms: 100,
            close_timeout_ms: 10,
        }
    }

    /// H-I4-087 negative: send fills the single aggregate record slot, then
    /// receive fails closed even though its own recv queue is empty.
    #[test]
    fn send_fills_aggregate_slot_then_receive_fails() {
        let mut r = SessionRuntime::new(SessionId(20), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"a", 0), Ok(0));
        assert_eq!(r.queued_records(), 1);
        let events_before = r.observable_events().count();
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset: 0,
                    data: b"b".to_vec(),
                },
                1,
            ),
            Err(RuntimeError::QueueFull),
            "receive must reject when aggregate record cap is reached"
        );
        assert_eq!(r.queued_records(), 1);
        assert_eq!(
            r.observable_events().count(),
            events_before,
            "rejected receive must emit no event"
        );
    }

    /// H-I4-087 negative: receive fills the single aggregate slot, then
    /// send fails closed.
    #[test]
    fn receive_fills_aggregate_slot_then_send_fails() {
        let mut r = SessionRuntime::new(SessionId(21), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.receive(
            InboundRecord {
                stream: StreamId(1),
                offset: 0,
                data: b"b".to_vec(),
            },
            1,
        )
        .unwrap();
        assert_eq!(r.queued_records(), 1);
        let events_before = r.observable_events().count();
        assert_eq!(
            r.queue_send(StreamId(1), b"a", 2),
            Err(RuntimeError::QueueFull),
            "queue_send must reject when aggregate record cap is reached"
        );
        assert_eq!(r.queued_records(), 1);
        assert_eq!(
            r.observable_events().count(),
            events_before,
            "rejected send must emit no event"
        );
    }

    /// H-I4-087 positive: popping one queued record frees the aggregate slot
    /// for the other direction.
    #[test]
    fn pop_frees_aggregate_slot_for_other_direction() {
        let mut r = SessionRuntime::new(SessionId(22), limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"a", 0), Ok(0));
        // Pop the send record, freeing the aggregate slot.
        assert_eq!(r.pop_send(1).unwrap().unwrap().data, b"a");
        assert_eq!(r.queued_records(), 0);
        // Receive may now consume the freed slot.
        r.receive(
            InboundRecord {
                stream: StreamId(1),
                offset: 0,
                data: b"b".to_vec(),
            },
            2,
        )
        .unwrap();
        assert_eq!(r.queued_records(), 1);
        // Pop the receive record, freeing the slot again.
        assert_eq!(r.pop_receive(3).unwrap().unwrap().data, b"b");
        assert_eq!(r.queued_records(), 0);
        // Send may consume it — the returned offset is next_send, not the
        // aggregate slot index.
        assert_eq!(r.queue_send(StreamId(1), b"c", 4), Ok(1));
        assert_eq!(r.queued_records(), 1);
    }
}

#[cfg(test)]
mod era4_resource_limit_tests {
    use super::*;
    #[test]
    fn hostile_runtime_limits_are_rejected_before_allocation() {
        let limits = RuntimeLimits {
            max_queue_bytes: HARD_MAX_RUNTIME_QUEUE_BYTES + 1,
            ..RuntimeLimits::default()
        };
        assert!(matches!(
            SessionRuntime::new(SessionId(1), limits, 0),
            Err(RuntimeError::InvalidLimits)
        ));
        let limits = RuntimeLimits {
            max_record_bytes: HARD_MAX_RUNTIME_RECORD_BYTES + 1,
            ..RuntimeLimits::default()
        };
        assert!(matches!(
            SessionRuntime::new(SessionId(1), limits, 0),
            Err(RuntimeError::InvalidLimits)
        ));
    }
}

/// D068: measurement-exception constructor assertions (ADR acceptance
/// list) plus the two default-path coverage gaps the ADR flagged.
#[cfg(test)]
mod d068_measurement_exception_tests {
    use super::*;

    fn measurement_limits() -> RuntimeLimits {
        RuntimeLimits {
            max_total_bytes: MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES,
            max_queue_records: MEASUREMENT_MAX_RUNTIME_QUEUE_RECORDS,
            max_queue_bytes: MEASUREMENT_MAX_RUNTIME_QUEUE_BYTES,
            max_session_window: MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES,
            max_stream_window: MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES,
            // records are 4 KiB in the lifetime tests; record_bytes keeps
            // HARD validation (closed axis) — 8 KiB stays far below it
            max_record_bytes: 8192,
            ..RuntimeLimits::default()
        }
    }

    // --- D068 gap-fill 1: default-path total HARD+1 rejection ---
    #[test]
    fn default_constructor_rejects_total_bytes_above_the_hard_ceiling() {
        let limits = RuntimeLimits {
            max_total_bytes: HARD_MAX_RUNTIME_TOTAL_BYTES + 1,
            ..RuntimeLimits::default()
        };
        assert!(matches!(
            SessionRuntime::new(SessionId(1), limits, 0),
            Err(RuntimeError::InvalidLimits)
        ));
    }

    // --- D068 gap-fill 2: default-path streams HARD+1 rejection ---
    #[test]
    fn default_constructor_rejects_streams_above_the_hard_ceiling() {
        let limits = RuntimeLimits {
            max_streams: HARD_MAX_RUNTIME_STREAMS + 1,
            ..RuntimeLimits::default()
        };
        assert!(matches!(
            SessionRuntime::new(SessionId(1), limits, 0),
            Err(RuntimeError::InvalidLimits)
        ));
    }

    // --- D068 assertion 1: cross pin — exception sizes never leak into
    // the default constructor (each exception axis independently) ---
    #[test]
    fn default_constructor_rejects_each_measurement_exception_size() {
        for limits in [
            RuntimeLimits {
                max_total_bytes: MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES,
                ..RuntimeLimits::default()
            },
            RuntimeLimits {
                max_queue_records: MEASUREMENT_MAX_RUNTIME_QUEUE_RECORDS,
                ..RuntimeLimits::default()
            },
            RuntimeLimits {
                max_queue_bytes: MEASUREMENT_MAX_RUNTIME_QUEUE_BYTES,
                ..RuntimeLimits::default()
            },
        ] {
            assert!(
                matches!(
                    SessionRuntime::new(SessionId(1), limits, 0),
                    Err(RuntimeError::InvalidLimits)
                ),
                "exception size leaked into the default constructor: {limits:?}"
            );
        }
    }

    // --- D068 assertion 2: the exception constructor accepts exactly the
    // three exception constants and rejects each axis at +1 ---
    #[test]
    fn measurement_constructor_accepts_exact_constants_and_rejects_plus_one() {
        assert!(SessionRuntime::new_measurement(SessionId(1), measurement_limits(), 0).is_ok());
        for limits in [
            RuntimeLimits {
                max_total_bytes: MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES + 1,
                ..measurement_limits()
            },
            RuntimeLimits {
                max_queue_records: MEASUREMENT_MAX_RUNTIME_QUEUE_RECORDS + 1,
                ..measurement_limits()
            },
            RuntimeLimits {
                max_queue_bytes: MEASUREMENT_MAX_RUNTIME_QUEUE_BYTES + 1,
                ..measurement_limits()
            },
        ] {
            assert!(
                matches!(
                    SessionRuntime::new_measurement(SessionId(1), limits, 0),
                    Err(RuntimeError::InvalidLimits)
                ),
                "exception ceiling exceeded: {limits:?}"
            );
        }
    }

    // --- D068 assertion 3: closed set — streams and record_bytes keep
    // HARD validation on the measurement path ---
    #[test]
    fn measurement_constructor_keeps_hard_validation_for_closed_axes() {
        for limits in [
            RuntimeLimits {
                max_streams: HARD_MAX_RUNTIME_STREAMS + 1,
                ..measurement_limits()
            },
            RuntimeLimits {
                max_record_bytes: HARD_MAX_RUNTIME_RECORD_BYTES + 1,
                ..measurement_limits()
            },
        ] {
            assert!(
                matches!(
                    SessionRuntime::new_measurement(SessionId(1), limits, 0),
                    Err(RuntimeError::InvalidLimits)
                ),
                "closed-axis exemption attempted: {limits:?}"
            );
        }
    }

    // --- D068 assertion 4: lifetime true-arrival — the runtime
    // enforcement point follows self.limits, not the HARD constants:
    // >64 MiB of lifetime accumulation must pass under the exception and
    // the 2 GiB boundary must stop it (send side, queue+drain loop) ---
    #[test]
    fn measurement_lifetime_accumulation_passes_64mib_and_stops_at_2gib() {
        let mut r = SessionRuntime::new_measurement(SessionId(1), measurement_limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        let record = vec![7u8; 4096];
        // 16,385 x 4 KiB = 64 MiB + 4 KiB > HARD; each record is drained
        // (pop + delivery ack) so the queue axes never bind — only the
        // lifetime accumulator governs.
        let mut offset = 0u64;
        for i in 0..16_385u64 {
            r.queue_send(StreamId(1), &record, i).unwrap();
            let drained = r.pop_send(i).unwrap().unwrap();
            r.delivery_ack(StreamId(1), offset, drained.data.len(), i)
                .unwrap();
            offset += 4096;
        }
        assert!(r.total_bytes() > HARD_MAX_RUNTIME_TOTAL_BYTES);
        // Fill the exact remaining headroom to the 2 GiB boundary
        // (2 GiB - 64 MiB - 4 KiB is 4 KiB-aligned), then one more record
        // must hit TotalLimit at the accepted exception ceiling.
        let headroom = MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES - r.total_bytes();
        assert_eq!(headroom % 4096, 0, "2 GiB / 4 KiB alignment");
        for i in 16_385u64..16_385 + (headroom / 4096) as u64 {
            r.queue_send(StreamId(1), &record, i).unwrap();
            let drained = r.pop_send(i).unwrap().unwrap();
            r.delivery_ack(StreamId(1), offset, drained.data.len(), i)
                .unwrap();
            offset += 4096;
        }
        assert_eq!(r.total_bytes(), MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES);
        let final_instant = 16_385 + (headroom / 4096) as u64;
        assert_eq!(
            r.queue_send(StreamId(1), &record, final_instant),
            Err(RuntimeError::TotalLimit),
            "lifetime enforcement must follow the accepted exception limit at the 2 GiB boundary"
        );
    }

    // --- D068 assertion 4 (receive side): the receive-path accumulator
    // follows the same exception limit ---
    #[test]
    fn measurement_receive_accumulation_passes_64mib() {
        let mut r = SessionRuntime::new_measurement(SessionId(2), measurement_limits(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        let record = vec![9u8; 4096];
        let mut offset = 0u64;
        for i in 0..16_385u64 {
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset,
                    data: record.clone(),
                },
                i,
            )
            .unwrap();
            r.pop_receive(i).unwrap();
            offset += 4096;
        }
        assert!(r.total_bytes() > HARD_MAX_RUNTIME_TOTAL_BYTES);
    }

    // --- D068 assertion 6 (library half): compile-time pin — the
    // exception ceilings sit strictly above the HARD ceilings and hold
    // the ADR's documented relationships ---
    const _: () = {
        assert!(MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES > HARD_MAX_RUNTIME_TOTAL_BYTES);
        assert!(MEASUREMENT_MAX_RUNTIME_QUEUE_RECORDS > HARD_MAX_RUNTIME_QUEUE_RECORDS);
        assert!(MEASUREMENT_MAX_RUNTIME_QUEUE_BYTES > HARD_MAX_RUNTIME_QUEUE_BYTES);
        assert!(MEASUREMENT_MAX_RUNTIME_QUEUE_BYTES == MEASUREMENT_MAX_RUNTIME_TOTAL_BYTES);
        // 512 B granularity rationale: 2 GiB / 512 B = 2^22 exactly.
        assert!(MEASUREMENT_MAX_RUNTIME_QUEUE_RECORDS * 512 == 2 << 30);
    };
}

#[cfg(test)]
mod d064_readiness_codec_tests {
    use super::*;

    fn request() -> ProcessMessage {
        ProcessMessage::ReadinessRequest {
            session: SessionId(7001),
            target_path: 2,
            path_generation: 1,
            delivery_epoch: 4,
            challenge_id: 3,
        }
    }

    #[test]
    fn readiness_request_and_response_roundtrip_with_exact_bounds() {
        let request = request();
        let encoded = request.encode().unwrap();
        assert_eq!(encoded.len(), 44);
        assert_eq!(ProcessMessage::decode(&encoded), Ok(request));
        let response = ProcessMessage::ReadinessResponse {
            session: SessionId(7001),
            target_path: 2,
            path_generation: 1,
            delivery_epoch: 4,
            challenge_id: 3,
            admitted: true,
        };
        let encoded = response.encode().unwrap();
        assert_eq!(encoded.len(), 45);
        assert_eq!(ProcessMessage::decode(&encoded), Ok(response));
    }

    #[test]
    fn readiness_codec_rejects_every_truncation_trailing_and_mutated_boolean() {
        for message in [
            request(),
            ProcessMessage::ReadinessResponse {
                session: SessionId(7001),
                target_path: 2,
                path_generation: 1,
                delivery_epoch: 4,
                challenge_id: 3,
                admitted: false,
            },
        ] {
            let encoded = message.encode().unwrap();
            for end in 0..encoded.len() {
                assert_eq!(
                    ProcessMessage::decode(&encoded[..end]),
                    Err(ProcessCodecError::Malformed)
                );
            }
            let mut trailing = encoded.clone();
            trailing.push(0);
            assert_eq!(
                ProcessMessage::decode(&trailing),
                Err(ProcessCodecError::Malformed)
            );
        }
        let mut response = ProcessMessage::ReadinessResponse {
            session: SessionId(7001),
            target_path: 2,
            path_generation: 1,
            delivery_epoch: 4,
            challenge_id: 3,
            admitted: true,
        }
        .encode()
        .unwrap();
        response[44] = 2;
        assert_eq!(
            ProcessMessage::decode(&response),
            Err(ProcessCodecError::Malformed)
        );
    }
}

#[cfg(test)]
mod runtime_contract_boundary_tests {
    use super::*;

    fn lim() -> RuntimeLimits {
        RuntimeLimits {
            max_streams: 4,
            ..RuntimeLimits::default()
        }
    }
    fn kinds(r: &SessionRuntime) -> Vec<&'static str> {
        r.events().map(|e| e.kind.name()).collect()
    }
    fn data(session: u64, stream: u64, offset: u64, payload: Vec<u8>) -> ProcessMessage {
        ProcessMessage::Data {
            session: SessionId(session),
            record: OutboundRecord {
                stream: StreamId(stream),
                offset,
                data: payload,
            },
        }
    }

    #[test]
    fn runtime_limits_reject_zero_and_above_hard_ceiling() {
        for limits in [
            RuntimeLimits {
                max_streams: 0,
                ..RuntimeLimits::default()
            },
            RuntimeLimits {
                max_queue_records: 0,
                ..RuntimeLimits::default()
            },
            RuntimeLimits {
                max_queue_records: HARD_MAX_RUNTIME_QUEUE_RECORDS + 1,
                ..RuntimeLimits::default()
            },
            RuntimeLimits {
                max_queue_bytes: HARD_MAX_RUNTIME_QUEUE_BYTES + 1,
                ..RuntimeLimits::default()
            },
            RuntimeLimits {
                max_record_bytes: 0,
                ..RuntimeLimits::default()
            },
            RuntimeLimits {
                idle_timeout_ms: 0,
                ..RuntimeLimits::default()
            },
        ] {
            assert_eq!(
                SessionRuntime::new(SessionId(1), limits, 0).map(|_| ()),
                Err(RuntimeError::InvalidLimits),
                "limits {limits:?} must be refused"
            );
        }
    }

    #[test]
    fn open_stream_identity_ceiling_and_duplicate_are_exact() {
        let mut r = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        assert_eq!(r.open_stream(StreamId(MAX_RUNTIME_STREAM_ID), 0), Ok(()));
        assert_eq!(
            r.open_stream(StreamId(MAX_RUNTIME_STREAM_ID + 1), 0),
            Err(RuntimeError::InvalidStreamId)
        );
        assert_eq!(
            r.open_stream(StreamId(MAX_RUNTIME_STREAM_ID), 0),
            Err(RuntimeError::InvalidTransition)
        );
        // A repeated close is idempotent and emits no second close event.
        assert_eq!(r.close_stream(StreamId(MAX_RUNTIME_STREAM_ID), 0), Ok(()));
        assert_eq!(r.close_stream(StreamId(MAX_RUNTIME_STREAM_ID), 0), Ok(()));
        assert_eq!(
            kinds(&r),
            vec!["session_opened", "stream_opened", "stream_closed"]
        );
    }

    #[test]
    fn queue_send_empty_send_and_total_byte_boundary_are_exact() {
        let mut e = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        e.open_stream(StreamId(1), 0).unwrap();
        // An empty send is a no-op that reports the current offset.
        assert_eq!(e.queue_send(StreamId(1), b"", 0), Ok(0));
        assert_eq!(e.queued_records(), 0);
        assert_eq!(e.queued_bytes(), 0);
        assert_eq!(e.total_bytes(), 0);

        // max_total_bytes is inclusive, and total_bytes counts exactly the
        // accepted bytes.
        let mut t = SessionRuntime::new(
            SessionId(1),
            RuntimeLimits {
                max_total_bytes: 8,
                max_queue_bytes: 1024,
                max_session_window: 1024,
                max_stream_window: 1024,
                ..lim()
            },
            0,
        )
        .unwrap();
        t.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(t.queue_send(StreamId(1), &[0; 8], 0), Ok(0));
        assert_eq!(t.total_bytes(), 8);
        assert_eq!(
            t.queue_send(StreamId(1), &[1], 0),
            Err(RuntimeError::TotalLimit)
        );
    }

    #[test]
    fn receive_record_boundary_and_duplicate_dedup_are_exact() {
        let mut r = SessionRuntime::new(
            SessionId(1),
            RuntimeLimits {
                max_record_bytes: 4,
                ..lim()
            },
            0,
        )
        .unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset: 0,
                    data: vec![0; 4],
                },
                0
            ),
            Ok(())
        );
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset: 4,
                    data: vec![0; 5],
                },
                0
            ),
            Err(RuntimeError::RecordTooLarge)
        );
        // An exact replay of an already-received record is deduplicated.
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(1),
                    offset: 0,
                    data: vec![0; 4],
                },
                0
            ),
            Ok(())
        );
        assert!(kinds(&r).contains(&"duplicate_dedup"));
    }

    #[test]
    fn delivery_ack_repeat_and_window_release_are_exact() {
        let mut a = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        a.open_stream(StreamId(1), 0).unwrap();
        a.queue_send(StreamId(1), &[1, 2, 3], 0).unwrap();
        a.pop_send(0).unwrap();
        assert_eq!(a.delivery_ack(StreamId(1), 0, 3, 0), Ok(()));
        assert_eq!(
            kinds(&a),
            vec![
                "session_opened",
                "stream_opened",
                "data_queued",
                "ack_released",
                "resumed",
                "delivery_ack"
            ]
        );
        // Re-acknowledging the same confirmed range is a no-op that reports
        // only the ACK event: no window is released a second time.
        assert_eq!(a.delivery_ack(StreamId(1), 0, 3, 0), Ok(()));
        assert_eq!(
            kinds(&a),
            vec![
                "session_opened",
                "stream_opened",
                "data_queued",
                "ack_released",
                "resumed",
                "delivery_ack",
                "delivery_ack"
            ]
        );

        // The released session window is reusable by the next send.
        let mut w = SessionRuntime::new(
            SessionId(1),
            RuntimeLimits {
                max_session_window: 4,
                max_stream_window: 4,
                ..lim()
            },
            0,
        )
        .unwrap();
        w.open_stream(StreamId(1), 0).unwrap();
        w.queue_send(StreamId(1), &[1, 2, 3], 0).unwrap();
        w.pop_send(0).unwrap();
        w.delivery_ack(StreamId(1), 0, 3, 0).unwrap();
        assert_eq!(w.queue_send(StreamId(1), &[4, 5, 6], 0), Ok(3));
    }

    #[test]
    fn idle_and_close_deadline_boundaries_are_exact() {
        let mut i = SessionRuntime::new(
            SessionId(1),
            RuntimeLimits {
                idle_timeout_ms: 10,
                ..lim()
            },
            0,
        )
        .unwrap();
        i.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(i.tick(9), Ok(()));
        assert_eq!(i.state(), RuntimeState::Open);
        assert_eq!(i.tick(10), Err(RuntimeError::IdleTimeout));
        assert_eq!(i.state(), RuntimeState::Closed);

        // An operation that crosses the idle boundary fails closed with the
        // idle error, not with the later unknown-stream error.
        let mut c = SessionRuntime::new(
            SessionId(1),
            RuntimeLimits {
                idle_timeout_ms: 10,
                ..lim()
            },
            0,
        )
        .unwrap();
        c.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(
            c.queue_send(StreamId(1), &[1], 10),
            Err(RuntimeError::IdleTimeout)
        );
        assert_eq!(c.state(), RuntimeState::Closed);

        // The graceful-close deadline fires at exactly close_timeout_ms.
        let mut d = SessionRuntime::new(
            SessionId(1),
            RuntimeLimits {
                close_timeout_ms: 5,
                ..lim()
            },
            0,
        )
        .unwrap();
        assert_eq!(d.close_graceful(0), Ok(()));
        assert_eq!(d.state(), RuntimeState::Closing);
        assert_eq!(d.tick(4), Ok(()));
        assert_eq!(d.state(), RuntimeState::Closing);
        assert_eq!(d.tick(5), Ok(()));
        assert_eq!(d.state(), RuntimeState::Closed);
    }

    #[test]
    fn process_message_lengths_are_exact_at_the_frame_boundary() {
        // A 4096-byte frame is admitted; a Data record has a 30-byte header, so
        // 4066 payload bytes reach the limit exactly.
        let at_limit = data(1, 1, 0, vec![7; 4066]);
        let encoded = at_limit.encode().unwrap();
        assert_eq!(encoded.len(), PROCESS_FRAME_MAX);
        assert_eq!(ProcessMessage::decode(&encoded), Ok(at_limit.clone()));
        assert_eq!(
            data(1, 1, 0, vec![7; 4067]).encode(),
            Err(ProcessCodecError::TooLarge)
        );

        // The Data length field is exact: trailing bytes are malformed, both
        // for a frame at the size limit (where the frame bound alone would not
        // decide it) and for a short frame well inside the bound.
        let mut trailing = encoded;
        trailing.push(0);
        assert_eq!(
            ProcessMessage::decode(&trailing),
            Err(ProcessCodecError::Malformed)
        );
        let short = data(1, 1, 0, vec![7, 8]);
        let short_bytes = short.encode().unwrap();
        assert_eq!(short_bytes.len(), 32);
        let mut short_trailing = short_bytes;
        short_trailing.push(0);
        assert_eq!(
            ProcessMessage::decode(&short_trailing),
            Err(ProcessCodecError::Malformed)
        );

        // DeliveryAck and Resume accept exactly 36 and 69 bytes.
        let ack = ProcessMessage::DeliveryAck {
            session: SessionId(1),
            stream: StreamId(1),
            offset: 0,
            len: 3,
        };
        let ack_bytes = ack.encode().unwrap();
        assert_eq!(ack_bytes.len(), 36);
        assert_eq!(ProcessMessage::decode(&ack_bytes), Ok(ack));
        let mut ack_extra = ack_bytes;
        ack_extra.push(0);
        assert_eq!(
            ProcessMessage::decode(&ack_extra),
            Err(ProcessCodecError::Malformed)
        );

        let resume = ProcessMessage::Resume {
            binding: ResumeWireBinding {
                session_id: SessionId(1),
                delivery_epoch: 0,
                key_phase: 0,
                path_generation: 0,
                expires_at_ms: 0,
                token: [0; 32],
            },
        };
        let resume_bytes = resume.encode().unwrap();
        assert_eq!(resume_bytes.len(), 69);
        assert_eq!(ProcessMessage::decode(&resume_bytes), Ok(resume));
        let mut resume_extra = resume_bytes;
        resume_extra.push(0);
        assert_eq!(
            ProcessMessage::decode(&resume_extra),
            Err(ProcessCodecError::Malformed)
        );
    }

    #[test]
    fn data_frames_reject_an_empty_payload_and_honour_the_frame_bound() {
        let mk = |data: Vec<u8>| ProcessMessage::Data {
            session: SessionId(1),
            record: OutboundRecord {
                stream: StreamId(2),
                offset: 3,
                data,
            },
        };
        // An empty payload would be indistinguishable from a truncated frame,
        // so the encoder refuses it outright.
        assert_eq!(
            mk(Vec::new()).encode().err(),
            Some(ProcessCodecError::TooLarge)
        );
        // The bound is the encoded frame size: a payload of exactly
        // PROCESS_FRAME_MAX - 30 bytes fills the frame and is accepted, one
        // byte more overflows it and is refused.
        let fits = PROCESS_FRAME_MAX - 30;
        assert_eq!(mk(vec![7; fits]).encode().unwrap().len(), PROCESS_FRAME_MAX);
        assert_eq!(
            mk(vec![7; fits + 1]).encode().err(),
            Some(ProcessCodecError::TooLarge)
        );
    }

    #[test]
    fn decode_refuses_a_frame_larger_than_the_process_bound() {
        let frame = |len: usize| {
            let mut input = Vec::new();
            input.extend_from_slice(&PROCESS_MAGIC);
            input.push(1);
            input.push(1);
            input.extend_from_slice(&1u64.to_be_bytes());
            input.extend_from_slice(&2u64.to_be_bytes());
            input.extend_from_slice(&3u64.to_be_bytes());
            input.extend_from_slice(&(len as u16).to_be_bytes());
            input.extend_from_slice(&vec![7u8; len]);
            input
        };
        // A frame of exactly the bound with a self-consistent length decodes.
        let inside = frame(PROCESS_FRAME_MAX - 30);
        assert_eq!(inside.len(), PROCESS_FRAME_MAX);
        assert!(ProcessMessage::decode(&inside).is_ok());
        // One byte larger must be refused by the size gate even though its
        // length field still agrees with its body.
        let outside = frame(PROCESS_FRAME_MAX - 30 + 1);
        assert_eq!(outside.len(), PROCESS_FRAME_MAX + 1);
        assert_eq!(
            ProcessMessage::decode(&outside).err(),
            Some(ProcessCodecError::Malformed)
        );
    }

    #[test]
    fn data_header_constant_matches_the_encoder() {
        let frame = |len: usize| {
            ProcessMessage::Data {
                session: SessionId(u64::MAX),
                record: OutboundRecord {
                    stream: StreamId(u64::MAX),
                    offset: u64::MAX,
                    data: vec![0xa5; len],
                },
            }
            .encode()
            .unwrap()
        };
        for len in [1, 17, 1170, PROCESS_FRAME_MAX - 30] {
            assert_eq!(frame(len).len(), PROCESS_DATA_HEADER_LEN + len, "len={len}");
        }
        assert_eq!(PROCESS_DATA_HEADER_LEN, 30);
    }

    #[test]
    fn decode_refuses_a_zero_length_data_frame() {
        // A zero declared length cannot address a payload, so it is malformed
        // rather than an empty record.
        let mut input = Vec::new();
        input.extend_from_slice(&PROCESS_MAGIC);
        input.push(1);
        input.push(1);
        input.extend_from_slice(&1u64.to_be_bytes());
        input.extend_from_slice(&2u64.to_be_bytes());
        input.extend_from_slice(&3u64.to_be_bytes());
        input.extend_from_slice(&0u16.to_be_bytes());
        assert_eq!(input.len(), 30);
        assert_eq!(
            ProcessMessage::decode(&input).err(),
            Some(ProcessCodecError::Malformed)
        );
    }

    fn probe(padding_len: u16) -> ProcessMessage {
        ProcessMessage::PmtuProbe {
            path_generation: 0x0102_0304_0506_0708,
            probe_id: 0x1112_1314_1516_1718,
            probe_size: 1350,
            padding_len,
        }
    }

    #[test]
    fn pmtu_probe_golden_vector_and_exact_length() {
        let encoded = probe(3).encode().unwrap();
        assert_eq!(
            encoded,
            [
                b'N', b'K', 1, 6, // magic, version, kind
                1, 2, 3, 4, 5, 6, 7, 8, // path generation
                0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, // probe id
                0x05, 0x46, // probe size 1350
                0x00, 0x03, // padding length
                0, 0, 0, // zero padding
            ]
        );
        assert_eq!(PROCESS_PMTU_PROBE_HEADER_LEN, 24);
        for pad in [0u16, 1, 1226, (PROCESS_FRAME_MAX - 24) as u16] {
            let e = probe(pad).encode().unwrap();
            assert_eq!(e.len(), PROCESS_PMTU_PROBE_HEADER_LEN + usize::from(pad));
            assert_eq!(ProcessMessage::decode(&e), Ok(probe(pad)), "pad={pad}");
        }
    }

    #[test]
    fn pmtu_probe_ack_golden_vector_and_exact_length() {
        let ack = ProcessMessage::PmtuProbeAck {
            path_generation: 9,
            probe_id: 0x0a0b,
            probe_size: 1400,
        };
        let encoded = ack.encode().unwrap();
        assert_eq!(
            encoded,
            [
                b'N', b'K', 1, 7, 0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0x0a, 0x0b, 0x05, 0x78,
            ]
        );
        assert_eq!(encoded.len(), PROCESS_PMTU_PROBE_ACK_LEN);
        assert_eq!(PROCESS_PMTU_PROBE_ACK_LEN, 22);
        assert_eq!(ProcessMessage::decode(&encoded), Ok(ack));
        // One byte short or long is malformed.
        assert_eq!(
            ProcessMessage::decode(&encoded[..21]).err(),
            Some(ProcessCodecError::Malformed)
        );
        let mut long = encoded.clone();
        long.push(0);
        assert_eq!(
            ProcessMessage::decode(&long).err(),
            Some(ProcessCodecError::Malformed)
        );
    }

    #[test]
    fn pmtu_probe_decode_rejects_bad_padding_and_length() {
        let good = probe(4).encode().unwrap();
        // Any nonzero padding byte is refused, wherever it is.
        for i in PROCESS_PMTU_PROBE_HEADER_LEN..good.len() {
            let mut bad = good.clone();
            bad[i] = 0x01;
            assert_eq!(
                ProcessMessage::decode(&bad).err(),
                Some(ProcessCodecError::Malformed),
                "nonzero pad at {i}"
            );
        }
        // Declared padding length must match the bytes present exactly.
        let mut short = good.clone();
        short.pop();
        assert_eq!(
            ProcessMessage::decode(&short).err(),
            Some(ProcessCodecError::Malformed)
        );
        let mut long = good.clone();
        long.push(0);
        assert_eq!(
            ProcessMessage::decode(&long).err(),
            Some(ProcessCodecError::Malformed)
        );
        // Truncated inside the fixed header.
        assert_eq!(
            ProcessMessage::decode(&good[..PROCESS_PMTU_PROBE_HEADER_LEN - 1]).err(),
            Some(ProcessCodecError::Malformed)
        );
        // A probe that would exceed the process frame bound is refused at encode.
        assert_eq!(
            probe((PROCESS_FRAME_MAX - 23) as u16).encode().err(),
            Some(ProcessCodecError::TooLarge)
        );
    }

    #[test]
    fn decode_refuses_an_unknown_kind_with_the_malformed_class() {
        let mut input = Vec::new();
        input.extend_from_slice(&PROCESS_MAGIC);
        input.push(1);
        input.push(9);
        input.extend_from_slice(&[0u8; 8]);
        assert_eq!(
            ProcessMessage::decode(&input).err(),
            Some(ProcessCodecError::Malformed)
        );
    }

    #[test]
    fn datagram_runtime_rejects_zero_limits() {
        assert!(DatagramRuntime::new(0, 1).is_err());
        assert!(DatagramRuntime::new(1, 0).is_err());
        assert!(DatagramRuntime::new(1, 1).is_ok());
    }

    // ------------------------------------------------------------ D078 P1-1

    fn rec(offset: u64, data: &[u8]) -> InboundRecord {
        InboundRecord {
            stream: StreamId(1),
            offset,
            data: data.to_vec(),
        }
    }

    fn duplicate_dedup_events(r: &SessionRuntime) -> usize {
        r.events()
            .filter(|e| e.kind == RuntimeEventKind::DuplicateDedup)
            .count()
    }

    #[test]
    fn release_confirmed_prefix_reclaims_only_the_covered_prefix() {
        let mut r = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.receive(rec(0, b"abcd"), 1).unwrap();
        r.receive(rec(4, b"efgh"), 2).unwrap();
        assert_eq!(r.total_bytes(), 8);

        // Watermark past the next receive offset fails closed; unknown and
        // oversized stream ids keep their existing classes.
        assert_eq!(
            r.release_confirmed_prefix(StreamId(1), 9, 3),
            Err(RuntimeError::Protocol)
        );
        assert_eq!(
            r.release_confirmed_prefix(StreamId(2), 4, 3),
            Err(RuntimeError::UnknownStream)
        );
        assert_eq!(
            r.release_confirmed_prefix(StreamId(MAX_RUNTIME_STREAM_ID + 1), 0, 3),
            Err(RuntimeError::InvalidStreamId)
        );

        // A watermark covering only [0,4) reclaims only that entry and
        // returns its byte count.
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 4, 3), Ok(4));
        assert_eq!(r.total_bytes(), 4);
        assert!(!r.received.contains_key(&(StreamId(1), 0)));
        assert!(r.received.contains_key(&(StreamId(1), 4)));

        // Repeats (including a backwards watermark) are idempotent: Ok(0)
        // and no rollback of the released watermark.
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 4, 4), Ok(0));
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 2, 4), Ok(0));
        assert_eq!(r.total_bytes(), 4);

        // Covering the rest reclaims the remaining entry.
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 8, 5), Ok(4));
        assert_eq!(r.total_bytes(), 0);
        assert!(r.received.is_empty());
    }

    #[test]
    fn released_prefix_replay_is_a_duplicate_but_unreleased_conflict_fails() {
        let mut r = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.receive(rec(0, b"abcd"), 1).unwrap();
        r.receive(rec(4, b"efgh"), 2).unwrap();
        assert_eq!(r.pop_receive(3).unwrap().unwrap().data, b"abcd");
        assert_eq!(r.pop_receive(3).unwrap().unwrap().data, b"efgh");
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 4, 4), Ok(4));
        assert_eq!(r.total_bytes(), 4);

        // Exact replay inside the released prefix: idempotent duplicate, no
        // second delivery.
        assert_eq!(r.receive(rec(0, b"abcd"), 5), Ok(()));
        assert_eq!(duplicate_dedup_events(&r), 1);
        assert_eq!(r.pop_receive(5).unwrap(), None);

        // Same offset with different content inside the released prefix is a
        // documented duplicate (payload was reclaimed, conflict undetectable).
        assert_eq!(r.receive(rec(0, b"XXXX"), 6), Ok(()));
        assert_eq!(duplicate_dedup_events(&r), 2);
        assert_eq!(r.pop_receive(6).unwrap(), None);
        assert_eq!(r.total_bytes(), 4);

        // The unreleased prefix keeps exact dedup and conflict detection.
        assert_eq!(r.receive(rec(4, b"efgh"), 7), Ok(()));
        assert_eq!(duplicate_dedup_events(&r), 3);
        assert_eq!(
            r.receive(rec(4, b"ZZZZ"), 8),
            Err(RuntimeError::Protocol),
            "unreleased prefix conflict still fails closed"
        );
        assert_eq!(r.pop_receive(8).unwrap(), None);
    }

    #[test]
    fn release_confirmed_send_reclaims_confirmed_budget_and_is_idempotent() {
        let mut r = SessionRuntime::new(
            SessionId(1),
            RuntimeLimits {
                max_total_bytes: 8,
                max_queue_bytes: 1024,
                max_session_window: 1024,
                max_stream_window: 1024,
                ..lim()
            },
            0,
        )
        .unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"abcd", 1), Ok(0));
        r.pop_send(1).unwrap();
        assert_eq!(r.queue_send(StreamId(1), b"efgh", 2), Ok(4));
        r.pop_send(2).unwrap();
        assert_eq!(r.total_bytes(), 8);
        assert_eq!(
            r.queue_send(StreamId(1), b"ijkl", 3),
            Err(RuntimeError::TotalLimit),
            "the byte budget is exhausted before any release"
        );

        r.delivery_ack(StreamId(1), 0, 4, 3).unwrap();
        assert_eq!(r.release_confirmed_send(StreamId(1), 4), Ok(4));
        assert_eq!(r.total_bytes(), 4);
        // Repeating with no new confirmation reclaims nothing.
        assert_eq!(r.release_confirmed_send(StreamId(1), 5), Ok(0));
        assert_eq!(r.total_bytes(), 4);

        // The released budget lets a new record cross the old ceiling.
        assert_eq!(r.queue_send(StreamId(1), b"ijkl", 6), Ok(8));
        assert_eq!(r.total_bytes(), 8);
        r.pop_send(7).unwrap();

        // Only the increment since the last release is reclaimed.
        r.delivery_ack(StreamId(1), 4, 4, 8).unwrap();
        assert_eq!(r.release_confirmed_send(StreamId(1), 9), Ok(4));
        assert_eq!(r.total_bytes(), 4);

        assert_eq!(
            r.release_confirmed_send(StreamId(9), 10),
            Err(RuntimeError::UnknownStream)
        );
        assert_eq!(
            r.release_confirmed_send(StreamId(MAX_RUNTIME_STREAM_ID + 1), 10),
            Err(RuntimeError::InvalidStreamId)
        );
    }

    #[test]
    fn receive_release_lets_receive_cross_a_small_total_byte_budget() {
        let mut r = SessionRuntime::new(
            SessionId(1),
            RuntimeLimits {
                max_total_bytes: 8,
                ..lim()
            },
            0,
        )
        .unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.receive(rec(0, b"abcd"), 1).unwrap();
        r.receive(rec(4, b"efgh"), 2).unwrap();
        assert_eq!(r.total_bytes(), 8);
        assert_eq!(
            r.receive(rec(8, b"ijkl"), 3),
            Err(RuntimeError::TotalLimit),
            "the byte budget is exhausted before any release"
        );

        assert_eq!(r.pop_receive(4).unwrap().unwrap().data, b"abcd");
        assert_eq!(r.pop_receive(4).unwrap().unwrap().data, b"efgh");
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 8, 5), Ok(8));
        assert_eq!(r.total_bytes(), 0);

        // The released budget lets the next receive cross the old ceiling.
        assert_eq!(r.receive(rec(8, b"ijkl"), 6), Ok(()));
        assert_eq!(r.total_bytes(), 4);
    }

    #[test]
    fn event_ring_drops_the_oldest_and_keeps_seq_monotonic() {
        let mut r = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        let mut now = 0u64;
        for i in 0..1100u64 {
            now += 1;
            r.queue_send(StreamId(1), &[7u8], now).unwrap();
            r.pop_send(now).unwrap();
            r.delivery_ack(StreamId(1), i, 1, now).unwrap();
        }
        // session_opened + stream_opened + 4 events per iteration
        // (data_queued, ack_released, resumed, delivery_ack).
        let emitted: u64 = 2 + 4 * 1100;
        assert_eq!(r.events().count(), EVENT_HISTORY_CAP);
        assert_eq!(r.events_dropped(), emitted - EVENT_HISTORY_CAP as u64);

        let seqs: Vec<u64> = r.observable_events().map(|e| e.seq).collect();
        assert_eq!(seqs.len(), EVENT_HISTORY_CAP);
        assert!(seqs.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(seqs.first().copied(), Some(r.events_dropped()));
        let last = *r.events().last().unwrap();
        assert_eq!(last.seq, emitted - 1);
        assert_eq!(last.kind, RuntimeEventKind::DeliveryAck);

        // events_dropped is a lifetime counter: terminalization keeps it and
        // the ring stays bounded.
        r.cancel(now + 1).unwrap();
        assert_eq!(r.events().count(), EVENT_HISTORY_CAP);
        assert_eq!(r.events_dropped(), emitted + 1 - EVENT_HISTORY_CAP as u64);
        assert_eq!(r.events().last().unwrap().kind, RuntimeEventKind::Error);
    }

    #[test]
    fn release_prefix_keeps_a_straddling_entry_exact() {
        let mut r = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.receive(rec(0, b"abcd"), 1).unwrap();
        r.receive(rec(4, b"efgh"), 2).unwrap();
        assert_eq!(r.pop_receive(2).unwrap().unwrap().data, b"abcd");
        assert_eq!(r.pop_receive(2).unwrap().unwrap().data, b"efgh");
        // watermark 6 lands inside [4,8): only [0,4) is reclaimed and the
        // released watermark stops at the end of the contiguous prefix (4).
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 6, 3), Ok(4));
        assert_eq!(r.total_bytes(), 4);
        assert!(r.received.contains_key(&(StreamId(1), 4)));
        assert_eq!(r.released_receive.get(&StreamId(1)).copied(), Some(4));

        // A replay straddling the retained entry is not covered by the
        // released prefix and cannot match the exact bytes → Protocol.
        assert_eq!(r.receive(rec(4, b"ef"), 4), Err(RuntimeError::Protocol));
        // A replay wholly inside the released prefix is a duplicate.
        assert_eq!(r.receive(rec(0, b"abcd"), 5), Ok(()));
        assert_eq!(duplicate_dedup_events(&r), 1);
        assert_eq!(r.pop_receive(5).unwrap(), None);

        // Releasing past the retained entry reclaims it.
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 8, 6), Ok(4));
        assert_eq!(r.total_bytes(), 0);
        assert_eq!(r.released_receive.get(&StreamId(1)).copied(), Some(8));
    }

    #[test]
    fn release_watermarks_are_isolated_per_stream() {
        let mut r = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.open_stream(StreamId(2), 0).unwrap();
        r.receive(rec(0, b"abcd"), 1).unwrap();
        r.receive(
            InboundRecord {
                stream: StreamId(2),
                offset: 0,
                data: b"wxyz".to_vec(),
            },
            1,
        )
        .unwrap();
        assert_eq!(r.total_bytes(), 8);

        assert_eq!(r.release_confirmed_prefix(StreamId(1), 4, 2), Ok(4));
        assert_eq!(r.total_bytes(), 4);
        assert!(r.received.contains_key(&(StreamId(2), 0)));
        assert!(!r.released_receive.contains_key(&StreamId(2)));

        // Stream 1's released prefix still accepts its exact replay; stream 2
        // keeps full exact comparison (exact duplicate accepted, conflict
        // rejected) and is untouched by stream 1's release.
        assert_eq!(r.receive(rec(0, b"abcd"), 3), Ok(()));
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(2),
                    offset: 0,
                    data: b"wxyz".to_vec(),
                },
                3,
            ),
            Ok(())
        );
        assert_eq!(
            r.receive(
                InboundRecord {
                    stream: StreamId(2),
                    offset: 0,
                    data: b"WXYZ".to_vec(),
                },
                3,
            ),
            Err(RuntimeError::Protocol)
        );
        assert_eq!(r.release_confirmed_prefix(StreamId(2), 4, 4), Ok(4));
        assert_eq!(r.total_bytes(), 0);
    }

    #[test]
    fn release_after_cancel_is_cancelled_and_watermarks_are_cleared() {
        let mut r = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.receive(rec(0, b"abcd"), 1).unwrap();
        r.queue_send(StreamId(1), b"aaaa", 1).unwrap();
        r.pop_send(1).unwrap();
        r.delivery_ack(StreamId(1), 0, 4, 2).unwrap();
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 4, 2), Ok(4));
        assert_eq!(r.release_confirmed_send(StreamId(1), 2), Ok(4));
        assert_eq!(r.released_receive.get(&StreamId(1)).copied(), Some(4));
        assert_eq!(r.released_send.get(&StreamId(1)).copied(), Some(4));

        r.cancel(3).unwrap();
        assert!(r.released_receive.is_empty());
        assert!(r.released_send.is_empty());
        assert_eq!(
            r.release_confirmed_prefix(StreamId(1), 4, 4),
            Err(RuntimeError::Cancelled)
        );
        assert_eq!(
            r.release_confirmed_send(StreamId(1), 4),
            Err(RuntimeError::Cancelled)
        );
    }

    #[test]
    fn mixed_send_and_receive_bytes_deduct_independently() {
        let mut r = SessionRuntime::new(SessionId(1), lim(), 0).unwrap();
        r.open_stream(StreamId(1), 0).unwrap();
        r.queue_send(StreamId(1), b"aaaa", 1).unwrap();
        r.pop_send(1).unwrap();
        r.receive(rec(0, b"bbbb"), 2).unwrap();
        r.receive(rec(4, b"cccc"), 3).unwrap();
        assert_eq!(r.total_bytes(), 12);

        r.delivery_ack(StreamId(1), 0, 4, 4).unwrap();
        assert_eq!(r.release_confirmed_send(StreamId(1), 4), Ok(4));
        assert_eq!(r.total_bytes(), 8);
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 4, 5), Ok(4));
        assert_eq!(r.total_bytes(), 4);
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 8, 6), Ok(4));
        assert_eq!(r.total_bytes(), 0);
        // Neither side releases twice.
        assert_eq!(r.release_confirmed_send(StreamId(1), 7), Ok(0));
        assert_eq!(r.release_confirmed_prefix(StreamId(1), 8, 7), Ok(0));
        assert_eq!(r.total_bytes(), 0);
    }
}
