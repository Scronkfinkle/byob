//! Rooms (seam): several companions and the user in one chat, and hand-offs between
//! companions. The rooms workstream fills these in; until then rooms are refused with a plain
//! answer and turns go on as if there were none.

use std::sync::Arc;

use byob_types::companion::Room;

use super::WakeOutcome;
use crate::Engine;

/// `ClientMsg::SaveRoom`: check and save a room (an empty id makes a new one with its chat).
pub(crate) fn save_room(_e: &mut Engine, _room: Room) -> Result<Room, String> {
    Err("rooms aren't available yet".into())
}

/// `ClientMsg::DeleteRoom`.
pub(crate) fn delete_room(_e: &mut Engine, _id: &str) -> Result<(), String> {
    Err("rooms aren't available yet".into())
}

/// Which companion answers `text` typed in `chat` (an @mention, else the room's lead), if
/// `chat` is a room's.
pub(crate) fn route(_e: &Engine, _chat: &str, _text: &str) -> Option<String> {
    None
}

/// Shape a room's history for companion `actor`'s turn (whose messages are whose), where the
/// request messages are built.
pub(crate) fn shape_history(_e: &Engine, _actor: &str, _msgs: &mut Vec<byob_llm::ChatMessage>) {}

/// More for companion `actor`'s persona in `chat` (who else is in the room).
pub(crate) fn persona_extra(_e: &Engine, _chat: &str, _actor: &str) -> Option<String> {
    None
}

/// Tools companion `actor`'s turns in `chat` get (`hand_off`).
pub(crate) fn actor_tools(_e: &mut Engine, _actor: &str, _chat: &str) -> Vec<Arc<dyn byob_tools::Tool>> {
    Vec::new()
}

/// A companion's turn ended: a hand-off's result goes back where it came from.
pub(crate) fn on_turn_finished(_e: &mut Engine, _outcome: &WakeOutcome) {}
