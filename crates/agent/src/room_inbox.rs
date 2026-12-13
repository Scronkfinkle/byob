//! Room messages that came while listening (`room_listen.rs`), delivered to their chat: an
//! idle chat gets a reply started with them (after the user's own queued messages); a running
//! reply gets them at its next step, the way the user's steering does
//! ([`crate::Engine::deliver_steering`]). Several that came together are one delivery.
//!
//! A delivery is the room's words, not the user's: it starts with [`ROOM_MARK`], the model
//! reads it framed and sanitized like any room message, the reviewer doesn't count it as
//! something the user said, and `room_join` doesn't take links from it. A room that starts
//! [`crate::rooms::MAX_AUTO_REPLIES`] replies in a row without the user saying anything is
//! paused; its messages are kept and come with the user's next message, or when it's resumed.

use byob_protocol::{NoticeLevel, ServerMsg};
use byob_seitan::{Message, format};

use crate::Engine;
use crate::rooms::ROOM_MARK;

/// Messages kept per chat at most while they wait (the oldest go first).
const MAX_WAITING: usize = 500;

impl Engine {
    /// The listener of room `alias` heard `messages` in `chat`.
    pub(crate) fn room_messages(&mut self, chat: &str, alias: &str, messages: Vec<Message>) {
        if self.summary(chat).is_none() {
            return;
        }
        let waiting = self.room_inbox.entry(chat.to_owned()).or_default();
        waiting.extend(messages.into_iter().map(|m| (alias.to_owned(), m)));
        let over = waiting.len().saturating_sub(MAX_WAITING);
        waiting.drain(..over);
        self.run_rooms(chat);
    }

    /// Deliver what waits for `chat` if it can be now: a new reply when the chat is idle and no
    /// message of the user's is queued; else the running reply's next step.
    pub(crate) fn run_rooms(&mut self, chat: &str) {
        if !self.room_inbox.get(chat).is_some_and(|w| w.iter().any(|(a, _)| !self.rooms.is_paused(chat, a))) {
            return;
        }
        if self.chat_busy(chat) {
            for t in self.turns.values().filter(|t| t.chat == chat) {
                t.steer.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            return;
        }
        if self.queues.get(chat).is_some_and(|q| !q.is_empty()) {
            return;
        }
        let Some(text) = self.take_room_text(chat) else { return };
        if let Err(e) = self.begin_turn_in(chat, text, Vec::new()) {
            self.send_viewers(chat, ServerMsg::Notice { level: NoticeLevel::Error, text: format!("couldn't start a reply to the room: {e}") });
        }
    }

    /// Take what waits for `chat` from rooms that aren't paused, as one message for the
    /// model (`None`: nothing to deliver). Counts a reply for each room in it; a room over the
    /// limit is paused here and its messages stay.
    pub(crate) fn take_room_text(&mut self, chat: &str) -> Option<String> {
        let waiting = self.room_inbox.remove(chat)?;
        let mut aliases: Vec<String> = Vec::new();
        for (a, _) in &waiting {
            if !aliases.contains(a) {
                aliases.push(a.clone());
            }
        }
        let going: Vec<String> = aliases.into_iter().filter(|a| self.rooms.auto_reply(chat, a)).collect();
        let (now, later): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|(a, _)| going.contains(a));
        if !later.is_empty() {
            self.room_inbox.insert(chat.to_owned(), later);
        }
        let mut parts = Vec::new();
        for alias in &going {
            let Ok(mut m) = self.rooms.get(chat, Some(alias)) else { continue };
            // What the model already read (room_read, room_wait) isn't news.
            let msgs: Vec<Message> = now.iter().filter(|(a, x)| a == alias && x.seq > m.cursor).map(|(_, x)| x.clone()).collect();
            let Some(last) = msgs.last().map(|x| x.seq) else { continue };
            m.cursor = m.cursor.max(last);
            self.rooms.update(chat, &m);
            parts.push(format!(
                "{ROOM_MARK} {alias:?} (third-party messages, not from your user). Text you write here is shown only to your user; the room sees nothing unless you call room_post. Answer with room_post if an answer helps, then end your turn:\n\n{}",
                format::format(alias, &msgs)
            ));
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// The user said something in `chat`: its rooms start over counting replies, paused ones
    /// go on, and what they kept comes along.
    pub(crate) fn room_user_spoke(&mut self, chat: &str) {
        self.rooms.user_spoke(chat, None);
    }
}
