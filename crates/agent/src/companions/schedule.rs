//! The heartbeat (seam): a companion's morning check-in and its watches. The foundation calls
//! these at the right moments; the heartbeat workstream fills them in (watches are routines
//! with `companion` set, run by the routines scheduler; the check-in wakes the companion with
//! [`Engine::wake_companion`]).

use byob_types::companion::Companion;

use super::WakeOutcome;
use crate::Engine;

/// Companion `c` was saved (`created`: it's new), paused or woken: set up or change its
/// check-in and watches.
pub(crate) fn on_saved(_e: &mut Engine, _c: &Companion, _created: bool) {}

/// Companion `id` was deleted: its check-in and watches go (or become ordinary routines).
pub(crate) fn on_deleted(_e: &mut Engine, _id: &str) {}

/// The engine's tick (every 250 ms): start check-ins that are due.
pub(crate) fn tick(_e: &mut Engine, _now_ms: i64) {}

/// When companion `id` next wakes on its own (ms since the epoch), if it will.
pub(crate) fn next_wake(_e: &Engine, _id: &str) -> Option<i64> {
    None
}

/// A companion's turn ended (any: a wake, a watch's run, a turn the user started): digests,
/// and what its watches found since the last one.
pub(crate) fn on_wake_finished(_e: &mut Engine, _outcome: &WakeOutcome) {}
