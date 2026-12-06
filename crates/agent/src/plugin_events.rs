//! Engine events for plugin backends about approvals and going back, so a plugin can follow
//! (and learn from) what the user lets through, turns down, rewrites and takes back. Each is
//! one call where it happens (`gate`, `answer`, `deny_pending`, `rewind`, `undo`); they go to
//! the backends that subscribed (`backend.events`, or `subscribe`) through [`Engine::emit`].
//!
//! - `approval_waiting {entry, step, tool, title}`: an approval card waits for a person.
//! - `approval_answered {entry, step, tool, answer, reason?}`: it was answered (`allow`,
//!   `always`, `always_everywhere`, `deny`; `replied` for a question card the user answered),
//!   or denied without one (`answer: "deny"` with
//!   `reason` `timeout`, nobody answered an unattended run's or companion wake's card in
//!   time, or `stopped`).
//! - `message_rewound {entry, old_text, new_text, removed_answer}`: the user went back to
//!   one of their messages and sent `new_text` instead; `removed_answer` is what the replies
//!   after it said (at most [`MAX_REMOVED_ANSWER_CHARS`] characters, the start kept).
//! - `undone {entry}`: a reply's file changes were undone.
//!
//! `run_started` and `run_finished` come from the routines, `feedback` and `companion_*`
//! from the companions.

use byob_protocol::{ApprovalAnswer, Entry, EntryRole};
use serde_json::json;

use crate::Engine;

/// Most characters of `message_rewound`'s `removed_answer`.
pub(crate) const MAX_REMOVED_ANSWER_CHARS: usize = 4000;

/// `approval_answered`'s `reason` for a card nobody answered in time.
pub(crate) const REASON_TIMEOUT: &str = "timeout";
/// `approval_answered`'s `reason` for a card whose turn was stopped.
pub(crate) const REASON_STOPPED: &str = "stopped";

/// `approval_answered`'s `answer` for a question card the user answered.
pub(crate) const ANSWER_REPLIED: &str = "replied";

/// An answer in the events' words.
pub(crate) fn answer_word(a: ApprovalAnswer) -> &'static str {
    match a {
        ApprovalAnswer::Allow => "allow",
        ApprovalAnswer::Always => "always",
        ApprovalAnswer::AlwaysEverywhere => "always_everywhere",
        ApprovalAnswer::Deny | ApprovalAnswer::Unknown => "deny",
    }
}

/// An approval card of reply `entry` in `chat` waits for a person.
pub(crate) fn approval_waiting(e: &mut Engine, chat: &str, entry: u64, step: u64, tool: &str, title: &str) {
    e.emit(chat, "approval_waiting", json!({"entry": entry, "step": step, "tool": tool, "title": title}));
}

/// An approval card of reply `entry` in `chat` was answered (`answer`, see [`answer_word`]),
/// or denied for `reason` ([`REASON_TIMEOUT`], [`REASON_STOPPED`]).
pub(crate) fn approval_answered(e: &mut Engine, chat: &str, entry: u64, step: u64, tool: &str, answer: &str, reason: Option<&str>) {
    let mut data = json!({"entry": entry, "step": step, "tool": tool, "answer": answer});
    if let (Some(r), Some(o)) = (reason, data.as_object_mut()) {
        o.insert("reason".into(), json!(r));
    }
    e.emit(chat, "approval_answered", data);
}

/// Why `deny_pending` denied a card, in the event's words: nobody answered (a routine run's
/// or a companion wake's timeout), else the turn stopped.
pub(crate) fn deny_reason(reason: &str) -> &'static str {
    if reason == crate::routines::NOBODY_ANSWERED || reason == crate::companions::wake::NOBODY_ANSWERED { REASON_TIMEOUT } else { REASON_STOPPED }
}

/// The user went back to their message `entry` in `chat` (`old_text`) and sends `new_text`
/// instead; `removed_answer` is what the replies after it said.
pub(crate) fn message_rewound(e: &mut Engine, chat: &str, entry: u64, old_text: &str, new_text: &str, removed_answer: &str) {
    let removed: String = removed_answer.chars().take(MAX_REMOVED_ANSWER_CHARS).collect();
    e.emit(chat, "message_rewound", json!({"entry": entry, "old_text": old_text, "new_text": new_text, "removed_answer": removed}));
}

/// What the replies after the user's message `entry` said (their text, in order), for
/// [`message_rewound`]; the user's later messages and what came after them aren't in it.
pub(crate) fn answer_after(entries: &[Entry], entry: u64) -> String {
    let after = entries.iter().skip_while(|x| x.id != entry).skip(1);
    let replies = after.take_while(|x| x.role != EntryRole::User).filter(|x| x.role == EntryRole::Assistant);
    let mut out = String::new();
    for text in replies.map(|x| x.content.trim()).filter(|t| !t.is_empty()) {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(text);
        if out.chars().count() >= MAX_REMOVED_ANSWER_CHARS {
            break;
        }
    }
    out.chars().take(MAX_REMOVED_ANSWER_CHARS).collect()
}

/// Reply `entry`'s file changes in `chat` were undone.
pub(crate) fn undone(e: &mut Engine, chat: &str, entry: u64) {
    e.emit(chat, "undone", json!({"entry": entry}));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, role: EntryRole, content: &str) -> Entry {
        Entry {
            id,
            role,
            content: content.into(),
            reasoning: String::new(),
            done: true,
            error: None,
            stats: None,
            steps: vec![],
            undoable: false,
            undone: false,
            attachments: vec![],
            actor: None,
            feedback: None,
        }
    }

    #[test]
    fn the_removed_answer_is_the_replies_up_to_the_next_message_and_capped() {
        let chat = [
            entry(1, EntryRole::User, "first"),
            entry(2, EntryRole::Assistant, "one"),
            entry(3, EntryRole::User, "plant beans"),
            entry(4, EntryRole::Assistant, "Planting beans."),
            entry(5, EntryRole::Assistant, " "),
            entry(6, EntryRole::Assistant, "Done."),
            entry(7, EntryRole::User, "later"),
            entry(8, EntryRole::Assistant, "not this"),
        ];
        assert_eq!(answer_after(&chat, 3), "Planting beans.\n\nDone.");
        assert_eq!(answer_after(&chat, 7), "not this");
        assert_eq!(answer_after(&chat, 99), "");
        let long = [entry(1, EntryRole::User, "q"), entry(2, EntryRole::Assistant, &"é".repeat(5000)), entry(3, EntryRole::Assistant, "more")];
        assert_eq!(answer_after(&long, 1).chars().count(), MAX_REMOVED_ANSWER_CHARS);
        assert_eq!(deny_reason(crate::routines::NOBODY_ANSWERED), REASON_TIMEOUT);
        assert_eq!(deny_reason(crate::companions::wake::NOBODY_ANSWERED), REASON_TIMEOUT);
        assert_eq!(deny_reason("stopped"), REASON_STOPPED);
        assert_eq!(answer_word(ApprovalAnswer::AlwaysEverywhere), "always_everywhere");
    }
}
