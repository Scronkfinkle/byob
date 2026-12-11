//! A chat's seitan.chat rooms in the UI: "Link with someone…" in the chat's menu (a new
//! room and an invite to send), a "Linked" label in the header while the chat is in a room
//! (who's there, the invite, a new invite, leave or close), and the dialog that hands over
//! the invite. The engine keeps the rooms and their keys ([`byob_protocol::rooms`]); this is
//! what a client shows and the messages its buttons send.
//!
//! A close password (optional, when linking; asked by Close for a protected room) is typed in
//! a masked field, sent once and cleared from here; the engine doesn't keep it either.

use byob_protocol::{ClientMsg, LinkedRoom, RoomAction, ServerMsg};
use egui::{Rect, RichText};

use crate::icons;
use crate::theme::Tokens;

/// How the engine starts a delivery of room messages to the chat (its `ROOM_MARK`): such a
/// message is the room's, not the user's.
pub const ROOM_MARK: &str = "📨 New in seitan room";

/// `content` is room messages the engine delivered to the chat.
pub fn from_room(content: &str) -> bool {
    content.starts_with(ROOM_MARK)
}

/// The bundled plugin whose tools talk in rooms (linking a chat is no use while it's off).
pub const PLUGIN: &str = "seitan";

/// What the client knows of the rooms of the chat in view.
#[derive(Default)]
pub struct RoomsUi {
    /// The chat they're of, and its rooms (the engine's last word).
    pub chat: Option<String>,
    pub rooms: Vec<LinkedRoom>,
    /// "Link with someone…" was picked in this chat: the dialog opens when its invite comes.
    pub linking: Option<String>,
    /// The invite dialog is open.
    pub dialog: bool,
    /// The room "Close for everyone" asks about.
    pub closing: Option<String>,
    /// "Link with someone…" is being set up for this chat (the close password step).
    pub setup: Option<String>,
    /// The close password being typed (masked; cleared once sent or cancelled).
    pub password: String,
    /// Why the typed close password won't do.
    pub password_error: Option<String>,
}

/// Shortest close password (characters), as the relay's clients require; the engine checks
/// it again after Unicode normalization.
pub const MIN_CLOSE_PASSWORD: usize = 12;

impl RoomsUi {
    /// Take in a server message; `true` if it was the rooms'.
    pub fn apply(&mut self, msg: &ServerMsg) -> bool {
        match msg {
            ServerMsg::Rooms { chat, rooms } => {
                if self.linking.as_deref() == Some(chat.as_str()) && rooms.iter().any(|r| r.default && r.invite.is_some()) {
                    self.linking = None;
                    self.dialog = true;
                }
                self.chat = Some(chat.clone());
                self.rooms.clone_from(rooms);
                true
            }
            // Another chat: its rooms come after it opens.
            ServerMsg::ChatOpened { chat, .. } => {
                if chat.as_ref().map(|c| &c.id) != self.chat.as_ref() {
                    self.chat = None;
                    self.rooms.clear();
                    self.dialog = false;
                    self.forget_password();
                }
                false
            }
            // Linking didn't work: the notice says why; don't open a dialog later.
            ServerMsg::Notice { level: byob_protocol::NoticeLevel::Error, .. } => {
                self.linking = None;
                false
            }
            _ => false,
        }
    }

    /// `chat`'s rooms, if they're what the client knows.
    pub fn of(&self, chat: &str) -> &[LinkedRoom] {
        if self.chat.as_deref() == Some(chat) { &self.rooms } else { &[] }
    }

    /// The room the dialog is about: the default one.
    fn newest(&self) -> Option<&LinkedRoom> {
        self.rooms.iter().find(|r| r.default).or(self.rooms.last())
    }

    /// Link `chat`: a new room on the engine's relay, with an invite, protected by the close
    /// password typed (if any). `None` while that password is too short (it says why).
    pub fn link(&mut self, chat: &str) -> Option<ClientMsg> {
        let pw = self.take_password()?;
        self.setup = None;
        self.linking = Some(chat.to_owned());
        Some(ClientMsg::Room { chat: chat.to_owned(), action: RoomAction::Link { name: None, close_password: pw } })
    }

    /// The typed password, cleared from here: `Some(None)` for none, `None` (kept, with an
    /// error) when it's too short.
    fn take_password(&mut self) -> Option<Option<String>> {
        if self.password.is_empty() {
            return Some(None);
        }
        let n = self.password.chars().count();
        if n < MIN_CLOSE_PASSWORD {
            self.password_error = Some(format!("At least {MIN_CLOSE_PASSWORD} characters ({n} so far): a few random words will do."));
            return None;
        }
        self.password_error = None;
        Some(Some(std::mem::take(&mut self.password)))
    }

    /// Close room `alias` of `chat` for everyone, with the password typed (protected rooms).
    pub fn close(&mut self, chat: &str, alias: String) -> ClientMsg {
        let pw = std::mem::take(&mut self.password);
        self.forget_password();
        ClientMsg::Room { chat: chat.to_owned(), action: RoomAction::Leave { alias, close: true, close_password: (!pw.is_empty()).then_some(pw) } }
    }

    /// Drop a password being typed (cancel, another chat) and the dialogs asking for one.
    pub fn forget_password(&mut self) {
        self.password.clear();
        self.password_error = None;
        self.closing = None;
        self.setup = None;
    }
}

/// "14:05" from an RFC 3339 time, in local time; empty when it can't be read.
fn clock(at: Option<&str>) -> String {
    at.and_then(|a| chrono::DateTime::parse_from_rfc3339(a).ok()).map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string()).unwrap_or_default()
}

/// One line about who is in `r`.
fn who(r: &LinkedRoom) -> String {
    if r.others.is_empty() { "Nobody else has said anything yet".to_owned() } else { format!("With {}", r.others.join(", ")) }
}

/// What the header label says, and its tooltip.
pub fn label(rooms: &[LinkedRoom]) -> (String, String) {
    let others: usize = rooms.iter().map(|r| r.others.len()).sum();
    // Quiet: the chat isn't busy while it listens; a paused room says so.
    let state = if rooms.iter().any(|r| r.paused) {
        " · Paused"
    } else if rooms.iter().any(|r| r.listening) {
        " · Listening"
    } else {
        ""
    };
    let text = if others == 0 { format!("Linked{state}") } else { format!("Linked · {others}{state}") };
    let tip = rooms
        .iter()
        .map(|r| format!("seitan.chat room {} ({}): you appear as {}. {}. {}", r.alias, r.relay, r.me, who(r), listening(r)))
        .collect::<Vec<_>>()
        .join("\n");
    (text, tip)
}

/// What the room does with new messages, in words.
pub fn listening(r: &LinkedRoom) -> String {
    if r.paused {
        format!("Paused: {} replies in a row without you. New messages are kept for when you write or resume.", r.auto_replies)
    } else if r.listening {
        "Listening: a new message starts a reply here by itself.".to_owned()
    } else {
        "Not listening (reconnecting).".to_owned()
    }
}

/// What the room panel's buttons asked for.
pub enum Asked {
    Copy(String),
    Invite(String),
    Leave(String),
    Close(String),
    Resume(String),
}

/// The panel under the header label: each room, who's there, its invite and its actions.
pub fn panel(ui: &mut egui::Ui, t: &Tokens, rooms: &[LinkedRoom]) -> Option<Asked> {
    let mut asked = None;
    ui.set_width(320.0);
    for (i, r) in rooms.iter().enumerate() {
        if i > 0 {
            crate::menu::separator(ui, t);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(&r.alias).strong().color(t.text_strong));
            ui.label(RichText::new(format!("on {}", r.relay)).small().color(t.text_faint));
        });
        ui.label(RichText::new(format!("You appear as {}", r.me)).small().color(t.text_dim));
        ui.add(egui::Label::new(RichText::new(who(r)).small().color(t.text_dim)).wrap());
        let until = clock(r.expires_at.as_deref());
        if !until.is_empty() {
            ui.label(RichText::new(format!("The room closes by itself at {until}")).small().color(t.text_faint));
        }
        ui.add(egui::Label::new(RichText::new(listening(r)).small().color(if r.paused { t.warning } else { t.text_faint })).wrap());
        if r.paused && ui.button("Resume").on_hover_text("Let the room start replies by itself again").clicked() {
            asked = Some(Asked::Resume(r.alias.clone()));
        }
        if r.close_protected {
            ui.horizontal(|ui| {
                let size = t.text_size(12.0);
                let (icon, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
                icons::shield(ui.painter(), icon, t.text_faint);
                ui.label(RichText::new("Close password set: closing it asks for it").small().color(t.text_faint));
            });
        }
        if let Some(inv) = &r.invite {
            ui.add_space(4.0);
            let mut link = inv.link.clone();
            ui.add(egui::TextEdit::singleline(&mut link).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY));
            let expires = clock(inv.expires_at.as_deref());
            let note = if expires.is_empty() { "Works once".to_owned() } else { format!("Works once, until {expires}") };
            ui.label(RichText::new(note).small().color(t.text_faint));
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if let Some(inv) = &r.invite
                && ui.button("Copy invite").clicked()
            {
                asked = Some(Asked::Copy(inv.link.clone()));
            }
            if ui.button("New invite").on_hover_text("A fresh link that works once, for 15 minutes").clicked() {
                asked = Some(Asked::Invite(r.alias.clone()));
            }
            if ui.button("Leave").on_hover_text("This chat forgets the room; the others carry on").clicked() {
                asked = Some(Asked::Leave(r.alias.clone()));
            }
            let close_tip = if r.close_protected { "End the room for everyone (asks for its close password)" } else { "End the room for everyone" };
            if ui.add(egui::Button::new(RichText::new("Close").color(t.danger))).on_hover_text(close_tip).clicked() {
                asked = Some(Asked::Close(r.alias.clone()));
            }
        });
        ui.add_space(4.0);
    }
    crate::menu::separator(ui, t);
    ui.add(
        egui::Label::new(
            RichText::new(
                "End-to-end encrypted: the relay sees when and how much is said, not what or by whom. The model asks you before acting on anything said there.",
            )
            .small()
            .color(t.text_faint),
        )
        .wrap(),
    );
    asked
}

impl crate::ByobApp {
    /// The seitan plugin is on for the chat in view and the engine links chats.
    pub(crate) fn can_link(&self) -> bool {
        self.engine_has(byob_protocol::CAP_ROOMS)
            && self.plugins.extensions().is_some_and(|e| e.plugins.iter().any(|p| p.id == PLUGIN && p.enabled && p.superseded_by.is_none()))
    }

    /// The header's "Linked" label, while the chat in view is in a room; a click shows the
    /// rooms. Returns where it was drawn.
    pub(crate) fn rooms_label(&mut self, ui: &mut egui::Ui, t: &Tokens) -> Rect {
        let Some(chat) = self.sidebar.current().map(|c| c.id.clone()) else { return Rect::NOTHING };
        let rooms = self.rooms.of(&chat).to_vec();
        if rooms.is_empty() {
            return Rect::NOTHING;
        }
        let (text, tip) = label(&rooms);
        ui.add_space(6.0);
        let resp = ui
            .scope(|ui| {
                let size = t.text_size(13.0);
                let galley = ui.painter().layout_no_wrap(text, egui::TextStyle::Small.resolve(ui.style()), t.accent);
                let w = 8.0 + size + 4.0 + galley.size().x + 8.0;
                let h = galley.size().y.max(size) + 6.0;
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
                let fill = if resp.hovered() { t.accent.gamma_multiply(0.22) } else { t.accent.gamma_multiply(0.14) };
                ui.painter().rect_filled(rect, t.round(10.0), fill);
                let icon = Rect::from_min_size(egui::pos2(rect.left() + 8.0, rect.center().y - size / 2.0), egui::vec2(size, size));
                icons::users(ui.painter(), icon, t.accent);
                ui.painter().galley(egui::pos2(icon.right() + 4.0, rect.center().y - galley.size().y / 2.0), galley, t.accent);
                resp
            })
            .inner
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let rect = resp.rect;
        let resp = crate::tip::note(resp, t, "Linked", &tip);
        let mut asked = None;
        crate::menu::below_left(&resp, t, 330.0).show(|ui| {
            asked = panel(ui, t, &rooms);
            if asked.is_some() {
                ui.close();
            }
        });
        match asked {
            Some(Asked::Copy(link)) => ui.ctx().copy_text(link),
            Some(Asked::Invite(alias)) => self.conn.send(ClientMsg::Room { chat, action: RoomAction::Invite { alias } }),
            Some(Asked::Leave(alias)) => self.conn.send(ClientMsg::Room { chat, action: RoomAction::Leave { alias, close: false, close_password: None } }),
            Some(Asked::Close(alias)) => self.rooms.closing = Some(alias),
            Some(Asked::Resume(alias)) => self.conn.send(ClientMsg::Room { chat, action: RoomAction::Resume { alias } }),
            None => {}
        }
        rect
    }

    /// "Link with someone…" (an optional close password), the invite dialog after it, and
    /// "Close for everyone?" (with the close password, for a protected room).
    pub(crate) fn rooms_dialogs(&mut self, ctx: &egui::Context) {
        let t = self.tokens;
        let Some(chat) = self.sidebar.current().map(|c| c.id.clone()) else { return };
        if self.rooms.setup.as_deref() == Some(chat.as_str()) {
            self.link_setup(ctx, &chat);
        }
        if let Some(alias) = self.rooms.closing.clone() {
            let protected = self.rooms.of(&chat).iter().any(|r| r.alias == alias && r.close_protected);
            if protected {
                self.close_protected(ctx, &chat, alias);
            } else {
                let body = format!("Room {alias} ends for everyone in it, and its messages are gone. To only leave it, pick Leave instead.");
                match (crate::menu::Confirm { title: "Close the room for everyone?", body: &body, action: "Close room", check: None }).show(
                    ctx,
                    &t,
                    egui::Id::unique("close-room"),
                ) {
                    crate::menu::Choice::Confirm => {
                        let msg = self.rooms.close(&chat, alias);
                        self.conn.send(msg);
                    }
                    crate::menu::Choice::Cancel => self.rooms.forget_password(),
                    crate::menu::Choice::Waiting => {}
                }
            }
        }
        if !self.rooms.dialog {
            return;
        }
        let Some(room) = self.rooms.newest().filter(|_| self.rooms.chat.as_deref() == Some(chat.as_str())).cloned() else {
            self.rooms.dialog = false;
            return;
        };
        let Some(invite) = room.invite.clone() else { return };
        let mut close = false;
        let resp = egui::Modal::new(egui::Id::unique("room-invite")).frame(crate::menu::frame(&t).inner_margin(18)).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("Link this chat with someone").strong().size(t.text_size(16.0)).color(t.text_strong));
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Send this invite to the person you want to link with. They paste it into byob (or give it to Claude Code, Codex or another agent, \
                         or open it in a browser), and the two chats share a seitan.chat room. Then ask the model here to talk with them.",
                    )
                    .color(t.text_dim),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            let mut link = invite.link.clone();
            ui.add(egui::TextEdit::singleline(&mut link).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY));
            let until = clock(invite.expires_at.as_deref());
            let note =
                if until.is_empty() { "It works once.".to_owned() } else { format!("It works once, until {until}. The Linked label up top makes a new one.") };
            ui.label(RichText::new(note).small().color(t.text_faint));
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let copy = egui::Button::new(RichText::new("Copy invite").color(t.on_accent))
                    .fill(t.accent)
                    .corner_radius(t.round(8.0))
                    .min_size(egui::vec2(96.0, 30.0));
                if ui.add(copy).clicked() {
                    ui.ctx().copy_text(invite.link.clone());
                    close = true;
                }
                if ui.button("Done").clicked() {
                    close = true;
                }
            });
        });
        if close || resp.should_close() {
            self.rooms.dialog = false;
        }
    }
}

/// A masked field for a close password, with `error` under it.
fn password_field(ui: &mut egui::Ui, t: &Tokens, password: &mut String, error: Option<&str>) -> egui::Response {
    let field = ui.add(egui::TextEdit::singleline(password).password(true).hint_text("Close password").desired_width(f32::INFINITY));
    if let Some(e) = error {
        ui.label(RichText::new(e).small().color(t.danger));
    }
    field
}

impl crate::ByobApp {
    /// "Link with someone…": what it does, and an optional close password.
    fn link_setup(&mut self, ctx: &egui::Context, chat: &str) {
        let t = self.tokens;
        let (mut go, mut cancel) = (false, false);
        let resp = egui::Modal::new(egui::Id::unique("room-setup")).frame(crate::menu::frame(&t).inner_margin(18)).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("Link this chat with someone").strong().size(t.text_size(16.0)).color(t.text_strong));
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "byob makes an end-to-end encrypted seitan.chat room for this chat and an invite for you to send. Anyone in the room can close it, \
                         unless you set a close password (optional, at least 12 characters): then only someone who knows it can. byob doesn't keep it, \
                         and the model never sees it.",
                    )
                    .color(t.text_dim),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            let field = password_field(ui, &t, &mut self.rooms.password, self.rooms.password_error.as_deref());
            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let make = egui::Button::new(RichText::new("Make room").color(t.on_accent))
                    .fill(t.accent)
                    .corner_radius(t.round(8.0))
                    .min_size(egui::vec2(96.0, 30.0));
                if ui.add(make).clicked() {
                    go = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if go {
            if let Some(msg) = self.rooms.link(chat) {
                self.conn.send(msg);
            }
        } else if cancel || resp.should_close() {
            self.rooms.forget_password();
        }
    }

    /// Closing a protected room: its close password, typed here (masked).
    fn close_protected(&mut self, ctx: &egui::Context, chat: &str, alias: String) {
        let t = self.tokens;
        let (mut go, mut cancel) = (false, false);
        let resp = egui::Modal::new(egui::Id::unique("close-room-password")).frame(crate::menu::frame(&t).inner_margin(18)).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(RichText::new("Close the room for everyone?").strong().size(t.text_size(16.0)).color(t.text_strong));
            ui.add_space(6.0);
            let body = format!(
                "Room {alias} has a close password. With it, the room ends for everyone in it and its messages are gone. To only leave it, pick Leave instead."
            );
            ui.add(egui::Label::new(RichText::new(body).color(t.text_dim)).wrap());
            ui.add_space(10.0);
            let field = password_field(ui, &t, &mut self.rooms.password, None);
            field.request_focus();
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) && !self.rooms.password.is_empty() {
                go = true;
            }
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let close = egui::Button::new(RichText::new("Close room").color(t.on_accent))
                    .fill(t.danger)
                    .corner_radius(t.round(8.0))
                    .min_size(egui::vec2(96.0, 30.0));
                if ui.add_enabled(!self.rooms.password.is_empty(), close).clicked() {
                    go = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if go {
            let msg = self.rooms.close(chat, alias);
            self.conn.send(msg);
        } else if cancel || resp.should_close() {
            self.rooms.forget_password();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use byob_protocol::RoomInvite;

    fn room(alias: &str, default: bool, invite: bool) -> LinkedRoom {
        LinkedRoom {
            alias: alias.into(),
            relay: "seitan.chat".into(),
            me: "byob#3f9a".into(),
            default,
            invite: invite.then(|| RoomInvite { link: "https://seitan.chat/i#x".into(), expires_at: None }),
            ..Default::default()
        }
    }

    #[test]
    fn the_invite_dialog_opens_when_the_link_comes() {
        let mut r = RoomsUi::default();
        assert!(matches!(r.link("c1"), Some(ClientMsg::Room { action: RoomAction::Link { close_password: None, .. }, .. })));
        // The room comes first, then its invite.
        r.apply(&ServerMsg::Rooms { chat: "c1".into(), rooms: vec![room("room", true, false)] });
        assert!(!r.dialog);
        r.apply(&ServerMsg::Rooms { chat: "c1".into(), rooms: vec![room("room", true, true)] });
        assert!(r.dialog && r.linking.is_none());
        assert_eq!(r.of("c1").len(), 1);
        assert!(r.of("c2").is_empty());
        // A new invite from the label doesn't open the dialog again.
        r.dialog = false;
        r.apply(&ServerMsg::Rooms { chat: "c1".into(), rooms: vec![room("room", true, true)] });
        assert!(!r.dialog);
    }

    #[test]
    fn close_passwords_are_sent_once_and_forgotten() {
        let mut r = RoomsUi { setup: Some("c1".into()), password: "short".into(), ..Default::default() };
        assert!(r.link("c1").is_none(), "too short");
        assert!(r.password_error.as_deref().is_some_and(|e| e.contains("At least 12")));
        assert_eq!(r.password, "short", "kept to fix");
        r.password = "fennel lantern quartz".into();
        let Some(ClientMsg::Room { action: RoomAction::Link { close_password, .. }, .. }) = r.link("c1") else { panic!() };
        assert_eq!(close_password.as_deref(), Some("fennel lantern quartz"));
        assert!(r.password.is_empty() && r.setup.is_none() && r.password_error.is_none());
        // Closing: sent with the room, then gone; cancelling forgets what was typed.
        r.closing = Some("room".into());
        r.password = "fennel lantern quartz".into();
        let ClientMsg::Room { action: RoomAction::Leave { close: true, close_password, .. }, .. } = r.close("c1", "room".into()) else { panic!() };
        assert_eq!(close_password.as_deref(), Some("fennel lantern quartz"));
        assert!(r.password.is_empty() && r.closing.is_none());
        r.password = "typed".into();
        r.forget_password();
        assert!(r.password.is_empty());
    }

    #[test]
    fn labels_say_who_is_there() {
        let mut a = room("room", true, false);
        assert_eq!(label(std::slice::from_ref(&a)).0, "Linked");
        a.listening = true;
        assert_eq!(label(std::slice::from_ref(&a)).0, "Linked · Listening");
        a.paused = true;
        a.auto_replies = 10;
        assert_eq!(label(std::slice::from_ref(&a)).0, "Linked · Paused");
        assert!(listening(&a).contains("10 replies in a row without you"));
        a.paused = false;
        a.others = vec!["alice#c0de".into(), "claude#1234".into()];
        let (text, tip) = label(&[a]);
        assert_eq!(text, "Linked · 2 · Listening");
        assert!(tip.contains("you appear as byob#3f9a") && tip.contains("With alice#c0de, claude#1234"), "{tip}");
    }
}
