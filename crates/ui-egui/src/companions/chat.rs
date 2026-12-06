//! Companions in a chat's transcript: whose message it is (a small avatar and name instead
//! of "byob"), a posted update (a digest, a hand-off's result) as a card that links to the
//! chat it came from, and thumbs up or down with "Tell it why" (`Feedback`, cap
//! `companion_feedback`).

use byob_protocol::companions::{Look, update_link};
use byob_protocol::{ClientMsg, Entry, EntryRole};
use egui::{RichText, Sense, Stroke, Ui, vec2};
use egui_phosphor::regular;

use super::{Ask, Known, ask, avatar};
use crate::theme::Tokens;

/// Who wrote an assistant entry: its actor, or the companion whose chat this is.
pub fn speaker(known: &Known, entry: &Entry) -> Option<(String, String, Look)> {
    if entry.role != EntryRole::Assistant {
        return None;
    }
    let id = entry.actor.clone().or_else(|| known.companion.clone())?;
    known.people.iter().find(|(i, _, _)| *i == id).cloned().or_else(|| Some((id.clone(), name_of_id(&id), Look::default())))
}

/// A name for a companion that's gone (deleted since it wrote), from its id ("ada" is "Ada",
/// "garden-helper-2" is "Garden helper"): ids are made from names.
fn name_of_id(id: &str) -> String {
    let base = id.rsplit_once('-').filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).map_or(id, |(b, _)| b);
    let words = base.replace(['-', '_'], " ");
    let mut c = words.trim().chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_else(|| id.to_owned())
}

/// The speaker's small avatar and name, where "byob" would be.
pub fn speaker_label(ui: &mut Ui, t: &Tokens, (id, name, look): &(String, String, Look)) {
    ui.spacing_mut().item_spacing.x = 6.0;
    let a = avatar::avatar(ui, look, name, 18.0, None);
    let n = ui.add(egui::Label::new(RichText::new(name).strong().color(t.accent)).sense(Sense::click()));
    if a.clicked() || n.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Its page").clicked() {
        ask(ui.ctx(), Ask::Page(id.clone()));
    }
}

/// A posted update's parts: its title (the bold first line), its body, the chat it links to.
pub fn update_parts(content: &str) -> Option<(String, String, String)> {
    let link = update_link(content)?.to_owned();
    let without = content.get(..content.rfind("\n\n[Open the chat](").or_else(|| content.rfind("[Open the chat]("))?)?.trim();
    let (title, body) = match without.strip_prefix("**").and_then(|r| r.split_once("**")) {
        Some((title, rest)) => (title.trim().to_owned(), rest.trim().to_owned()),
        None => (String::new(), without.to_owned()),
    };
    Some((title, body, link))
}

/// A posted update as a card: its title, its body in Markdown, Open work. False (nothing
/// drawn) when the entry isn't one.
pub fn update_card(ui: &mut Ui, t: &Tokens, entry: &Entry, cache: &mut crate::markdown::Cache) -> bool {
    if !entry.steps.is_empty() {
        return false;
    }
    let Some((title, body, chat)) = update_parts(&entry.content) else { return false };
    let fill = crate::theme::mix(t.assistant_bubble, t.accent, if t.dark { 0.08 } else { 0.05 });
    let edge = crate::theme::mix(t.border, t.accent, 0.3);
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, edge))
        .corner_radius(t.round(crate::form::CARD_R - 2.0))
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (r, _) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
                crate::icons::star(ui.painter(), r, t.accent);
                let shown = if title.is_empty() { "Digest" } else { title.as_str() };
                ui.add(egui::Label::new(RichText::new(shown).strong().color(t.text_strong)).wrap());
            });
            if !body.is_empty() {
                ui.add_space(4.0);
                let doc = cache.part(entry.id, 0, &body, entry.done);
                crate::markdown::show(ui, t, doc, egui::Id::unique(("update-md", entry.id)));
            }
            ui.add_space(6.0);
            if crate::form::button(ui, t, "Open work", true).on_hover_text("The chat it worked in").clicked() {
                ask(ui.ctx(), Ask::Open(chat.clone()));
            }
        });
    true
}

/// A message's feedback, on this device: what was sent, and the "why" being written.
#[derive(Debug, Clone, Default)]
struct FeedbackUi {
    sent: Option<String>,
    /// The thumb the engine last said it keeps (`Entry::feedback`), taken in once.
    kept: Option<String>,
    why_open: bool,
    why: String,
    why_sent: bool,
}

/// Thumbs up or down under a companion's message, and "Tell it why" (sent with the signal).
pub fn feedback_row(ui: &mut Ui, t: &Tokens, entry: &Entry, known: &Known) {
    let Some(chat) = known.chat.clone().filter(|_| known.feedback && entry.done && entry.error.is_none()) else { return };
    let id = egui::Id::unique(("companion-feedback", entry.id));
    let mut st: FeedbackUi = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    // The thumb kept with the message (after a restart, or given in another window) shows.
    if entry.feedback.is_some() && entry.feedback != st.kept {
        st.kept.clone_from(&entry.feedback);
        st.sent.clone_from(&entry.feedback);
    }
    let mut send = None;
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (signal, glyph, tip) in [("up", regular::THUMBS_UP, "Good: more like this"), ("down", regular::THUMBS_DOWN, "Not quite: it learns from this")] {
            let on = st.sent.as_deref() == Some(signal);
            let (r, resp) = ui.allocate_exact_size(vec2(24.0, 22.0), Sense::click());
            if resp.hovered() || on {
                ui.painter().rect_filled(r, t.round(6.0), if on { crate::form::soft_hover(t) } else { crate::form::soft(t) });
            }
            let color = if on {
                t.accent
            } else if resp.hovered() {
                t.text
            } else {
                t.text_faint
            };
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, glyph, egui::FontId::new(15.0, egui::FontFamily::Name("phosphor".into())), color);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked() && !on {
                st.sent = Some(signal.to_owned());
                st.why_open = signal == "down";
                st.why_sent = false;
                send = Some(ClientMsg::Feedback { chat: chat.clone(), entry: entry.id, signal: signal.to_owned(), text: String::new() });
            }
        }
        if !st.why_open && !st.why_sent {
            let w = ui.add(egui::Label::new(RichText::new("Tell it why").small().color(t.text_faint).underline()).sense(Sense::click()));
            if w.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                st.why_open = true;
            }
        }
        if st.why_sent {
            ui.label(RichText::new("Thanks: it learns from this").small().color(t.text_faint));
        }
    });
    if st.why_open && !st.why_sent {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let field = ui.add(
                egui::TextEdit::singleline(&mut st.why)
                    .id(id.with("why"))
                    .hint_text("Tell it why (skip the book sales…)")
                    .char_limit(byob_protocol::companions::MAX_FEEDBACK_CHARS)
                    .desired_width((ui.available_width() - 70.0).max(80.0)),
            );
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let ok = !st.why.trim().is_empty();
            if (ui.add_enabled(ok, egui::Button::new("Send")).clicked() || (enter && ok)) && ok {
                let signal = st.sent.clone().unwrap_or_else(|| "note".to_owned());
                send = Some(ClientMsg::Feedback { chat: chat.clone(), entry: entry.id, signal, text: st.why.trim().to_owned() });
                st.why_sent = true;
                st.why_open = false;
            }
        });
    }
    ui.data_mut(|d| d.insert_temp(id, st));
    if let Some(m) = send {
        ask(ui.ctx(), Ask::Send(Box::new(m)));
    }
}

/// What its home chat shows before anything was said: its avatar, name and what it's for,
/// what it's doing, and a few things to ask. Returns the prompt picked.
pub fn home_intro(ui: &mut Ui, t: &Tokens, v: &byob_protocol::companions::CompanionView) -> Option<String> {
    let c = &v.companion;
    let mut picked = None;
    let now = crate::sidebar::now_ms();
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.25).max(t.pad(12.0)));
        avatar::avatar(ui, &c.look, &c.name, 64.0, Some(super::shown_status(v)));
        ui.add_space(t.pad(8.0));
        ui.label(RichText::new(&c.name).heading().color(t.text_strong));
        // What it's for in a line, not its persona (which models write as instructions).
        let line = c.line();
        if !line.is_empty() {
            ui.add_space(t.pad(4.0));
            ui.set_max_width(ui.available_width().min(520.0));
            ui.label(RichText::new(line).color(t.text_dim));
        }
        let status = super::status_line(v, now, None);
        if !status.is_empty() {
            ui.add_space(t.pad(4.0));
            ui.label(RichText::new(status).small().color(t.text_faint));
        }
        ui.add_space(t.pad(14.0));
        ui.label(RichText::new(format!("This is your chat with {}. Say hi, or try:", c.name)).color(t.text_dim));
        ui.add_space(t.pad(6.0));
        for prompt in HOME_STARTERS {
            let button = egui::Button::new(RichText::new(prompt).color(t.text)).corner_radius(t.round(8.0));
            if ui.add(button).clicked() {
                picked = Some(prompt.to_owned());
            }
            ui.add_space(t.pad(4.0));
        }
    });
    picked
}

/// The things to ask in an empty home chat.
pub const HOME_STARTERS: [&str; 2] = ["What are you working on?", "What have you found for me so far?"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_come_apart() {
        let text = byob_protocol::companions::update_text("Club work day Sat 9:00", "RSVP sent.\n\n2 books on sale.", Some("c-9"));
        let (title, body, chat) = update_parts(&text).unwrap();
        assert_eq!((title.as_str(), body.as_str(), chat.as_str()), ("Club work day Sat 9:00", "RSVP sent.\n\n2 books on sale.", "c-9"));
        assert!(update_parts("**Hello**\n\nno link").is_none());
        let bare = byob_protocol::companions::update_text("", "Just a body", Some("c"));
        assert_eq!(update_parts(&bare).map(|p| (p.0, p.1)), Some((String::new(), "Just a body".to_owned())));
    }

    fn entry(role: EntryRole) -> Entry {
        Entry {
            id: 1,
            role,
            content: String::new(),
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

    /// Regression: a thumb lived only in the window that gave it; after a restart (or in
    /// another window) it was gone.
    #[test]
    fn a_kept_thumb_shows() {
        let ctx = egui::Context::default();
        let known = Known { chat: Some("c".into()), feedback: true, ..Known::default() };
        let mut e = entry(EntryRole::Assistant);
        e.feedback = Some("down".into());
        let sent = |ctx: &egui::Context| ctx.data(|d| d.get_temp::<FeedbackUi>(egui::Id::unique(("companion-feedback", 1_u64)))).and_then(|s| s.sent);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| feedback_row(ui, &Tokens::dark(), &e, &known));
        out.textures_delta.clear();
        assert_eq!(sent(&ctx).as_deref(), Some("down"));
        // Turned up in another window.
        e.feedback = Some("up".into());
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| feedback_row(ui, &Tokens::dark(), &e, &known));
        out.textures_delta.clear();
        assert_eq!(sent(&ctx).as_deref(), Some("up"));
    }

    #[test]
    fn the_speaker_is_its_actor_or_the_chats_companion() {
        let known = Known {
            people: std::sync::Arc::new(vec![("wren".into(), "Wren".into(), Look::default()), ("robin".into(), "Robin".into(), Look::default())]),
            companion: Some("wren".into()),
            ..Known::default()
        };
        let mut e = entry(EntryRole::Assistant);
        assert_eq!(speaker(&known, &e).map(|s| s.1), Some("Wren".into()));
        e.actor = Some("robin".into());
        assert_eq!(speaker(&known, &e).map(|s| s.1), Some("Robin".into()));
        e.role = EntryRole::User;
        assert!(speaker(&known, &e).is_none(), "your own messages are yours");
        let plain = Known::default();
        assert!(speaker(&plain, &entry(EntryRole::Assistant)).is_none());
        // Regression: a companion deleted since it wrote in a room showed as its id ("ada").
        e.role = EntryRole::Assistant;
        e.actor = Some("ada".into());
        assert_eq!(speaker(&known, &e).map(|s| s.1), Some("Ada".into()));
        e.actor = Some("garden-helper-2".into());
        assert_eq!(speaker(&known, &e).map(|s| s.1), Some("Garden helper".into()));
    }
}
