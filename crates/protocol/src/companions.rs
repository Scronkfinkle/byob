//! Companions on the wire (13.25+): named helpers that keep working toward goals the user
//! gives them while byob runs (see [`byob_types::companion`]).
//!
//! Caps (a client sends these messages only when the engine lists the cap):
//! - [`CAP_COMPANIONS`]: [`crate::ClientMsg::SaveCompanion`], `DeleteCompanion`,
//!   `SetCompanionAwake`, `WakeCompanion`, `ListCompanionActivity`; the engine sends
//!   [`crate::ServerMsg::Companions`] after the Welcome and on any change,
//!   [`crate::ServerMsg::CompanionActivity`] on request and
//!   [`crate::ServerMsg::CompanionEvent`] when a companion reports, waits for the user, fails,
//!   hands off or learns (the desktop turns those into notifications).
//! - [`CAP_COMPANION_FEEDBACK`]: [`crate::ClientMsg::Feedback`] (thumbs up or down on a
//!   companion's message).
//! - [`CAP_ROOMS`]: [`crate::ClientMsg::SaveRoom`], `DeleteRoom`.
//!
//! A companion's own messages carry [`crate::Entry::actor`]; its computer is the project whose
//! [`crate::WorkspaceSummary::companion`] names it. A watch's runs (routines owned by a
//! companion) still send [`crate::ServerMsg::RoutineEvent`], so older desktops keep
//! notifying; companion-aware clients prefer `CompanionEvent`.
//!
//! A posted update (a digest, a hand-off's result) is an assistant entry with an actor whose
//! text is [`update_text`]: a bold title, the body, and a link `byob:chat/<id>` to the chat
//! it came from ([`update_link`] reads it back).

use serde::{Deserialize, Serialize};

pub use byob_types::companion::{
    AgendaItem, AgendaStatus, Budget, CHECK_IN_FIELD, Companion, Goal, GoalStatus, Look, MAX_COMPANIONS, MAX_GOALS, MAX_ROOM_MEMBERS, MAX_ROOMS, Pace, Quiet,
    Room, Shape, id_ok, words,
};

use crate::ClientMsg;

/// Cap: the engine handles the companion messages (and the client offers them).
pub const CAP_COMPANIONS: &str = "companions";
/// Cap (13.26+): companions work on their own agenda between check-ins; the engine fills
/// [`CompanionView::agenda`] and [`CompanionView::work`] and takes
/// [`crate::ClientMsg::SetAgendaItem`].
pub const CAP_COMPANION_WORK: &str = "companion_work";
/// Cap (13.27+): the engine keeps what each companion posted for the user apart from its
/// activity (so a busy day doesn't push it out) and answers
/// [`crate::ClientMsg::ListCompanionFound`] with [`crate::ServerMsg::CompanionFound`].
pub const CAP_COMPANION_FOUND: &str = "companion_found";
/// Most items in one [`crate::ServerMsg::CompanionFound`].
pub const MAX_FOUND_ITEMS: usize = 30;
/// Cap (13.28+): the engine counts a companion's open questions as waiting for you
/// ([`CompanionState::questions`]) and takes [`crate::ClientMsg::DismissCompanionQuestion`].
pub const CAP_COMPANION_QUESTIONS: &str = "companion_questions";
/// How long a question it asked stays open (unanswered, not set aside), in ms.
pub const QUESTION_OPEN_MS: i64 = 3 * 24 * 3_600_000;
/// Cap: the engine takes [`crate::ClientMsg::Feedback`].
pub const CAP_COMPANION_FEEDBACK: &str = "companion_feedback";
/// Cap: the engine takes [`crate::ClientMsg::SaveRoom`] and [`crate::ClientMsg::DeleteRoom`].
pub const CAP_ROOMS: &str = "rooms";

/// Longest ask of a "Check in now" (characters).
pub const MAX_WAKE_TEXT_CHARS: usize = 4000;
/// Longest "why" with feedback (characters).
pub const MAX_FEEDBACK_CHARS: usize = 1000;
/// Longest feedback signal (`up`, `down`, `note`; open).
pub const MAX_SIGNAL_CHARS: usize = 32;
/// Most activity items in one [`crate::ServerMsg::CompanionActivity`].
pub const MAX_ACTIVITY_ITEMS: usize = 100;
/// The link scheme of a posted update's source chat.
pub const CHAT_LINK: &str = "byob:chat/";

/// One companion as clients see it: the companion and how it is doing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompanionView {
    #[serde(flatten)]
    pub companion: Companion,
    #[serde(default)]
    pub state: CompanionState,
    /// Its watches: the ids of the routines it owns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routines: Vec<String>,
    /// Its agenda: what it set itself to work on (open ones first, then the latest done).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agenda: Vec<AgendaItem>,
    /// How its own work goes (13.26+; `None` from older engines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkState>,
}

/// How a companion's own work goes: its pace, what it works on, and its budget today.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkState {
    /// The pace it keeps (its own, or the default for its endpoint).
    pub pace: Pace,
    /// Its model's endpoint costs nothing per request (this machine or the local network).
    #[serde(default)]
    pub free: bool,
    /// The agenda item it works on now, if it works on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    /// When it may next start work of its own (ms since the epoch), if it will.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<i64>,
    /// Runs and tokens of its own work in the last 24 hours.
    #[serde(default)]
    pub runs_today: u32,
    #[serde(default)]
    pub tokens_today: u64,
    /// The day's budget, on a paid endpoint (`None`: free, no budget).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<u64>,
    /// What it meant to tell you today but kept to itself after a second look.
    #[serde(default)]
    pub held_today: u32,
    /// Why it isn't working now, in a few words ("Resting", "Out of budget for today", …).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// How a companion is doing now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionState {
    #[serde(default)]
    pub status: CompanionStatus,
    /// The chat it works in now, if it works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// Approval cards of its own work waiting for the user.
    #[serde(default)]
    pub waiting: u32,
    /// Questions it asked the user (posted in its chat) that are still open: not answered in
    /// that chat, not set aside, and from the last [`QUESTION_OPEN_MS`] (13.28+). With any,
    /// its status is [`CompanionStatus::Waiting`] too.
    #[serde(default)]
    pub questions: u32,
    /// When it next wakes on its own (ms since the epoch), if it will.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_wake: Option<i64>,
    /// When it last worked (ms since the epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active: Option<i64>,
    /// Wakes in the last 24 hours (its budget's `wakes_per_day` caps them).
    #[serde(default)]
    pub wakes_today: u32,
    /// In its quiet hours: when they end (ms since the epoch). Clients hold its
    /// notifications until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_until: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompanionStatus {
    /// Awake, nothing going.
    #[default]
    Idle,
    /// A turn of it runs.
    Working,
    /// It waits for the user: an approval, or a question it asked (see
    /// [`CompanionState::questions`]).
    Waiting,
    /// Paused (no wakes).
    Asleep,
    /// In its quiet hours.
    Quiet,
    #[serde(other)]
    Other,
}

/// A room as clients see it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomView {
    #[serde(flatten)]
    pub room: Room,
    /// A reply runs in its chat.
    #[serde(default)]
    pub busy: bool,
}

/// One line of a companion's activity (newest first in a
/// [`crate::ServerMsg::CompanionActivity`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityItem {
    /// Ms since the epoch.
    pub at: i64,
    /// What happened: `woke`, `reported`, `quiet`, `failed`, `waiting`, `skipped`,
    /// `message`, `learned`, … (open: newer engines add kinds).
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// The chat it happened in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// How it ended (open), for wakes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The message it posted in `chat` (13.27+; a posted update's), for feedback on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<u64>,
    /// The thumb the user gave that message (`up`, `down`; 13.27+, what it found).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
}

/// What a [`crate::ServerMsg::CompanionEvent`] is about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompanionEventKind {
    /// It reported something (a digest).
    #[default]
    Reported,
    /// Its own work waits for the user to approve a call (`step` says which).
    Waiting,
    /// Its own work failed.
    Failed,
    /// It sent the user a message.
    Message,
    /// It handed a task to another companion.
    HandedOff,
    /// It learned from feedback.
    Learned,
    #[serde(other)]
    Other,
}

/// Whether `item` (of a [`crate::ServerMsg::CompanionFound`]) is a question the companion
/// asked the user lately ([`QUESTION_OPEN_MS`]) that the user hasn't answered in its chat
/// (the engine says `status: "answered"` once they wrote there after it) or set aside with
/// "Not now" (`status: "dismissed"`). Clients show it as needing the user, like an approval.
pub fn open_question(item: &ActivityItem, now_ms: i64) -> bool {
    item.kind == "question" && !matches!(item.status.as_deref(), Some("answered" | "dismissed")) && now_ms.saturating_sub(item.at) < QUESTION_OPEN_MS
}

/// A posted update's text: the title in bold, the body, and the chat it came from.
pub fn update_text(title: &str, body: &str, link: Option<&str>) -> String {
    let mut out = String::new();
    if !title.trim().is_empty() {
        out.push_str(&format!("**{}**", title.trim()));
    }
    if !body.trim().is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(body.trim());
    }
    if let Some(chat) = link.filter(|c| !c.is_empty()) {
        out.push_str(&format!("\n\n[Open the chat]({CHAT_LINK}{chat})"));
    }
    out
}

/// The chat a posted update links to ([`update_text`]), if any.
pub fn update_link(content: &str) -> Option<&str> {
    let at = content.rfind(&format!("]({CHAT_LINK}"))?;
    let rest = content.get(at + 2 + CHAT_LINK.len()..)?;
    let id = rest.strip_suffix(')').filter(|id| !id.is_empty() && !id.contains([')', ' ', '\n']))?;
    Some(id)
}

/// Size checks of the companion messages (the engine checks the rest).
pub(crate) fn check_sizes(msg: &ClientMsg) -> Result<(), String> {
    let id = |s: &str| if id_ok(s) { Ok(()) } else { Err(format!("{:?} isn't a {} id", s.chars().take(80).collect::<String>(), words::ONE)) };
    match msg {
        ClientMsg::SaveCompanion { companion } => companion.clone().validated().map(|_| ()),
        ClientMsg::DeleteCompanion { id: i, .. }
        | ClientMsg::SetCompanionAwake { id: i, .. }
        | ClientMsg::ListCompanionActivity { id: i, .. }
        | ClientMsg::ListCompanionFound { id: i }
        | ClientMsg::DismissCompanionQuestion { companion: i, .. } => id(i),
        ClientMsg::WakeCompanion { id: i, text } => {
            id(i)?;
            if text.chars().count() > MAX_WAKE_TEXT_CHARS { Err("what you ask is too long".into()) } else { Ok(()) }
        }
        ClientMsg::Feedback { chat, signal, text, .. } => {
            if chat.is_empty() || chat.chars().count() > crate::workspace::MAX_ID_CHARS {
                return Err("bad chat id".into());
            }
            if signal.is_empty() || signal.len() > MAX_SIGNAL_CHARS || !signal.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
                return Err("bad feedback".into());
            }
            if text.chars().count() > MAX_FEEDBACK_CHARS { Err("the feedback is too long".into()) } else { Ok(()) }
        }
        ClientMsg::SaveRoom { room } => {
            // Sizes only: whether its members exist is the engine's check.
            let members: Vec<&str> = room.members.iter().map(String::as_str).collect();
            room.clone().validated(&members).map(|_| ())
        }
        ClientMsg::DeleteRoom { id: i } => id(i),
        ClientMsg::SetAgendaItem { companion, item, .. } => {
            id(companion)?;
            if id_ok(item) { Ok(()) } else { Err("bad agenda item".into()) }
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ServerMsg;

    fn wren() -> Companion {
        Companion { id: "wren".into(), name: "Wren".into(), about: "Watches the club mail.".into(), ..Companion::default() }
    }

    #[test]
    fn companion_messages_round_trip_and_are_checked() {
        let room = Room { id: "garden".into(), name: "Garden".into(), members: vec!["wren".into()], ..Room::default() };
        let msgs = vec![
            ClientMsg::SaveCompanion { companion: wren() },
            ClientMsg::SaveCompanion { companion: Companion { id: String::new(), ..wren() } },
            ClientMsg::DeleteCompanion { id: "wren".into(), keep_chats: true, forget: false },
            ClientMsg::SetCompanionAwake { id: "wren".into(), awake: false },
            ClientMsg::WakeCompanion { id: "wren".into(), text: "Anything about the shed?".into() },
            ClientMsg::ListCompanionActivity { id: "wren".into(), before: Some(5) },
            ClientMsg::Feedback { chat: "c1".into(), entry: 4, signal: "down".into(), text: "skip the book sales".into() },
            ClientMsg::SaveRoom { room: room.clone() },
            ClientMsg::DeleteRoom { id: "garden".into() },
            ClientMsg::SetAgendaItem { companion: "wren".into(), item: "a1".into(), status: AgendaStatus::Dropped },
            ClientMsg::ListCompanionFound { id: "wren".into() },
            ClientMsg::DismissCompanionQuestion { companion: "wren".into(), at: 6 },
        ];
        for m in msgs {
            assert!(m.check_sizes().is_ok(), "{}", m.to_json());
            assert_eq!(ClientMsg::from_json(&m.to_json()).unwrap(), m);
        }
        // the least a client may say
        assert_eq!(
            ClientMsg::from_json(r#"{"type":"wake_companion","id":"wren"}"#).unwrap(),
            ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() }
        );
        let view = CompanionView {
            companion: Companion { home: Some("c1".into()), ..wren() },
            state: CompanionState {
                status: CompanionStatus::Waiting,
                chat: Some("c2".into()),
                waiting: 1,
                questions: 1,
                next_wake: Some(9),
                last_active: Some(3),
                wakes_today: 2,
                quiet_until: None,
            },
            routines: vec!["overnight-tests".into()],
            agenda: vec![AgendaItem {
                id: "a1".into(),
                title: "Compare shed quotes".into(),
                why: "Goal g1".into(),
                status: AgendaStatus::Doing,
                from: "goal".into(),
                last_run: "Stopped so your turn could go first.".into(),
                ..AgendaItem::default()
            }],
            work: Some(WorkState {
                pace: Pace::Always,
                free: true,
                doing: Some("Compare shed quotes".into()),
                next: None,
                runs_today: 3,
                tokens_today: 12_000,
                run_budget: None,
                token_budget: None,
                held_today: 1,
                note: String::new(),
            }),
        };
        let server = vec![
            ServerMsg::Companions { items: vec![view.clone()], rooms: vec![RoomView { room, busy: true }] },
            ServerMsg::CompanionActivity {
                companion: "wren".into(),
                items: vec![ActivityItem {
                    at: 5,
                    kind: "reported".into(),
                    title: "Club work day Sat".into(),
                    chat: Some("c2".into()),
                    ..ActivityItem::default()
                }],
            },
            ServerMsg::CompanionEvent {
                companion: "wren".into(),
                name: "Wren".into(),
                chat: Some("c2".into()),
                kind: CompanionEventKind::Waiting,
                title: "Wren is waiting for you".into(),
                body: "Send an email to the club".into(),
                step: Some(7),
            },
            ServerMsg::CompanionFound {
                companion: "wren".into(),
                items: vec![ActivityItem {
                    at: 6,
                    kind: "finding".into(),
                    title: "Two shed kits under budget".into(),
                    chat: Some("c1".into()),
                    entry: Some(12),
                    ..ActivityItem::default()
                }],
            },
        ];
        for m in server {
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(ServerMsg::from_json(&json).unwrap(), m, "{json}");
        }
        // the view is the companion's own fields plus its state, side by side
        let v = serde_json::to_value(&view).unwrap();
        assert_eq!((v["name"].as_str(), v["state"]["status"].as_str()), (Some("Wren"), Some("waiting")));
        assert!(v.get("companion").is_none());
        // a newer engine's event kind and status still read
        let e = ServerMsg::from_json(r#"{"type":"companion_event","companion":"w","kind":"sang","title":"t"}"#).unwrap();
        assert!(matches!(e, ServerMsg::CompanionEvent { kind: CompanionEventKind::Other, step: None, .. }));
        let v: CompanionView = serde_json::from_str(r#"{"name":"W","state":{"status":"dreaming"}}"#).unwrap();
        assert_eq!(v.state.status, CompanionStatus::Other);
    }

    #[test]
    fn oversize_payloads_are_refused() {
        for m in [
            ClientMsg::SaveCompanion { companion: Companion { about: "x".repeat(5000), ..wren() } },
            ClientMsg::SaveCompanion { companion: Companion { name: String::new(), ..wren() } },
            ClientMsg::DeleteCompanion { id: "../x".into(), keep_chats: false, forget: false },
            ClientMsg::WakeCompanion { id: "wren".into(), text: "x".repeat(MAX_WAKE_TEXT_CHARS + 1) },
            ClientMsg::ListCompanionActivity { id: "W R".into(), before: None },
            ClientMsg::Feedback { chat: "c".into(), entry: 1, signal: "up".into(), text: "x".repeat(MAX_FEEDBACK_CHARS + 1) },
            ClientMsg::Feedback { chat: "c".into(), entry: 1, signal: "UP!".into(), text: String::new() },
            ClientMsg::Feedback { chat: String::new(), entry: 1, signal: "up".into(), text: String::new() },
            ClientMsg::SaveRoom { room: Room { name: "R".into(), members: (0..10).map(|i| format!("c{i}")).collect(), ..Room::default() } },
            ClientMsg::DeleteRoom { id: String::new() },
            ClientMsg::SetAgendaItem { companion: "wren".into(), item: "../a1".into(), status: AgendaStatus::Done },
            ClientMsg::ListCompanionFound { id: "../wren".into() },
            ClientMsg::DismissCompanionQuestion { companion: "../wren".into(), at: 1 },
        ] {
            assert!(m.check_sizes().is_err(), "{m:?}");
        }
    }

    /// A client of 13.24 doesn't know these messages: it skips them.
    #[test]
    fn older_clients_skip_companion_messages() {
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum OldServerMsg {
            Routines {
                items: Vec<crate::RoutineView>,
            },
            #[serde(other)]
            Unknown,
        }
        let msg = ServerMsg::Companions { items: vec![CompanionView { companion: wren(), ..CompanionView::default() }], rooms: vec![] };
        assert_eq!(serde_json::from_str::<OldServerMsg>(&msg.to_json()).unwrap(), OldServerMsg::Unknown);
        let event = ServerMsg::CompanionEvent {
            companion: "wren".into(),
            name: "Wren".into(),
            chat: None,
            kind: CompanionEventKind::Reported,
            title: "t".into(),
            body: String::new(),
            step: None,
        };
        assert_eq!(serde_json::from_str::<OldServerMsg>(&event.to_json()).unwrap(), OldServerMsg::Unknown);
    }

    /// A 13.24 engine's Welcome doesn't list the caps: a client sends nothing of this.
    #[test]
    fn a_13_24_engine_leaves_the_caps_off() {
        let old: crate::Welcome = serde_json::from_str(r#"{"protocol":13,"minor":24,"caps":["views","plugin_channel","routines","phone","steer"]}"#).unwrap();
        let ours = crate::version::client_caps();
        for cap in [CAP_COMPANIONS, CAP_COMPANION_FEEDBACK, CAP_ROOMS, CAP_COMPANION_WORK, CAP_COMPANION_FOUND, CAP_COMPANION_QUESTIONS] {
            assert!(ours.iter().any(|c| c == cap), "{cap}");
            assert!(!crate::version::shared(&ours, &old.caps, cap), "{cap}");
            assert!(crate::version::shared(&ours, &crate::Welcome::current().caps, cap), "{cap}");
        }
    }

    #[test]
    fn updates_link_their_chat() {
        let t = update_text("Club work day Sat 9:00", "RSVP sent.", Some("c-123"));
        assert_eq!(t, "**Club work day Sat 9:00**\n\nRSVP sent.\n\n[Open the chat](byob:chat/c-123)");
        assert_eq!(update_link(&t), Some("c-123"));
        assert_eq!(update_link("**t**\n\nno link"), None);
        assert_eq!(update_text("", "body", None), "body");
    }

    /// Regression (merging the engine's "Not now" with the clients' rule): a question set
    /// aside (`status: "dismissed"`) was still open for the window and the tray.
    #[test]
    fn a_question_set_aside_or_answered_is_not_open() {
        let q = ActivityItem { at: 1_000, kind: "question".into(), title: "Which spot?".into(), ..Default::default() };
        assert!(open_question(&q, 2_000));
        for status in ["answered", "dismissed"] {
            assert!(!open_question(&ActivityItem { status: Some(status.into()), ..q.clone() }, 2_000), "{status}");
        }
        assert!(!open_question(&q, 1_000 + QUESTION_OPEN_MS), "too old");
        assert!(!open_question(&ActivityItem { kind: "finding".into(), ..q }, 2_000));
    }
}
