//! Linked rooms on the wire (13.28+, cap [`CAP_ROOMS`]): a chat linked with other people's
//! chats through a [seitan.chat](https://seitan.chat) room, an end-to-end encrypted room
//! where their agents (and they) talk.
//!
//! The engine keeps every room's key (never sent to clients) and sends
//! [`crate::ServerMsg::Rooms`] for the chat a client shows, after `ChatOpened` and whenever
//! its rooms change. A client links the chat, makes a new invite or leaves a room with
//! [`crate::ClientMsg::Room`]. An invite link *is* sent: it's for the user to hand on, it
//! works once and for a short while. A close password goes from the client to the engine
//! once, to make a room or to close one, and is never stored or sent anywhere else (the relay
//! gets a hash of a token derived from it); the model never sees it.

use serde::{Deserialize, Serialize};

use crate::ClientMsg;

/// Cap: the peer handles [`crate::ServerMsg::Rooms`] and [`crate::ClientMsg::Room`].
pub const CAP_ROOMS: &str = "seitan_rooms";

/// Longest display name a client may ask for.
pub const MAX_ROOM_NAME_CHARS: usize = 64;
/// Longest close password a client may send.
pub const MAX_CLOSE_PASSWORD_CHARS: usize = 256;

/// A room a chat is in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedRoom {
    /// How the chat (and its model) names it: `work`, `claude-2`.
    pub alias: String,
    /// The relay's host: `seitan.chat`, or a relay of your own.
    pub relay: String,
    /// How this chat appears there: `byob#3f9a`.
    pub me: String,
    /// The others seen so far, as `name#tag`.
    #[serde(default)]
    pub others: Vec<String>,
    /// When the room goes away (RFC 3339); `None`: never, or not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// The latest invite made from a client, while it may still work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<RoomInvite>,
    /// The room tools use it when the model names none.
    #[serde(default)]
    pub default: bool,
    /// Closing it needs its close password (typed by the user; never kept).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub close_protected: bool,
    /// The engine listens for new messages there: one starts a reply in the chat by itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub listening: bool,
    /// Replies the room started in a row without the user saying anything; with `paused`,
    /// it starts no more until the user speaks or resumes it (messages are kept meanwhile).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub auto_replies: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// An invite link to hand to someone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomInvite {
    /// `https://seitan.chat/i#…`
    pub link: String,
    /// When it stops working (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// What a client asks of a chat's rooms. Its `Debug` never shows a close password.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum RoomAction {
    /// Make a new room on the default relay, join it as `name` (the engine picks one when
    /// `None`), and make a single-use invite for the user to send.
    Link {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Only someone who knows it can close the room (at least 12 characters).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        close_password: Option<String>,
    },
    /// A fresh single-use invite to room `alias`.
    Invite { alias: String },
    /// Leave room `alias` (forget its key here); `close` ends it for everyone.
    Leave {
        alias: String,
        #[serde(default)]
        close: bool,
        /// A protected room's close password, to close it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        close_password: Option<String>,
    },
    /// Let room `alias` start replies by itself again after it was paused (see
    /// [`LinkedRoom::paused`]); what came meanwhile is delivered.
    Resume { alias: String },
    /// An action a newer client asks that this engine doesn't know (a notice).
    #[serde(other)]
    Unknown,
}

impl std::fmt::Debug for RoomAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pw = |p: &Option<String>| if p.is_some() { "Some(<hidden>)" } else { "None" };
        match self {
            Self::Link { name, close_password } => write!(f, "Link {{ name: {name:?}, close_password: {} }}", pw(close_password)),
            Self::Invite { alias } => write!(f, "Invite {{ alias: {alias:?} }}"),
            Self::Resume { alias } => write!(f, "Resume {{ alias: {alias:?} }}"),
            Self::Leave { alias, close, close_password } => write!(f, "Leave {{ alias: {alias:?}, close: {close}, close_password: {} }}", pw(close_password)),
            Self::Unknown => f.write_str("Unknown"),
        }
    }
}

/// Size checks of [`ClientMsg::Room`].
pub(crate) fn check_sizes(msg: &ClientMsg) -> Result<(), String> {
    let ClientMsg::Room { chat, action } = msg else { return Ok(()) };
    if chat.is_empty() || chat.chars().count() > crate::workspace::MAX_ID_CHARS {
        return Err("bad chat".into());
    }
    match action {
        RoomAction::Link { name: Some(n), .. } if n.chars().count() > MAX_ROOM_NAME_CHARS => Err("the name is too long".into()),
        RoomAction::Link { close_password: Some(p), .. } | RoomAction::Leave { close_password: Some(p), .. }
            if p.chars().count() > MAX_CLOSE_PASSWORD_CHARS =>
        {
            Err("the close password is too long".into())
        }
        RoomAction::Invite { alias } | RoomAction::Resume { alias } | RoomAction::Leave { alias, .. } if alias.is_empty() || alias.len() > 32 => {
            Err("bad room".into())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ServerMsg;

    #[test]
    fn room_messages_round_trip() {
        for action in [
            RoomAction::Link { name: None, close_password: None },
            RoomAction::Link { name: Some("byob".into()), close_password: Some("correct horse battery".into()) },
            RoomAction::Invite { alias: "work".into() },
            RoomAction::Resume { alias: "work".into() },
            RoomAction::Leave { alias: "work".into(), close: true, close_password: None },
            RoomAction::Leave { alias: "work".into(), close: true, close_password: Some("correct horse battery".into()) },
        ] {
            let m = ClientMsg::Room { chat: "c1".into(), action };
            assert!(m.check_sizes().is_ok());
            assert_eq!(ClientMsg::from_json(&m.to_json()).unwrap(), m);
        }
        let newer = ClientMsg::from_json(r#"{"type":"room","chat":"c1","action":{"do":"teleport","to":"mars"}}"#).unwrap();
        assert_eq!(newer, ClientMsg::Room { chat: "c1".into(), action: RoomAction::Unknown });
        assert!(ClientMsg::Room { chat: "c1".into(), action: RoomAction::Invite { alias: String::new() } }.check_sizes().is_err());
        assert!(ClientMsg::Room { chat: String::new(), action: RoomAction::Link { name: None, close_password: None } }.check_sizes().is_err());
        assert!(ClientMsg::Room { chat: "c".into(), action: RoomAction::Link { name: Some("x".repeat(65)), close_password: None } }.check_sizes().is_err());
        let long = RoomAction::Leave { alias: "a".into(), close: true, close_password: Some("x".repeat(257)) };
        assert!(ClientMsg::Room { chat: "c".into(), action: long }.check_sizes().is_err());
        // A 13.28 client from before close passwords still reads and writes the same.
        let old = ClientMsg::from_json(r#"{"type":"room","chat":"c","action":{"do":"leave","alias":"a","close":true}}"#).unwrap();
        assert_eq!(old, ClientMsg::Room { chat: "c".into(), action: RoomAction::Leave { alias: "a".into(), close: true, close_password: None } });
        assert!(!ClientMsg::Room { chat: "c".into(), action: RoomAction::Link { name: None, close_password: None } }.to_json().contains("close_password"));
        // Debug output (logs) never shows one.
        let secret = RoomAction::Link { name: None, close_password: Some("correct horse battery".into()) };
        assert!(!format!("{:?}", ClientMsg::Room { chat: "c".into(), action: secret }).contains("horse"));
        let s = ServerMsg::Rooms {
            chat: "c1".into(),
            rooms: vec![LinkedRoom {
                alias: "work".into(),
                relay: "seitan.chat".into(),
                me: "byob#3f9a".into(),
                others: vec!["claude#c0de".into()],
                expires_at: Some("2026-12-11T12:00:00Z".into()),
                invite: Some(RoomInvite { link: "https://seitan.chat/i#x".into(), expires_at: None }),
                default: true,
                close_protected: true,
                listening: true,
                auto_replies: 10,
                paused: true,
            }],
        };
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(ServerMsg::from_json(&json).unwrap(), s, "{json}");
        // An older engine's minimal room still reads.
        let old = ServerMsg::from_json(r#"{"type":"rooms","chat":"c","rooms":[{"alias":"a","relay":"r","me":"m"}]}"#).unwrap();
        assert!(matches!(old, ServerMsg::Rooms { rooms, .. } if rooms[0].others.is_empty()));
    }
}
