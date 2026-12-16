//! The chat's state as the model learns it: what changes during a chat (its artifacts, the
//! web apps' context, its seitan rooms, saved notes, the plan, the date; see
//! [`crate::hooks::CONTEXT_SECTIONS`]) isn't in the system prompt. A turn puts it in a note
//! before the user's message when it differs from what the chat last told the model, and the
//! note is saved with the message (its model text), so later requests send that message the
//! same. Every request of a chat then starts with the same bytes (the system prompt, the
//! tools, the earlier messages) and the server's prompt cache holds; only a compaction
//! rewrites the start, and the next turn's note tells the state again.

use std::collections::BTreeMap;

use byob_protocol::{Entry, EntryRole};

const OPEN: &str = "<byob-context>\n";
const CLOSE: &str = "\n</byob-context>";

/// The note telling `state` (empty for none).
pub fn note(state: &str) -> String {
    let state = state.trim();
    if state.is_empty() { String::new() } else { format!("{OPEN}The chat as it is now (from byob, not the user):\n{state}{CLOSE}") }
}

/// `text` (a user's message as the model gets it) with `note` before it.
pub fn with_note(note: &str, text: &str) -> String {
    if note.is_empty() { text.to_owned() } else { format!("{note}\n\n{}", text.trim_start()) }
}

/// The note `text` starts with, if any.
pub fn note_in(text: &str) -> Option<&str> {
    if !text.starts_with(OPEN) {
        return None;
    }
    text.find(CLOSE).and_then(|end| text.get(..end + CLOSE.len()))
}

/// `text` without the note it starts with (what the user's message said).
pub fn without_note(text: &str) -> &str {
    note_in(text).map_or(text, |n| text.get(n.len()..).unwrap_or_default().trim_start())
}

/// The note the model last got in a chat: on its newest user message after `through` (a
/// compaction's end, 0: none) that has one, as sent (`sent`: model texts by entry). Empty
/// if none.
pub fn last_told(entries: &[Entry], through: u64, sent: &BTreeMap<u64, crate::attachments::Sent>) -> String {
    entries
        .iter()
        .rev()
        .take_while(|e| e.id > through)
        .filter(|e| e.role == EntryRole::User)
        .find_map(|e| sent.get(&e.id).and_then(|s| s.text.as_deref()).and_then(note_in))
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_go_before_the_text_and_are_found_again() {
        let n = note("Today is Monday, 2026-12-14.");
        assert!(n.starts_with(OPEN) && n.ends_with(CLOSE) && n.contains("Today is Monday"));
        let text = with_note(&n, "  hello");
        assert_eq!(text, format!("{n}\n\nhello"));
        assert_eq!(note_in(&text), Some(n.as_str()));
        assert_eq!(without_note(&text), "hello");
        assert_eq!(without_note("hi"), "hi");
        assert_eq!(note_in("hello"), None);
        assert_eq!(note_in("<byob-context>\nunclosed"), None);
        assert_eq!(note(" "), "");
        assert_eq!(with_note("", "hi"), "hi");
    }
}
