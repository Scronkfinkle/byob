//! Rooms: several companions and you in one chat. The room form (name, members, lead;
//! `SaveRoom`, `DeleteRoom`, cap `rooms`), and @mention completion of members' names in the
//! composer.

use byob_protocol::companions::{MAX_ROOM_MEMBERS, Room, words};
use egui::{RichText, Sense, Stroke, Ui};

use super::{Companions, avatar};
use crate::theme::Tokens;

/// The room form.
#[derive(Debug, Clone, Default)]
pub struct RoomForm {
    pub saved: Room,
    pub name: String,
    pub members: Vec<String>,
    pub lead: Option<String>,
    pub problem: Option<String>,
}

impl RoomForm {
    pub fn of(r: &Room) -> Self {
        Self { saved: r.clone(), name: r.name.clone(), members: r.members.clone(), lead: r.lead.clone(), problem: None }
    }

    pub fn is_new(&self) -> bool {
        self.saved.id.is_empty()
    }

    /// The room the form says, or what's wrong (`known`: the companions there are).
    pub fn room(&self, known: &[&str]) -> Result<Room, String> {
        let mut r = self.saved.clone();
        r.name.clone_from(&self.name);
        r.members.clone_from(&self.members);
        r.lead = self.lead.clone().filter(|l| self.members.contains(l));
        if r.members.is_empty() {
            return Err(format!("Pick at least one {} for the {}.", words::ONE, words::ROOM));
        }
        r.validated(known)
    }
}

impl Companions {
    /// The room form's page.
    pub(super) fn room_page(&mut self, ui: &mut Ui, t: &Tokens) {
        let Some(mut f) = self.room.take() else {
            self.show_list();
            return;
        };
        let title = if f.is_new() { format!("New {}", words::ROOM) } else { f.saved.name.clone() };
        ui.label(RichText::new(title).size(t.text_size(18.0)).strong().color(t.text_strong));
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "You and up to {MAX_ROOM_MEMBERS} {} in one chat. @mention one, or the lead answers; they can hand tasks to each other.",
                    words::MANY
                ))
                .color(t.text_dim),
            )
            .wrap(),
        );
        ui.add_space(14.0);
        super::settings::label(ui, t, "Name");
        ui.add(egui::TextEdit::singleline(&mut f.name).hint_text("Garden").desired_width(260.0).margin(egui::Margin::symmetric(10, 7)));
        ui.add_space(14.0);
        super::settings::label(ui, t, &format!("Members (up to {MAX_ROOM_MEMBERS})"));
        let people: Vec<(String, String, byob_protocol::companions::Look)> =
            self.items.iter().map(|v| (v.companion.id.clone(), v.companion.name.clone(), v.companion.look.clone())).collect();
        if people.is_empty() {
            super::settings::note(ui, t, &format!("Make a {} first.", words::ONE));
        }
        for (id, name, look) in &people {
            let mut on = f.members.contains(id);
            let full = !on && f.members.len() >= MAX_ROOM_MEMBERS;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let changed = ui.add_enabled(!full, egui::Checkbox::without_text(&mut on)).changed();
                avatar::avatar(ui, look, name, 22.0, None);
                let r = ui.add(egui::Label::new(RichText::new(name).color(if full { t.text_faint } else { t.text })).sense(Sense::click()));
                let clicked = !full && r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                if clicked {
                    on = !on;
                }
                if changed || clicked {
                    if on {
                        f.members.push(id.clone());
                    } else {
                        f.members.retain(|m| m != id);
                    }
                }
                if f.members.len() > 1 && f.members.contains(id) {
                    let lead = f.lead.as_deref().or(f.members.first().map(String::as_str)) == Some(id.as_str());
                    if lead {
                        ui.label(RichText::new("lead").small().color(t.accent));
                    } else {
                        let r = ui.add(egui::Label::new(RichText::new("Make lead").small().color(t.text_dim).underline()).sense(Sense::click()));
                        if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Answers when nobody is @mentioned").clicked() {
                            f.lead = Some(id.clone());
                        }
                    }
                }
            });
        }
        ui.add_space(18.0);
        let known: Vec<&str> = people.iter().map(|(id, _, _)| id.as_str()).collect();
        let mut save = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let label = if f.is_new() { format!("Create {}", words::ROOM) } else { "Save".to_owned() };
            if crate::workspace::dialog_button(ui, t, &label, true, true, 34.0).clicked() {
                match f.room(&known) {
                    Ok(r) => save = Some(r),
                    Err(e) => f.problem = Some(e),
                }
            }
            if crate::form::button(ui, t, "Cancel", true).clicked() {
                self.show_list();
            }
            if !f.is_new() {
                ui.add_space(16.0);
                if crate::form::danger_button(ui, t, "Delete").clicked() {
                    self.ask_delete_room(&f.saved.id);
                }
            }
        });
        if let Some(p) = &f.problem {
            ui.label(RichText::new(p).color(t.danger));
        }
        if let Some(r) = save {
            self.out.push(byob_protocol::ClientMsg::SaveRoom { room: r });
            self.show_list();
            return;
        }
        if matches!(self.view, super::View::Room(_)) {
            self.room = Some(f);
        }
    }
}

/// The @name being typed at the end of `input`, if any (after `@`, no spaces yet).
pub fn mention_query(input: &str) -> Option<&str> {
    let at = input.rfind('@')?;
    let before = input.get(..at)?;
    if !(before.is_empty() || before.ends_with(char::is_whitespace)) {
        return None;
    }
    let q = input.get(at + 1..)?;
    (!q.contains(char::is_whitespace) && q.chars().count() <= 40).then_some(q)
}

/// The names that complete `query` (case aside), at most six.
pub fn mention_matches<'a>(query: &str, names: &'a [String]) -> Vec<&'a String> {
    let q = query.to_lowercase();
    names.iter().filter(|n| n.to_lowercase().starts_with(&q) && !n.eq_ignore_ascii_case(query)).take(6).collect()
}

/// `input` with the @name being typed completed to `@name `.
pub fn insert_mention(input: &str, name: &str) -> String {
    match input.rfind('@') {
        Some(at) => format!("{}@{name} ", input.get(..at).unwrap_or_default()),
        None => format!("{input}@{name} "),
    }
}

/// Chips over the composer for the names completing what's typed; the one clicked (or the
/// first, with Tab) completes it. Returns the name picked.
pub fn mention_chips(ui: &mut Ui, t: &Tokens, matches: &[&String], tab: bool) -> Option<String> {
    let mut picked = tab.then(|| matches.first().map(|n| (*n).clone())).flatten();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for name in matches {
            let text = format!("@{name}");
            let g = ui.painter().layout_no_wrap(text.clone(), egui::TextStyle::Body.resolve(ui.style()), t.text);
            let (r, resp) = ui.allocate_exact_size(g.size() + egui::vec2(16.0, 8.0), Sense::click());
            let fill = if resp.hovered() { crate::form::soft_hover(t) } else { crate::form::soft(t) };
            ui.painter().rect(r, t.round(12.0), fill, Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
            ui.painter().galley(r.center() - g.size() / 2.0, g, t.text);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Tab completes the first").clicked() {
                picked = Some((*name).clone());
            }
        }
    });
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_complete_at_the_end() {
        assert_eq!(mention_query("hi @wr"), Some("wr"));
        assert_eq!(mention_query("@"), Some(""));
        assert_eq!(mention_query("mail@example"), None, "an address isn't a mention");
        assert_eq!(mention_query("@wren what"), None);
        let names = vec!["Wren".to_owned(), "Robin".to_owned(), "Wrangler".to_owned()];
        assert_eq!(mention_matches("wr", &names), [&names[0], &names[2]]);
        assert!(mention_matches("wren", &names).is_empty(), "already typed out");
        assert_eq!(insert_mention("hi @wr", "Wren"), "hi @Wren ");
    }

    #[test]
    fn a_room_needs_members_it_knows() {
        let f = RoomForm { name: "Garden".into(), ..RoomForm::default() };
        assert!(f.room(&["wren"]).is_err());
        let f = RoomForm { name: "Garden".into(), members: vec!["wren".into(), "robin".into()], ..RoomForm::default() };
        let r = f.room(&["wren", "robin"]).unwrap();
        assert_eq!(r.lead.as_deref(), Some("wren"), "the first member leads unless told");
        assert!(f.room(&["wren"]).is_err());
    }
}
