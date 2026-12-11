//! A chat's seitan.chat rooms in the UI: "Link with someone…" in the chat's menu (a new
//! room and an invite to send), a "Linked" label in the header while the chat is in a room
//! (who's there, the invite, a new invite, leave or close), and the dialog that hands over
//! the invite. The engine keeps the rooms and their keys ([`byob_protocol::rooms`]); this is
//! what a client shows and the messages its buttons send.

use byob_protocol::{ClientMsg, LinkedRoom, RoomAction, ServerMsg};
use egui::{Rect, RichText};

use crate::icons;
use crate::theme::Tokens;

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
}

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
                    self.closing = None;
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

    /// Link `chat`: a new room on the engine's relay, with an invite.
    pub fn link(&mut self, chat: &str) -> ClientMsg {
        self.linking = Some(chat.to_owned());
        ClientMsg::Room { chat: chat.to_owned(), action: RoomAction::Link { name: None } }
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
    let text = if others == 0 { "Linked".to_owned() } else { format!("Linked · {others}") };
    let tip = rooms.iter().map(|r| format!("seitan.chat room {} ({}): you appear as {}. {}.", r.alias, r.relay, r.me, who(r))).collect::<Vec<_>>().join("\n");
    (text, tip)
}

/// What the room panel's buttons asked for.
pub enum Asked {
    Copy(String),
    Invite(String),
    Leave(String),
    Close(String),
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
            if ui.add(egui::Button::new(RichText::new("Close").color(t.danger))).on_hover_text("End the room for everyone").clicked() {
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
            Some(Asked::Leave(alias)) => self.conn.send(ClientMsg::Room { chat, action: RoomAction::Leave { alias, close: false } }),
            Some(Asked::Close(alias)) => self.rooms.closing = Some(alias),
            None => {}
        }
        rect
    }

    /// The invite dialog after "Link with someone…", and "Close for everyone?".
    pub(crate) fn rooms_dialogs(&mut self, ctx: &egui::Context) {
        let t = self.tokens;
        let Some(chat) = self.sidebar.current().map(|c| c.id.clone()) else { return };
        if let Some(alias) = self.rooms.closing.clone() {
            let body = format!("Room {alias} ends for everyone in it, and its messages are gone. To only leave it, pick Leave instead.");
            match (crate::menu::Confirm { title: "Close the room for everyone?", body: &body, action: "Close room", check: None }).show(
                ctx,
                &t,
                egui::Id::unique("close-room"),
            ) {
                crate::menu::Choice::Confirm => {
                    self.rooms.closing = None;
                    self.conn.send(ClientMsg::Room { chat: chat.clone(), action: RoomAction::Leave { alias, close: true } });
                }
                crate::menu::Choice::Cancel => self.rooms.closing = None,
                crate::menu::Choice::Waiting => {}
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
        assert!(matches!(r.link("c1"), ClientMsg::Room { action: RoomAction::Link { .. }, .. }));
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
    fn labels_say_who_is_there() {
        let mut a = room("room", true, false);
        assert_eq!(label(std::slice::from_ref(&a)).0, "Linked");
        a.others = vec!["alice#c0de".into(), "claude#1234".into()];
        let (text, tip) = label(&[a]);
        assert_eq!(text, "Linked · 2");
        assert!(tip.contains("you appear as byob#3f9a") && tip.contains("With alice#c0de, claude#1234"), "{tip}");
    }
}
