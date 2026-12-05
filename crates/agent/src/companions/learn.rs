//! Learning (seam): feedback on a companion's messages (thumbs up or down, a "why"; edits,
//! rewinds, undos and denials count too) and the daily reflection that turns it into notes in
//! its memory. The learning workstream fills these in; until then feedback is refused with a
//! plain answer. Notes never change what a companion is allowed to do.

use serde_json::Value;

use crate::Engine;

/// `ClientMsg::Feedback` on entry `entry` of `chat`: `signal` (`up`, `down`, `note`; open)
/// and the user's `text`.
pub(crate) fn feedback(_e: &mut Engine, _chat: &str, _entry: u64, _signal: &str, _text: &str) -> Result<(), String> {
    Err("feedback on companions isn't available yet".into())
}

/// Something happened that may count as feedback (an engine event `event` with `data`: a
/// rewind, an undo, a denied approval).
pub(crate) fn observe(_e: &mut Engine, _event: &str, _data: &Value) {}

/// The engine's tick: reflect when it's time.
pub(crate) fn tick(_e: &mut Engine, _now_ms: i64) {}
