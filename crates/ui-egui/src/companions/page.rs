//! The Companions page.
//!
//! - **The list**: what needs you (steps waiting, with Allow and Deny), a card each (its
//!   avatar, what it's doing now and next, one action), rooms as cards with their members'
//!   faces, and, before there are any, one example of what a companion does.
//! - **A companion's page**: who it is, what it's doing now (in its own color), then
//!   Overview: what needs you, what it found for you (with thumbs), what it does next (its
//!   agenda, with Done and Not interested) and, folded, everything it did in plain words.
//!   Goals, Watches, What it has learned and Settings are tabs beside it.
//!
//! On a phone it is a full-screen page with a back button, and row actions go under their
//! text.

use std::collections::BTreeMap;

use byob_protocol::companions::{ActivityItem, AgendaItem, AgendaStatus, CompanionStatus, CompanionView, MAX_COMPANIONS, words};
use byob_protocol::routines::RoutineView;
use egui::{Color32, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::{Action, Companions, Live, Tab, Tone, View, Waiting, avatar, live, shown_status, with_question};
use crate::icons;
use crate::theme::Tokens;

/// What the page needs from the app.
#[derive(Default)]
pub struct PageCtx {
    pub now_ms: i64,
    /// Model profiles: (id, label).
    pub models: Vec<(String, String)>,
    /// My phone, set up: its channel's title, and whether it can answer (two-way).
    pub phone: Option<(String, bool)>,
    /// Every project (a companion's computer is one).
    pub projects: Vec<byob_protocol::workspace::WorkspaceSummary>,
    /// Every routine (a companion's watches are those it owns).
    pub routines: Vec<RoutineView>,
    /// Chat titles known, by id (what a working companion works on).
    pub chat_titles: BTreeMap<String, String>,
    /// The engine takes rooms.
    pub rooms: bool,
    /// The engine takes feedback (thumbs on what it found).
    pub feedback: bool,
    /// A phone-sized window.
    pub narrow: bool,
}

/// Its watches: the routines it owns.
pub fn watches<'a>(routines: &'a [RoutineView], id: &str) -> Vec<&'a RoutineView> {
    routines.iter().filter(|v| v.routine.companion.as_deref() == Some(id)).collect()
}

/// A button's look.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Primary,
    Quiet,
}

/// A compact button for rows and cards (as tall as a control, as wide as its words).
fn btn(ui: &mut Ui, t: &Tokens, label: &str, look: Look) -> egui::Response {
    let font = egui::FontId::proportional(t.text_size(13.0));
    let (ink, fill, stroke) = match look {
        Look::Primary => (t.on_accent, t.accent, Stroke::NONE),
        Look::Quiet => (t.text, Color32::TRANSPARENT, Stroke::new(1.0, t.field_border)),
    };
    let g = ui.painter().layout_no_wrap(label.to_owned(), font, ink);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 24.0, 28.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = match (look, resp.hovered(), resp.is_pointer_button_down_on()) {
            (Look::Primary, true, _) => t.accent_hover,
            (Look::Quiet, _, true) => t.pressed,
            (Look::Quiet, true, _) => t.hover,
            _ => fill,
        };
        ui.painter().rect(rect, t.round(crate::form::CONTROL_R), fill, stroke, egui::StrokeKind::Inside);
        ui.painter().galley(rect.center() - g.size() / 2.0, g, ink);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A quiet text link ("Open", "Show all").
fn link(ui: &mut Ui, t: &Tokens, label: &str) -> egui::Response {
    let r = ui.add(egui::Label::new(RichText::new(label).size(t.text_size(13.0)).color(t.accent)).sense(Sense::click()));
    // Underlined, so it reads as a link in a theme whose accent is plain white.
    let line = if r.hovered() { t.accent } else { t.accent.gamma_multiply(0.45) };
    ui.painter().hline(r.rect.x_range(), r.rect.bottom(), Stroke::new(1.0, line));
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A small link inside a line of fine print.
fn small_link(ui: &mut Ui, t: &Tokens, label: &str) -> egui::Response {
    let r = ui.add(egui::Label::new(RichText::new(label).size(t.text_size(12.0)).color(t.text_dim)).sense(Sense::click()).truncate());
    let line = if r.hovered() { t.text_dim } else { t.text_dim.gamma_multiply(0.5) };
    ui.painter().hline(r.rect.x_range(), r.rect.bottom(), Stroke::new(1.0, line));
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The "⋯" button; its menu is the caller's.
fn more_button(ui: &mut Ui, t: &Tokens, id: &str) -> egui::Response {
    let (rect, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
    crate::sidebar::window_button(ui, t, rect, egui::Id::unique(("companion-more", id)), icons::more, true)
}

/// A section's heading, with an optional count.
fn heading(ui: &mut Ui, t: &Tokens, title: &str, count: Option<usize>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(RichText::new(title).size(t.text_size(16.0)).strong().color(t.text_strong));
        if let Some(n) = count.filter(|n| *n > 0) {
            ui.label(RichText::new(n.to_string()).size(t.text_size(13.0)).color(t.text_faint));
        }
    });
    ui.add_space(8.0);
}

/// The color a tone is shown in.
fn tone_color(t: &Tokens, tone: Tone) -> Color32 {
    match tone {
        Tone::Working => t.accent,
        Tone::Waiting => t.warning,
        Tone::Paused => t.text_faint,
        Tone::Resting | Tone::Quiet => t.text_dim,
    }
}

/// A small dot in a tone's color; working, it breathes.
fn tone_dot(ui: &Ui, p: &egui::Painter, t: &Tokens, at: egui::Pos2, tone: Tone) {
    let color = tone_color(t, tone);
    if tone == Tone::Working {
        let time = ui.input(|i| i.time);
        #[allow(clippy::cast_possible_truncation)] // a fraction
        let k = (0.5 + 0.5 * (time * 2.4).sin()) as f32;
        p.circle_filled(at, 4.0 + 3.0 * k, color.gamma_multiply(0.25 * (1.0 - k)));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    p.circle_filled(at, 4.0, color);
}

/// Lay out a row: its text on the left, its actions on the right (under the text on a
/// phone). `actions_w` is about how wide the actions are.
fn row<R>(ui: &mut Ui, narrow: bool, actions_w: f32, text: impl FnOnce(&mut Ui), actions: impl FnOnce(&mut Ui) -> R) -> R {
    let width = ui.available_width();
    if narrow {
        ui.vertical(|ui| {
            ui.set_width(width);
            text(ui);
            ui.add_space(6.0);
            // At the right, as on a wide window (the main action last, nearest the thumb).
            ui.allocate_ui_with_layout(vec2(width, 30.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                actions(ui)
            })
            .inner
        })
        .inner
    } else {
        ui.horizontal_top(|ui| {
            let text_w = (width - actions_w - 12.0).max(120.0);
            ui.vertical(|ui| {
                ui.set_width(text_w);
                text(ui);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                actions(ui)
            })
            .inner
        })
        .inner
    }
}

/// What the found item's kind is called.
fn found_kind(kind: &str) -> (&'static str, bool) {
    match kind {
        "warning" => ("Heads-up", true),
        "question" => ("Question", true),
        "digest" => ("Digest", false),
        _ => ("Finding", false),
    }
}

/// Where an agenda item came from, in words.
fn from_words(from: &str) -> Option<&'static str> {
    Some(match from {
        "goal" => "From its goals",
        "chat" => "From a chat of yours",
        "memory" => "From what it has learned",
        "user" => "You asked for this",
        _ => return None,
    })
}

/// A goal id as models write it: `g` and digits.
fn goal_id(s: &str) -> bool {
    s.len() > 1 && s.len() <= 4 && s.starts_with('g') && s.bytes().skip(1).all(|b| b.is_ascii_digit())
}

/// A chat id as byob makes them: `c` and at least eight lowercase hex digits.
fn chat_id(s: &str) -> bool {
    s.len() >= 9 && s.len() <= 40 && s.starts_with('c') && s.bytes().skip(1).all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// After a "from" at `at` in `words`: where a list of chats by id ends ("chat c1a2… (shed
/// foundations) and c1a3…"), or `at` when there's none.
fn from_chats(words: &[&str], at: usize, core: &dyn Fn(&str) -> String) -> usize {
    let mut i = at;
    let mut any = false;
    loop {
        let start = i;
        while words.get(i).is_some_and(|w| matches!(core(w).to_lowercase().as_str(), "chat" | "chats" | "the" | "your" | "and")) {
            i += 1;
        }
        if !words.get(i).is_some_and(|w| chat_id(&core(w))) {
            return if any { start } else { at };
        }
        any = true;
        i += 1;
        // Its name in brackets after it.
        if words.get(i).is_some_and(|w| w.starts_with('(')) {
            while let Some(w) = words.get(i) {
                i += 1;
                if w.contains(')') {
                    break;
                }
            }
        }
    }
}

/// `s` cut into its sentences and, inside them, clauses (at `;`), each with what ends it.
fn clauses(s: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, c) in s.char_indices() {
        let ends = matches!(c, '.' | '!' | '?' | ';') && s.get(i + 1..).is_some_and(|r| r.is_empty() || r.starts_with(char::is_whitespace));
        if ends {
            out.push((s.get(start..i).unwrap_or_default(), s.get(i..=i).unwrap_or_default()));
            start = i + 1;
        }
    }
    out.push((s.get(start..).unwrap_or_default(), ""));
    out
}

/// An agenda item's "why" in plain words, as the model wrote it but without the ids it
/// used for goals and chats ("g1: current shortlist … From chat c1a24a908dbf0."): goal ids
/// leading it go (with the goal's name in brackets after them; the goal is named on its own
/// line), others become the goal's words; a clause pointing at a chat ("from chat c1a2…")
/// goes (the chat is linked on its own line), other chat ids become the chat's title; "the
/// user" is you. Returns the words, the goals it named and the chats it named.
pub(crate) fn plain_why(why: &str, goals: &[byob_protocol::companions::Goal], titles: &BTreeMap<String, String>) -> (String, Vec<String>, Vec<String>) {
    let goal_words = |id: &str| goals.iter().find(|g| g.id == id).map(|g| crate::routines::short(g.text.trim(), 48));
    let is_goal = |c: &str| goal_id(c) && goals.iter().any(|g| g.id == c);
    let (mut named_goals, mut named_chats) = (Vec::new(), Vec::new());
    let note = |list: &mut Vec<String>, id: &str| {
        if !list.iter().any(|x| x == id) {
            list.push(id.to_owned());
        }
    };
    let core = |w: &str| w.trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_owned();
    let mut out = String::new();
    let mut dropped = false;
    for (clause, end) in clauses(why) {
        let words: Vec<&str> = clause.split_whitespace().collect();
        let chats: Vec<String> = words.iter().map(|w| core(w)).filter(|w| chat_id(w)).collect();
        for c in &chats {
            note(&mut named_chats, c);
        }
        // "From chat c1a2…", "from chat c1a2… (shed foundations) and c1a3…": the chat line
        // says it.
        let first = words.first().map(|w| core(w).to_lowercase()).unwrap_or_default();
        if !chats.is_empty() && matches!(first.as_str(), "from" | "source" | "sources" | "via" | "see") && words.len() <= 14 {
            dropped = true;
            continue;
        }
        let mut kept: Vec<String> = Vec::new();
        let (mut leading, mut skipped, mut in_name) = (true, false, false);
        let mut skip_to = 0;
        for (j, w) in words.iter().enumerate() {
            let c = core(w);
            if j < skip_to {
                continue;
            }
            if in_name {
                // The goal's name in brackets after its id, as models add it.
                in_name = !w.contains(')');
                continue;
            }
            // "…, from chat c1a2… (shed foundations) and c1a3…": the chat line says it.
            if c.eq_ignore_ascii_case("from") {
                let end = from_chats(&words, j + 1, &core);
                if end > j + 1 {
                    skip_to = end;
                    if let Some(last) = kept.last_mut() {
                        *last = last.trim_end_matches([',', ';', ':']).to_owned();
                    }
                    continue;
                }
            }
            if is_goal(&c) {
                note(&mut named_goals, &c);
                if leading {
                    // "g1:", "g1,", "g1 and g2:", "Goal g1 (shed kits) —" lead it: the goals
                    // line names them.
                    skipped = true;
                    in_name = words.get(j + 1).is_some_and(|n| n.starts_with('(') && !w.ends_with([',', ':', ';']));
                    continue;
                }
                let tail: String = w.chars().rev().take_while(|ch| !ch.is_ascii_alphanumeric()).collect::<Vec<_>>().into_iter().rev().collect();
                kept.push(format!("\u{201c}{}\u{201d}{tail}", goal_words(&c).unwrap_or_default()));
                continue;
            }
            let before_goal = words.get(j + 1).is_some_and(|n| is_goal(&core(n)));
            if leading && (before_goal && matches!(c.to_lowercase().as_str(), "and" | "goal" | "goals") || (skipped && matches!(*w, "—" | "-" | "–" | ":")))
            {
                continue;
            }
            leading = false;
            if chat_id(&c) {
                let named =
                    titles.get(&c).map_or_else(|| "a chat of yours".to_owned(), |t| format!("\u{201c}{}\u{201d}", crate::routines::short(t.trim(), 48)));
                kept.push(w.replace(&c, &named));
                continue;
            }
            kept.push((*w).to_owned());
        }
        let mut s = kept.join(" ");
        if s.trim_matches(|c: char| !c.is_alphanumeric()).is_empty() {
            dropped = true;
            continue;
        }
        // Models write about "the user": that's you.
        s = byob_types::companion::to_you(&s);
        // What led it went (ids, a clause before it): a capital.
        let starts = if out.is_empty() { dropped } else { out.ends_with(['.', '!', '?']) };
        if let Some(f) = s.chars().next().filter(|f| (skipped || starts) && f.is_lowercase()) {
            s = f.to_uppercase().chain(s.chars().skip(1)).collect();
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&s);
        out.push_str(end);
    }
    (out.trim_end_matches(';').to_owned(), named_goals, named_chats)
}

impl Companions {
    /// The Companions page, a companion's page, the New flow or the room form.
    pub fn ui(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx) -> Option<Action> {
        let menus_open = egui::Popup::is_any_open(ui.ctx());
        let behind_dialog = !ui.ctx().memory(|m| m.is_above_modal_layer(ui.layer_id()));
        let typing = ui.ctx().memory(|m| m.focused().is_some());
        if !menus_open && !behind_dialog && !typing && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            if self.view == View::List {
                return Some(Action::Close);
            }
            self.show_list();
        }
        let mut action = None;
        let page_w = (ui.available_width() - if ctx.narrow { 24.0 } else { 64.0 }).clamp(240.0, 820.0);
        let view = self.view.clone();
        egui::ScrollArea::vertical().id_salt(("companions-page", format!("{view:?}"))).auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(if ctx.narrow { 10.0 } else { 28.0 });
            let extra = ((ui.available_width() - page_w) / 2.0).max(0.0);
            let rect = Rect::from_min_size(ui.cursor().min + vec2(extra, 0.0), vec2(page_w, f32::INFINITY));
            ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
                ui.set_max_width(page_w);
                if ctx.narrow && back_button(ui, t, if view == View::List { "Chat" } else { words::TITLE_MANY }) {
                    if view == View::List {
                        action = Some(Action::Close);
                    } else {
                        self.show_list();
                    }
                }
                action = match view {
                    View::List => self.list_page(ui, t, ctx).or(action.take()),
                    View::Companion(id) => self.companion_page(ui, t, ctx, &id).or(action.take()),
                    View::New => {
                        if !ctx.narrow {
                            crumbs(ui, t, &format!("New {}", words::ONE), self);
                        }
                        self.new_page(ui, t, ctx);
                        action.take()
                    }
                    View::Room(_) => {
                        if !ctx.narrow {
                            crumbs(ui, t, words::TITLE_ROOM, self);
                        }
                        self.room_page(ui, t);
                        action.take()
                    }
                };
            });
            ui.add_space(40.0);
        });
        self.dialogs(ui.ctx(), t);
        action
    }

    // ---- the list ---------------------------------------------------------------------------

    /// The list: title and New, what needs you, the companions, rooms.
    fn list_page(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx) -> Option<Action> {
        let mut action = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(RichText::new(words::TITLE_MANY).size(t.text_size(24.0)).strong().color(t.text_strong));
            if !self.items.is_empty() {
                ui.label(RichText::new(self.items.len().to_string()).size(t.text_size(15.0)).color(t.text_faint));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let room = self.items.len() < MAX_COMPANIONS;
                let b = crate::workspace::dialog_button(ui, t, &format!("New {}", words::ONE), self.items.is_empty() || room, room, 34.0);
                let tip = if room { "Name it, give it a look and goals" } else { "That's as many as byob keeps" };
                if b.on_hover_text(tip).clicked() {
                    self.start_new();
                }
            });
        });
        if self.items.is_empty() {
            self.empty_list(ui, t, ctx);
            return None;
        }
        ui.add(
            egui::Label::new(
                RichText::new("They keep working on what you care about while byob runs. On their own they only read; anything else waits for you.")
                    .size(t.text_size(13.0))
                    .color(t.text_dim),
            )
            .wrap(),
        );
        ui.add_space(20.0);
        let inbox = self.inbox();
        if !inbox.is_empty() {
            heading(ui, t, words::NEEDS_YOU, Some(inbox.len()));
            action = self.needs_you(ui, t, ctx, &inbox, &[], true).or(action);
            ui.add_space(24.0);
        }
        let cols = if ui.available_width() >= 620.0 { 2 } else { 1 };
        let items = self.items.clone();
        action = self.grid(ui, cols, &items, |this, ui, v| this.card(ui, t, ctx, v)).or(action);
        if ctx.rooms {
            ui.add_space(28.0);
            action = self.rooms_section(ui, t, cols).or(action);
        }
        action
    }

    /// Lay `items` out in `cols` columns of cards, each drawn by `card`.
    fn grid<T>(&mut self, ui: &mut Ui, cols: usize, items: &[T], mut card: impl FnMut(&mut Self, &mut Ui, &T) -> Option<Action>) -> Option<Action> {
        let mut action = None;
        let gap = 12.0;
        #[allow(clippy::cast_precision_loss)] // one or two columns
        let w = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
        for (r, chunk) in items.chunks(cols.max(1)).enumerate() {
            ui.push_id(("grid-row", r), |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (c, item) in chunk.iter().enumerate() {
                        ui.push_id(c, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(w);
                                action = card(self, ui, item).or(action.take());
                            });
                        });
                    }
                });
            });
            ui.add_space(gap);
        }
        action
    }

    /// No companions yet: what one does, shown with one, and New.
    fn empty_list(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx) {
        ui.add_space(22.0);
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "A {} is a helper with a name and a job: it keeps an eye on what you care about while byob runs, works on it between your messages, and tells you only what's worth it.",
                    words::ONE
                ))
                .size(t.text_size(15.0))
                .color(t.text),
            )
            .wrap(),
        );
        ui.add_space(18.0);
        // One example, as its card would look.
        let example = CompanionView {
            companion: byob_protocol::companions::Companion {
                name: "Wren".into(),
                look: byob_protocol::companions::Look { icon: "bird".into(), color: "#16a34a".into(), ..Default::default() },
                awake: true,
                ..Default::default()
            },
            state: byob_protocol::companions::CompanionState { status: CompanionStatus::Working, ..Default::default() },
            agenda: vec![AgendaItem { title: "Ask the club about the shed work day".into(), status: AgendaStatus::Open, ..Default::default() }],
            work: Some(byob_protocol::companions::WorkState {
                pace: byob_protocol::companions::Pace::Always,
                free: true,
                doing: Some("Compare two shed kits that fit your slab".into()),
                next: None,
                runs_today: 0,
                tokens_today: 0,
                run_budget: None,
                token_budget: None,
                held_today: 0,
                note: String::new(),
            }),
            ..Default::default()
        };
        let w = ui.available_width().min(420.0);
        ui.scope(|ui| {
            ui.set_max_width(w);
            ui.disable();
            self.card_body(ui, t, ctx, &example, "Keeps an eye on the garden club mail and my shed plans, checks in every morning.");
        });
        ui.add_space(6.0);
        ui.label(RichText::new("For example").small().color(t.text_faint));
        ui.add_space(18.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            if crate::workspace::dialog_button(ui, t, &format!("Make your first {}", words::ONE), true, true, 36.0).clicked() {
                self.start_new();
            }
            ui.label(
                RichText::new(format!("or ask in any chat: \u{201c}make me a {} that watches the garden club mail\u{201d}", words::ONE))
                    .size(t.text_size(13.0))
                    .color(t.text_dim),
            );
        });
    }

    /// A companion's card: its avatar, name, what it's doing and next; one action. A click
    /// anywhere else opens its page.
    fn card(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView) -> Option<Action> {
        let id = v.companion.id.clone();
        // The card is under its buttons: a click on one is the button's.
        let inner = ui.scope_builder(egui::UiBuilder::new().id_salt(("companion-card", &id)).sense(Sense::click()), |ui| self.card_body(ui, t, ctx, v, ""));
        let action = inner.inner;
        if action.is_none() && inner.response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Its page").clicked() {
            self.open(&id);
        }
        action
    }

    /// A card's insides (`about`: a line of what it's for instead of what it does next).
    fn card_body(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView, about: &str) -> Option<Action> {
        let id = v.companion.id.clone();
        let mut action = None;
        let waiting_on = self.waiting.iter().find(|w| w.companion == id).map(|w| w.title.clone());
        let title = v.state.chat.as_ref().and_then(|c| ctx.chat_titles.get(c)).map(String::as_str);
        let Live { tone, line, then } = with_question(live(v, ctx.now_ms, title, waiting_on.as_deref()), self.asking(&id, ctx.now_ms).as_ref());
        let edge = if tone == Tone::Waiting { crate::theme::mix(crate::form::card_edge(t), t.warning, 0.5) } else { crate::form::card_edge(t) };
        egui::Frame::new()
            .fill(crate::form::card_fill(t))
            .stroke(Stroke::new(1.0, edge))
            .corner_radius(t.round(crate::form::CARD_R))
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Its words aren't text to select: a click on them opens its page.
                ui.style_mut().interaction.selectable_labels = false;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let status = if tone == Tone::Waiting { CompanionStatus::Waiting } else { shown_status(v) };
                    let a = avatar::face(ui, &v.companion.look, &v.companion.name, 44.0, Some(status));
                    if self.unseen.contains(&id) {
                        ui.painter().circle_filled(pos2(a.rect.right() - 3.0, a.rect.top() + 4.0), 4.5, t.accent);
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.add(egui::Label::new(RichText::new(&v.companion.name).size(t.text_size(16.0)).strong().color(t.text_strong)).truncate());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            let (r, _) = ui.allocate_exact_size(vec2(8.0, 16.0), Sense::hover());
                            tone_dot(ui, ui.painter(), t, r.center(), tone);
                            let color = if matches!(tone, Tone::Working | Tone::Waiting) { tone_color(t, tone) } else { t.text };
                            ui.add(egui::Label::new(RichText::new(&line).size(t.text_size(13.5)).color(color)).truncate());
                        });
                        let sub = match (about.is_empty(), then.is_empty()) {
                            (false, _) => about.to_owned(),
                            (true, false) => then.clone(),
                            (true, true) => v.companion.line(),
                        };
                        if !sub.is_empty() {
                            ui.add(egui::Label::new(RichText::new(sub).size(t.text_size(12.5)).color(t.text_faint)).truncate());
                        }
                    });
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let (label, look) = match tone {
                        Tone::Waiting => ("Review", Look::Primary),
                        Tone::Paused => ("Resume", Look::Quiet),
                        _ => ("Talk", Look::Quiet),
                    };
                    let tip = match tone {
                        Tone::Waiting => "See what it waits for you on",
                        Tone::Paused => "Its check-ins, watches and own work start again",
                        _ => "Your chat with it",
                    };
                    if btn(ui, t, label, look).on_hover_text(tip).clicked() {
                        match tone {
                            Tone::Waiting => self.open(&id),
                            Tone::Paused => self.set_awake(&id, true),
                            _ => action = Some(Action::Talk(id.clone())),
                        }
                    }
                    let found = self.found(&id).len();
                    let open = v.agenda.iter().filter(|i| i.status.open()).count();
                    let mut bits = Vec::new();
                    if open > 0 {
                        bits.push(format!("{open} on its list"));
                    }
                    if found > 0 {
                        bits.push(format!("{found} found"));
                    }
                    if !bits.is_empty() {
                        ui.label(RichText::new(bits.join(", ")).size(t.text_size(12.0)).color(t.text_faint));
                    }
                });
            });
        action
    }

    /// Rooms as cards: members' faces, its name, who leads; Open, and a menu to manage it.
    fn rooms_section(&mut self, ui: &mut Ui, t: &Tokens, cols: usize) -> Option<Action> {
        let mut action = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}s", words::TITLE_ROOM)).size(t.text_size(16.0)).strong().color(t.text_strong));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = !self.items.is_empty() && self.rooms.len() < byob_protocol::companions::MAX_ROOMS;
                if ok && btn(ui, t, &format!("New {}", words::ROOM), Look::Quiet).on_hover_text("Several of them and you in one chat").clicked() {
                    self.open_room(None);
                }
            });
        });
        ui.add_space(8.0);
        if self.rooms.is_empty() {
            super::settings::note(ui, t, &format!("Put several {} in one chat with you: @mention one, or the lead answers.", words::MANY));
            return None;
        }
        let rooms = self.rooms.clone();
        action = self.grid(ui, cols, &rooms, |this, ui, r| this.room_card(ui, t, r)).or(action);
        action
    }

    fn room_card(&mut self, ui: &mut Ui, t: &Tokens, r: &byob_protocol::companions::RoomView) -> Option<Action> {
        let mut action = None;
        let people = self.people(&r.room.members);
        let lead = r.room.lead.as_deref().or(r.room.members.first().map(String::as_str)).and_then(|l| self.get(l)).map(|v| v.companion.name.clone());
        let card = ui.scope_builder(egui::UiBuilder::new().id_salt(("room-card", &r.room.id)).sense(Sense::click()), |ui| {
            egui::Frame::new()
                .fill(crate::form::card_fill(t))
                .stroke(Stroke::new(1.0, crate::form::card_edge(t)))
                .corner_radius(t.round(crate::form::CARD_R))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.style_mut().interaction.selectable_labels = false;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        avatar::stack(ui, t, &people, 30.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(egui::Label::new(RichText::new(&r.room.name).size(t.text_size(15.0)).strong().color(t.text_strong)).truncate());
                            let sub = if r.busy {
                                "Someone is answering…".to_owned()
                            } else {
                                match (&lead, people.len()) {
                                    (Some(l), n) if n > 1 => format!("{} with you; {l} answers first", people_words(&people)),
                                    _ => format!("{} with you", people_words(&people)),
                                }
                            };
                            ui.add(egui::Label::new(RichText::new(sub).size(t.text_size(12.5)).color(if r.busy { t.accent } else { t.text_dim })).truncate());
                        });
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if let Some(chat) = r.room.chat.clone()
                            && btn(ui, t, "Open", Look::Quiet).on_hover_text("Its chat").clicked()
                        {
                            action = Some(Action::OpenChat(chat));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let more = more_button(ui, t, &format!("room:{}", r.room.id)).on_hover_text("Members, delete");
                            crate::menu::below_left(&more, t, 200.0).show(|ui| {
                                crate::menu::tighten(ui);
                                if crate::menu::item(ui, t, Some(icons::users), "Members…", None).clicked() {
                                    self.open_room(Some(&r.room.id));
                                    ui.close();
                                }
                                crate::menu::separator(ui, t);
                                if crate::menu::danger(ui, t, Some(icons::trash), &format!("Delete {}", words::ROOM), None).clicked() {
                                    self.ask_delete_room(&r.room.id);
                                    ui.close();
                                }
                            });
                        });
                    });
                });
        });
        if action.is_none()
            && let Some(chat) = r.room.chat.clone()
            && card.response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
        {
            action = Some(Action::OpenChat(chat));
        }
        action
    }

    /// The looks and names of companions `ids` (those that exist).
    pub(crate) fn people(&self, ids: &[String]) -> Vec<(byob_protocol::companions::Look, String, CompanionStatus)> {
        ids.iter().filter_map(|m| self.get(m)).map(|v| (v.companion.look.clone(), v.companion.name.clone(), shown_status(v))).collect()
    }

    // ---- what needs you ----------------------------------------------------------------------

    /// Rows of steps waiting (Allow, Deny, Open) and questions it asked (Answer, Not now).
    /// `who`: name the companion on each row (the list of all of them).
    fn needs_you(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, rows: &[Waiting], questions: &[(String, ActivityItem)], who: bool) -> Option<Action> {
        let mut action = None;
        let fill = crate::theme::mix(crate::form::card_fill(t), t.warning, if t.dark { 0.07 } else { 0.05 });
        egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0, crate::theme::mix(t.border, t.warning, 0.45)))
            .corner_radius(t.round(crate::form::CARD_R))
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let n = rows.len() + questions.len();
                let mut i = 0;
                for w in rows {
                    let Some(v) = self.get(&w.companion).cloned() else { continue };
                    i += 1;
                    ui.push_id(("waiting", i), |ui| {
                        let place = w.chat.as_ref().and_then(|c| ctx.chat_titles.get(c)).map(|t| super::work_name(t, &v.companion.name));
                        let sub = match (who, place) {
                            (true, Some(p)) => format!("{} asks, in {p}", v.companion.name),
                            (true, None) => format!("{} asks", v.companion.name),
                            (false, Some(p)) => format!("In {p}"),
                            (false, None) => String::new(),
                        };
                        let picked = row(
                            ui,
                            ctx.narrow,
                            200.0,
                            |ui| {
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    if who {
                                        avatar::face(ui, &v.companion.look, &v.companion.name, 26.0, None);
                                    } else {
                                        let (r, _) = ui.allocate_exact_size(vec2(18.0, 20.0), Sense::hover());
                                        icons::shield(ui.painter(), r.shrink(1.0), t.warning);
                                    }
                                    ui.vertical(|ui| {
                                        ui.add(egui::Label::new(RichText::new(crate::routines::short(&w.title, 160)).color(t.text_strong)).wrap());
                                        if !sub.is_empty() {
                                            ui.label(RichText::new(sub).size(t.text_size(12.5)).color(t.text_dim));
                                        }
                                    });
                                });
                            },
                            |ui| {
                                let mut picked = None;
                                let target = w.chat.clone().or_else(|| v.companion.home.clone());
                                if let Some(c) = target
                                    && link(ui, t, "Open").on_hover_text("See it in its chat").clicked()
                                {
                                    picked = Some(Err(c));
                                }
                                if let Some(step) = w.step {
                                    if btn(ui, t, "Deny", Look::Quiet).on_hover_text("It goes on without this").clicked() {
                                        picked = Some(Ok((step, byob_protocol::ApprovalAnswer::Deny)));
                                    }
                                    if btn(ui, t, "Allow", Look::Primary).on_hover_text("This once").clicked() {
                                        picked = Some(Ok((step, byob_protocol::ApprovalAnswer::Allow)));
                                    }
                                }
                                picked
                            },
                        );
                        match picked {
                            Some(Ok((step, answer))) => self.answer(step, answer),
                            Some(Err(chat)) => action = Some(Action::OpenChat(chat)),
                            None => {}
                        }
                    });
                    if i < n {
                        ui.add_space(6.0);
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                        ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0, t.separator.gamma_multiply(0.6)));
                        ui.add_space(6.0);
                    }
                }
                for (id, q) in questions {
                    let Some(v) = self.get(id).cloned() else { continue };
                    i += 1;
                    ui.push_id(("question", i), |ui| {
                        let picked = row(
                            ui,
                            ctx.narrow,
                            180.0,
                            |ui| {
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    let (r, _) = ui.allocate_exact_size(vec2(18.0, 20.0), Sense::hover());
                                    icons::help_circle(ui.painter(), r.shrink(1.0), t.warning);
                                    ui.vertical(|ui| {
                                        ui.add(egui::Label::new(RichText::new(format!("{} asks: {}", v.companion.name, q.title)).color(t.text_strong)).wrap());
                                        let body = crate::routines::preview(&q.body, 200);
                                        if !body.is_empty() {
                                            ui.add(egui::Label::new(RichText::new(body).size(t.text_size(12.5)).color(t.text_dim)).wrap());
                                        }
                                    });
                                });
                            },
                            |ui| {
                                if btn(ui, t, "Not now", Look::Quiet).on_hover_text("It stays in your chat with it").clicked() {
                                    return Some(false);
                                }
                                btn(ui, t, "Answer", Look::Primary).on_hover_text("In your chat with it").clicked().then_some(true)
                            },
                        );
                        match picked {
                            Some(true) => {
                                self.dismiss(id, q.at);
                                action = Some(Action::Talk(id.clone()));
                            }
                            Some(false) => self.dismiss(id, q.at),
                            None => {}
                        }
                    });
                    if i < n {
                        ui.add_space(10.0);
                    }
                }
            });
        action
    }

    // ---- a companion's page ------------------------------------------------------------------

    /// A companion's page: who it is, what it's doing now, the tabs and the tab in view.
    fn companion_page(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, id: &str) -> Option<Action> {
        let Some(v) = self.get(id).cloned() else {
            self.show_list();
            return None;
        };
        let mut action = None;
        if !ctx.narrow {
            crumbs(ui, t, &v.companion.name, self);
            ui.add_space(14.0);
        }
        action = self.head(ui, t, ctx, &v).or(action);
        ui.add_space(16.0);
        action = self.now_card(ui, t, ctx, &v).or(action);
        if self.offer_check_in.as_deref() == Some(id) && v.companion.awake {
            ui.add_space(10.0);
            egui::Frame::new().fill(crate::form::soft(t)).corner_radius(t.round(crate::form::CONTROL_R)).inner_margin(egui::Margin::symmetric(12, 8)).show(
                ui,
                |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("{} is ready: its computer and home chat are made.", v.companion.name)).color(t.text));
                        if btn(ui, t, "Check in now", Look::Primary).clicked() {
                            self.wake(id);
                        }
                        if btn(ui, t, "Later", Look::Quiet).clicked() {
                            self.offer_check_in = None;
                        }
                    });
                },
            );
        }
        ui.add_space(20.0);
        // The tabs: one row, the chosen one underlined on the line below them. On a phone
        // their short names, and the row scrolls sideways if it still doesn't fit (it never
        // wraps onto the underline).
        let mut picked = None;
        let row = |ui: &mut Ui, picked: &mut Option<Tab>| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = if ctx.narrow { 16.0 } else { 22.0 };
                for (tab, name) in Tab::ALL {
                    let on = self.tab == tab;
                    let name = if ctx.narrow { tab.short_name() } else { name };
                    if page_tab(ui, t, name, on).clicked() && !on {
                        *picked = Some(tab);
                    }
                }
            });
        };
        if ctx.narrow {
            egui::ScrollArea::horizontal()
                .id_salt(("companion-tabs", id))
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| row(ui, &mut picked));
        } else {
            row(ui, &mut picked);
        }
        if let Some(tab) = picked {
            self.tab = tab;
            if tab == Tab::Overview {
                self.ask_activity(id, None);
                if self.found_cap {
                    self.out.push(byob_protocol::ClientMsg::ListCompanionFound { id: id.to_owned() });
                }
            }
        }
        let (sep, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().hline(sep.x_range(), sep.center().y, Stroke::new(1.0, t.separator));
        ui.add_space(18.0);
        if self.draft.as_ref().is_none_or(|d| d.saved.id != id) {
            self.draft = Some(super::settings::Draft::of(&v.companion));
        }
        let tab_action = match self.tab {
            Tab::Overview => self.overview(ui, t, ctx, &v),
            Tab::Goals => {
                self.goals_tab(ui, t);
                None
            }
            Tab::Watches => watches_tab(ui, t, ctx, &v),
            Tab::Learned => learned_tab(ui, t, &v),
            Tab::Settings => {
                self.settings_tab(ui, t, ctx);
                None
            }
        };
        action.or(tab_action)
    }

    /// Its avatar, name and what it's for; Talk, Check in now, and a menu (Pause, Delete).
    fn head(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView) -> Option<Action> {
        let mut action = None;
        let id = v.companion.id.clone();
        // What it's for in a line of the user's words, not its persona's instructions (those
        // stay in Goals).
        let about = v.companion.line();
        let actions_w = if v.companion.awake { 250.0 } else { 150.0 };
        row(
            ui,
            ctx.narrow,
            actions_w,
            |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    avatar::face(ui, &v.companion.look, &v.companion.name, 60.0, Some(shown_status(v)));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.add(egui::Label::new(RichText::new(&v.companion.name).size(t.text_size(24.0)).strong().color(t.text_strong)).truncate());
                        if !about.is_empty() {
                            ui.add(egui::Label::new(RichText::new(&about).size(t.text_size(13.5)).color(t.text_dim)).truncate());
                        }
                    });
                });
            },
            |ui| {
                ui.add_space(14.0);
                let more = more_button(ui, t, &id).on_hover_text("Pause, delete");
                crate::menu::below_left(&more, t, 230.0).show(|ui| {
                    crate::menu::tighten(ui);
                    let (label, tip) = if v.companion.awake {
                        ("Pause", "No check-ins, watches or work of its own until you resume it")
                    } else {
                        ("Resume", "Its check-ins, watches and own work start again")
                    };
                    if crate::menu::item(ui, t, Some(if v.companion.awake { icons::stop } else { icons::play }), label, None).on_hover_text(tip).clicked() {
                        self.set_awake(&id, !v.companion.awake);
                        ui.close();
                    }
                    if crate::menu::item(ui, t, Some(icons::gear), "Settings", None).clicked() {
                        self.tab = Tab::Settings;
                        ui.close();
                    }
                    crate::menu::separator(ui, t);
                    if crate::menu::danger(ui, t, Some(icons::trash), &format!("Delete {}", v.companion.name), None).clicked() {
                        self.ask_delete(&id);
                        ui.close();
                    }
                });
                if v.companion.awake
                    && btn(ui, t, "Check in now", Look::Quiet).on_hover_text("It looks at its goals and watches now, in a new chat under it").clicked()
                {
                    self.wake(&id);
                }
                if btn(ui, t, "Talk", Look::Primary).on_hover_text("Your chat with it").clicked() {
                    action = Some(Action::Talk(id.clone()));
                }
            },
        );
        action
    }

    /// What it's doing now, in its own color: the line, what's next, its day; "Watch it
    /// work" while it works, Resume while paused.
    fn now_card(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView) -> Option<Action> {
        let mut action = None;
        let id = v.companion.id.clone();
        let waiting_on = self.waiting.iter().find(|w| w.companion == id).map(|w| w.title.clone());
        let title = v.state.chat.as_ref().and_then(|c| ctx.chat_titles.get(c)).map(String::as_str);
        // A question it asked is under Needs you, right below: not here too.
        let Live { tone, line, then } = live(v, ctx.now_ms, title, waiting_on.as_deref());
        let own = avatar::color(&v.companion.look, &v.companion.name);
        let (fill, edge) = now_colors(t, tone);
        egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0, edge))
            .corner_radius(t.round(crate::form::CARD_R))
            .inner_margin(egui::Margin { left: 16, right: 14, top: 14, bottom: 14 })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let picked = row(
                    ui,
                    ctx.narrow,
                    // Room for its one action, when it has one (its words take the rest).
                    match tone {
                        Tone::Paused => 110.0,
                        Tone::Working if v.state.chat.is_some() => 140.0,
                        _ => 0.0,
                    },
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (r, _) = ui.allocate_exact_size(vec2(10.0, 22.0), Sense::hover());
                            // Its own color is the dot while it rests: whose card this is, a small
                            // accent; working and waiting keep their colors.
                            match tone {
                                Tone::Resting | Tone::Quiet => {
                                    ui.painter().circle_filled(r.center(), 4.0, own);
                                }
                                Tone::Paused => {
                                    ui.painter().circle_filled(r.center(), 4.0, own.gamma_multiply(0.45));
                                }
                                _ => tone_dot(ui, ui.painter(), t, r.center(), tone),
                            }
                            let color = if matches!(tone, Tone::Working | Tone::Waiting) { tone_color(t, tone) } else { t.text_strong };
                            ui.add(egui::Label::new(RichText::new(&line).size(t.text_size(17.0)).strong().color(color)).wrap());
                        });
                        if !then.is_empty() {
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                ui.add_space(20.0);
                                ui.add(egui::Label::new(RichText::new(&then).size(t.text_size(13.5)).color(t.text_dim)).wrap());
                            });
                        }
                        // Its day, once it did something today (or what its budget allows, on a
                        // paid model).
                        if let Some(w) = v.work.as_ref().filter(|w| w.runs_today > 0 || w.tokens_today > 0 || w.held_today > 0 || w.run_budget.is_some()) {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.add_space(20.0);
                                ui.add(egui::Label::new(RichText::new(day_line(w)).size(t.text_size(12.0)).color(t.text_faint)).wrap());
                            });
                        }
                    },
                    |ui| match tone {
                        Tone::Paused => btn(ui, t, "Resume", Look::Primary).clicked().then_some(None),
                        Tone::Working => match v.state.chat.clone() {
                            Some(c) => btn(ui, t, "Watch it work", Look::Quiet).on_hover_text("The chat it works in now").clicked().then_some(Some(c)),
                            None => None,
                        },
                        _ => None,
                    },
                );
                match picked {
                    Some(Some(chat)) => action = Some(Action::OpenChat(chat)),
                    Some(None) => self.set_awake(&id, true),
                    None => {}
                }
            });
        action
    }

    /// Overview: what needs you, what it found, what it does next, everything it did.
    fn overview(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView) -> Option<Action> {
        let mut action = None;
        let id = v.companion.id.clone();
        let name = v.companion.name.clone();
        let rows: Vec<Waiting> = self.inbox().into_iter().filter(|w| w.companion == id).collect();
        let questions: Vec<(String, ActivityItem)> = self.questions(&id, ctx.now_ms).into_iter().map(|q| (id.clone(), q)).collect();
        if !rows.is_empty() || !questions.is_empty() {
            heading(ui, t, words::NEEDS_YOU, Some(rows.len() + questions.len()));
            action = self.needs_you(ui, t, ctx, &rows, &questions, false).or(action);
            ui.add_space(28.0);
        }
        heading(ui, t, words::FOUND, None);
        action = self.found_list(ui, t, ctx, v).or(action);
        ui.add_space(28.0);
        action = self.up_next(ui, t, ctx, v).or(action);
        ui.add_space(28.0);
        // Everything it did, folded.
        let title = super::activity::history_title(&name);
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, t.round(8.0), crate::form::row_hover(t));
        }
        let chevron = Rect::from_center_size(pos2(r.left() + 10.0, r.center().y), vec2(10.0, 10.0));
        if self.history_open {
            icons::chevron_down(ui.painter(), chevron, t.text_dim);
        } else {
            icons::chevron_right(ui.painter(), chevron, t.text_dim);
        }
        let g = ui.painter().layout_no_wrap(title, egui::FontId::proportional(t.text_size(14.0)), t.text_dim);
        ui.painter().galley(pos2(r.left() + 24.0, r.center().y - g.size().y / 2.0), g, t.text_dim);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.history_open = !self.history_open;
        }
        if self.history_open {
            ui.add_space(6.0);
            action = self.history(ui, t, &id, &name, ctx.now_ms).or(action);
        }
        action
    }

    /// What it posted for you, newest first: four, then Show all; thumbs and Open.
    fn found_list(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView) -> Option<Action> {
        let mut action = None;
        let id = v.companion.id.clone();
        // A question still waiting for you is under Needs you, not here too.
        let open: Vec<i64> = self.questions(&id, ctx.now_ms).iter().map(|q| q.at).collect();
        let items: Vec<ActivityItem> = self.found(&id).into_iter().filter(|i| !(i.kind == "question" && open.contains(&i.at))).collect();
        if items.is_empty() {
            super::settings::note(ui, t, &format!("Nothing yet. What {} finds worth telling you shows up here and in your chat with it.", v.companion.name));
            return None;
        }
        let all = ui.ctx().data(|d| d.get_temp::<bool>(egui::Id::unique(("found-all", &id)))).unwrap_or(false);
        let shown = if all { items.len() } else { items.len().min(4) };
        for (n, item) in items.iter().take(shown).enumerate() {
            ui.push_id(("found", n), |ui| {
                egui::Frame::new()
                    .fill(crate::form::card_fill(t))
                    .stroke(Stroke::new(1.0, crate::form::card_edge(t)))
                    .corner_radius(t.round(crate::form::CARD_R))
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let (kind, loud) = found_kind(&item.kind);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(kind).size(t.text_size(12.0)).strong().color(if loud { t.warning } else { t.accent }));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(crate::routines::when_ms(item.at, ctx.now_ms)).size(t.text_size(12.0)).color(t.text_faint));
                            });
                        });
                        ui.add_space(2.0);
                        let title = if item.title.is_empty() { kind.to_owned() } else { item.title.clone() };
                        ui.add(egui::Label::new(RichText::new(title).size(t.text_size(15.0)).strong().color(t.text_strong)).wrap());
                        let body = crate::routines::preview(&item.body, 280);
                        if !body.is_empty() {
                            ui.add_space(2.0);
                            ui.add(egui::Label::new(RichText::new(body).size(t.text_size(13.5)).color(t.text)).wrap());
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if let (true, Some(chat), Some(entry)) = (ctx.feedback, item.chat.clone(), item.entry) {
                                self.thumbs(ui, t, &chat, entry, item.feedback.as_deref());
                                ui.add_space(8.0);
                            }
                            if let Some(chat) = item.chat.clone()
                                && link(ui, t, "Open in chat").clicked()
                            {
                                action = Some(Action::OpenChat(chat));
                            }
                        });
                    });
            });
            ui.add_space(8.0);
        }
        if items.len() > 4 {
            let label = if all { "Show fewer".to_owned() } else { format!("Show all {}", items.len()) };
            if link(ui, t, &label).clicked() {
                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("found-all", &id)), !all));
            }
        }
        action
    }

    /// Thumbs up and down on what it found (`Feedback` on its message in your chat); `kept`:
    /// the thumb the engine says it has (given here or in the chat).
    fn thumbs(&mut self, ui: &mut Ui, t: &Tokens, chat: &str, entry: u64, kept: Option<&str>) {
        use egui_phosphor::regular;
        let key = egui::Id::unique(("found-thumb", chat, entry));
        let given: Option<String> = ui.ctx().data(|d| d.get_temp(key)).or_else(|| kept.map(str::to_owned));
        for (signal, glyph, tip) in [("up", regular::THUMBS_UP, "Good: more like this"), ("down", regular::THUMBS_DOWN, "Not useful: it learns from this")] {
            let on = given.as_deref() == Some(signal);
            let (r, resp) = ui.allocate_exact_size(vec2(26.0, 24.0), Sense::click());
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
                ui.ctx().data_mut(|d| d.insert_temp(key, signal.to_owned()));
                self.out.push(byob_protocol::ClientMsg::Feedback { chat: chat.to_owned(), entry, signal: signal.to_owned(), text: String::new() });
            }
        }
    }

    /// What it does next: its open agenda (what it works on first), with why, what it found
    /// so far, Done and Not interested; done and dropped ones folded, with Open again.
    fn up_next(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView) -> Option<Action> {
        let id = v.companion.id.clone();
        let mut open_chat = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(words::UP_NEXT).size(t.text_size(16.0)).strong().color(t.text_strong));
            if let Some(w) = &v.work {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if link(ui, t, w.pace.label()).on_hover_text("How often it works on its own: change it in Settings").clicked() {
                        self.tab = Tab::Settings;
                    }
                });
            }
        });
        ui.add_space(8.0);
        if v.work.is_none() {
            super::settings::note(ui, t, "This byob doesn't run work of its own between check-ins.");
            return None;
        }
        let (open, closed): (Vec<&AgendaItem>, Vec<&AgendaItem>) = v.agenda.iter().partition(|i| i.status.open());
        if open.is_empty() {
            let name = &v.companion.name;
            let note = match v.work.as_ref().map(|w| w.pace) {
                Some(byob_protocol::companions::Pace::CheckIns | byob_protocol::companions::Pace::Other) => {
                    format!("Nothing planned: {name} only does its check-ins and watches, and what you ask. Let it work on its own in Settings.")
                }
                _ if v.companion.active_goals().next().is_none() => format!("Nothing planned yet. Give {name} a goal and it plans its next steps from it."),
                _ => format!("Nothing planned yet. {name} plans its next steps from its goals when it next works."),
            };
            super::settings::note(ui, t, &note);
        }
        let mut set = None;
        let mut ordered = open.clone();
        ordered.sort_by_key(|i| i.status != AgendaStatus::Doing);
        for (n, i) in ordered.iter().enumerate() {
            ui.push_id(("agenda", &i.id), |ui| {
                let picked = row(
                    ui,
                    ctx.narrow,
                    190.0,
                    |ui| {
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (r, _) = ui.allocate_exact_size(vec2(14.0, 20.0), Sense::hover());
                            let c = r.center();
                            if i.status == AgendaStatus::Doing {
                                tone_dot(ui, ui.painter(), t, c, Tone::Working);
                            } else {
                                ui.painter().circle_stroke(c, 5.0, Stroke::new(1.5, t.text_faint));
                            }
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                // Paused partway through it: it isn't working on it now.
                                let title = match i.status {
                                    AgendaStatus::Doing if v.companion.awake => format!("{} (working on it)", i.title),
                                    AgendaStatus::Doing => format!("{} (started)", i.title),
                                    _ => i.title.clone(),
                                };
                                ui.add(egui::Label::new(RichText::new(title).color(t.text_strong)).wrap());
                                // Why, in its words without ids; then where it came from: the
                                // goal by its words, the chat by its title (a link).
                                let (why, named_goals, named_chats) = plain_why(&i.why, &v.companion.goals, &ctx.chat_titles);
                                if !why.is_empty() {
                                    ui.add(egui::Label::new(RichText::new(crate::routines::short(&why, 220)).size(t.text_size(12.5)).color(t.text_dim)).wrap());
                                }
                                let goal = named_goals.first().and_then(|g| v.companion.goals.iter().find(|x| x.id == *g));
                                let chat = i.chat.clone().or_else(|| named_chats.first().cloned());
                                if goal.is_some() || chat.is_some() || from_words(&i.from).is_some() {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let small = |s: &str| RichText::new(s.to_owned()).size(t.text_size(12.0)).color(t.text_faint);
                                        let mut said = false;
                                        if let Some(g) = goal {
                                            ui.label(small("For your goal"));
                                            ui.add(
                                                egui::Label::new(small(&format!(
                                                    "\u{201c}{}\u{201d}",
                                                    crate::routines::short(&byob_types::companion::to_you(g.text.trim()), 34)
                                                )))
                                                .truncate(),
                                            )
                                            .on_hover_text(byob_types::companion::to_you(g.text.trim()));
                                            said = true;
                                        }
                                        if let Some(c) = &chat {
                                            if said {
                                                ui.label(small("·"));
                                            }
                                            let title = ctx.chat_titles.get(c).map(|t| crate::routines::short(t.trim(), 48));
                                            ui.label(small(if title.is_some() { "From your chat" } else { "From a chat of yours:" }));
                                            if small_link(ui, t, title.as_deref().unwrap_or("open it")).on_hover_text("Open that chat").clicked() {
                                                open_chat = Some(c.clone());
                                            }
                                            said = true;
                                        }
                                        if !said && let Some(w) = from_words(&i.from) {
                                            ui.label(small(w));
                                        }
                                    });
                                }
                                if !i.findings.trim().is_empty() {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("So far: {}", crate::routines::preview(&i.findings, 220)))
                                                .size(t.text_size(12.5))
                                                .color(t.text),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                        });
                    },
                    |ui| {
                        let mut picked = None;
                        if btn(ui, t, "Not interested", Look::Quiet).on_hover_text("It drops this and won't work on it").clicked() {
                            picked = Some(AgendaStatus::Dropped);
                        }
                        if btn(ui, t, "Done", Look::Quiet).on_hover_text("Nothing more to do here").clicked() {
                            picked = Some(AgendaStatus::Done);
                        }
                        picked
                    },
                );
                if let Some(s) = picked {
                    set = Some((i.id.clone(), s));
                }
            });
            if n + 1 < ordered.len() {
                ui.add_space(12.0);
            }
        }
        if !closed.is_empty() {
            ui.add_space(12.0);
            let label = format!("{} done lately ({})", if self.done_open { "Hide" } else { "Show" }, closed.len());
            if link(ui, t, &label).clicked() {
                self.done_open = !self.done_open;
            }
            if self.done_open {
                ui.add_space(6.0);
                for i in &closed {
                    ui.push_id(("closed", &i.id), |ui| {
                        let again = row(
                            ui,
                            ctx.narrow,
                            110.0,
                            |ui| {
                                let how = if i.status == AgendaStatus::Done { "Done" } else { "Dropped" };
                                ui.add(egui::Label::new(RichText::new(format!("{how}: {}", i.title)).color(t.text_dim)).wrap());
                            },
                            |ui| btn(ui, t, "Open again", Look::Quiet).on_hover_text("It works on this again").clicked(),
                        );
                        if again {
                            set = Some((i.id.clone(), AgendaStatus::Open));
                        }
                    });
                    ui.add_space(4.0);
                }
            }
        }
        if let Some((item, status)) = set {
            self.set_agenda(&id, &item, status);
        }
        open_chat.map(Action::OpenChat)
    }
}

/// One of a companion page's tabs: its name, and under it (on the line below the row) the
/// accent when it's the one in view.
fn page_tab(ui: &mut Ui, t: &Tokens, name: &str, on: bool) -> egui::Response {
    let font = egui::FontId::proportional(t.text_size(14.0));
    let g = ui.painter().layout_no_wrap(name.to_owned(), font, t.text);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x, g.size().y + 12.0), Sense::click());
    let color = if on {
        t.text_strong
    } else if resp.hovered() {
        t.text
    } else {
        t.text_dim
    };
    if ui.is_rect_visible(r) {
        ui.painter().galley_with_override_text_color(pos2(r.left(), r.top() + 2.0), g, color);
        if on {
            ui.painter().hline(r.x_range(), r.bottom() - 1.0, Stroke::new(2.0, t.accent));
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The fill and edge of the card saying what it's doing now: neutral glass whatever its
/// color (a red or orange one read as an error banner); the attention color only while it
/// waits for you.
fn now_colors(t: &Tokens, tone: Tone) -> (Color32, Color32) {
    let edge = if tone == Tone::Waiting { crate::theme::mix(crate::form::card_edge(t), t.warning, 0.5) } else { crate::form::card_edge(t) };
    (crate::form::card_fill(t), edge)
}

/// "Wren and Ada", "Wren, Ada and Robin".
fn people_words(people: &[(byob_protocol::companions::Look, String, CompanionStatus)]) -> String {
    let names: Vec<&str> = people.iter().map(|p| p.1.as_str()).collect();
    match names.as_slice() {
        [] => "Nobody".into(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Its day in a line: runs and tokens (of its budget on a paid endpoint), what it kept to
/// itself.
pub fn day_line(w: &byob_protocol::companions::WorkState) -> String {
    let runs = match w.run_budget {
        Some(b) => format!("{} of {b} runs", w.runs_today),
        None => format!("{} {}", w.runs_today, if w.runs_today == 1 { "run" } else { "runs" }),
    };
    let tokens = |n: u64| {
        if n >= 1_000_000 {
            format!("{:.1}M", n as f64 / 1e6)
        } else if n >= 1000 {
            format!("{}K", n / 1000)
        } else {
            n.to_string()
        }
    };
    let used = match w.token_budget {
        Some(b) => format!("{} of {} tokens", tokens(w.tokens_today), tokens(b)),
        None => format!("{} tokens", tokens(w.tokens_today)),
    };
    let mut out = format!("Last 24 hours: {runs}, {used}");
    if w.held_today > 0 {
        out.push_str(&format!(", {} kept to itself after a second look", w.held_today));
    }
    if w.free {
        out.push_str("; its model costs nothing per use");
    }
    out
}

/// The Watches tab: its routines (each opens in the routines editor) and Add watch.
fn watches_tab(ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView) -> Option<Action> {
    let mut action = None;
    super::settings::note(
        ui,
        t,
        &format!(
            "Things {} looks at on a schedule or when a plugin says so. What a watch finds goes into its next digest, or tells you at once when it's urgent.",
            v.companion.name
        ),
    );
    ui.add_space(10.0);
    let own = watches(&ctx.routines, &v.companion.id);
    for w in &own {
        ui.push_id(("watch", &w.routine.id), |ui| {
            let width = ui.available_width();
            let (rect, resp) = ui.allocate_exact_size(vec2(width, 52.0), Sense::click());
            let p = ui.painter();
            if resp.hovered() {
                p.rect_filled(rect, t.round(8.0), crate::form::row_hover(t));
            }
            icons::repeat(
                p,
                Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(16.0, 16.0)),
                if w.routine.enabled { t.text_dim } else { t.text_faint },
            );
            let name = p.layout_no_wrap(w.routine.name.clone(), egui::TextStyle::Body.resolve(ui.style()), t.text_strong);
            let nh = name.size().y;
            p.galley(pos2(rect.left() + 40.0, rect.top() + 8.0), name, t.text_strong);
            let when = if w.routine.enabled { crate::routines::when_line(w) } else { "Off".to_owned() };
            let (_, lead, rest) = crate::routines::last_run_words(t, w.last_run.as_ref());
            let sub = format!("{when}; {}", if lead.is_empty() { rest } else { format!("{lead} {rest}") });
            let mut job = egui::text::LayoutJob::simple_singleline(sub, egui::FontId::proportional(t.text_size(12.5)), t.text_faint);
            job.wrap = egui::text::TextWrapping::truncate_at_width((width - 60.0).max(40.0));
            p.galley(pos2(rect.left() + 40.0, rect.top() + 12.0 + nh), p.layout_job(job), t.text_faint);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Change it, see its runs").clicked() {
                action = Some(Action::OpenRoutine(w.routine.id.clone()));
            }
        });
    }
    if own.is_empty() {
        super::settings::note(ui, t, "No watches yet.");
    }
    ui.add_space(10.0);
    if crate::form::button(ui, t, "Add watch", true).on_hover_text("Something it looks at on a schedule").clicked() {
        action = Some(Action::NewWatch(v.companion.id.clone()));
    }
    action
}

/// What it has learned: its notes, in its memory (opened beside its home chat).
fn learned_tab(ui: &mut Ui, t: &Tokens, v: &CompanionView) -> Option<Action> {
    let name = &v.companion.name;
    ui.add(
        egui::Label::new(
            RichText::new(format!(
                "What {name} has learned from your thumbs up and down, your edits and what you denied is kept as plain notes in its own memory. Read them, change them or make it forget. Notes never change what it may do."
            ))
            .color(t.text_dim),
        )
        .wrap(),
    );
    ui.add_space(12.0);
    let mut action = None;
    if crate::workspace::dialog_button(ui, t, &format!("What {name} has learned"), true, v.companion.home.is_some(), 34.0)
        .on_hover_text("Its memory, beside its home chat")
        .clicked()
    {
        action = Some(Action::Learned(v.companion.id.clone()));
    }
    action
}

/// "Companions › name" (a click on Companions goes back to the list).
fn crumbs(ui: &mut Ui, t: &Tokens, title: &str, this: &mut Companions) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let back = ui.add(egui::Label::new(RichText::new(words::TITLE_MANY).color(t.text_dim)).sense(Sense::click()));
        if back.hovered() {
            ui.painter().hline(back.rect.x_range(), back.rect.bottom(), Stroke::new(1.0, t.text_dim));
        }
        if back.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("All {}", words::MANY)).clicked() {
            this.show_list();
        }
        ui.label(RichText::new("›").color(t.text_faint));
        ui.add(egui::Label::new(RichText::new(title).color(t.text_strong).size(t.text_size(15.0))).truncate());
    });
}

/// "← back to": the narrow layout's way back. True when clicked.
fn back_button(ui: &mut Ui, t: &Tokens, to: &str) -> bool {
    let text = format!("← {to}");
    let r = ui.add(egui::Label::new(RichText::new(text).color(t.text_dim).size(t.text_size(15.0))).sense(Sense::click()));
    ui.add_space(8.0);
    r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: Up next showed the ids models write ("g1; … From chat c1a24a908dbf0").
    #[test]
    fn whys_lose_their_ids() {
        use byob_protocol::companions::Goal;
        let goals = vec![
            Goal { id: "g1".into(), text: "Find two or three good 8x10 shed kits".into(), ..Goal::default() },
            Goal { id: "g2".into(), text: "Keep my running plan on track".into(), ..Goal::default() },
        ];
        let titles = BTreeMap::from([("c1a24a908dbf0".to_owned(), "Small shed foundation".to_owned())]);
        let (why, g, c) = plain_why("g1: current shortlist has only two dependable options. From chat c1a24a908dbf0.", &goals, &titles);
        assert_eq!(why, "Current shortlist has only two dependable options.");
        assert_eq!((g, c), (vec!["g1".to_owned()], vec!["c1a24a908dbf0".to_owned()]));
        let (why, g, _) = plain_why("g1, shed shortlist: two earlier reports conflict; see the notes in c1a24a908dbf0.", &goals, &titles);
        assert_eq!((why.as_str(), g.len()), ("Shed shortlist: two earlier reports conflict", 1));
        let (why, g, _) = plain_why("Compare it with g2 and the notes in c1a24a908dbf0.", &goals, &titles);
        assert_eq!(why, "Compare it with \u{201c}Keep my running plan on track\u{201d} and the notes in \u{201c}Small shed foundation\u{201d}.");
        assert_eq!(g, ["g2"]);
        // As hy4-flash wrote them in the acceptance run.
        let (why, _, c) = plain_why("g1, the user's main ask; from chat c1a24a908dbf0 (shed foundations) and c1a24a90d4a02 (companion goals)", &goals, &titles);
        assert_eq!((why.as_str(), c.len()), ("Your main ask", 2));
        let (why, _, _) = plain_why("g1; a keepable result the user can open and export, from chat c1a24a908dbf0", &goals, &titles);
        assert_eq!(why, "A keepable result you can open and export");
        let (why, _, c) =
            plain_why("g2; keeps future check-ins aligned with the staged buildup from chat c1a24a90a33b1 (knee plan) and c1a24a908dbf0.", &goals, &titles);
        assert_eq!((why.as_str(), c.len()), ("Keeps future check-ins aligned with the staged buildup.", 2));
        let (why, g, _) = plain_why("Goal g1 (shed kits under $1,500 total) — currently only one clear fit.", &goals, &titles);
        assert_eq!((why.as_str(), g.len()), ("Currently only one clear fit.", 1));
        let (why, g, _) = plain_why("Goals g1 and g2: both need it.", &goals, &titles);
        assert_eq!((why.as_str(), g.len()), ("Both need it.", 2));
        let (why, _, c) = plain_why("Asked about in c0123456789ab.", &goals, &BTreeMap::new());
        assert_eq!((why.as_str(), c.len()), ("Asked about in a chat of yours.", 1), "an unknown chat isn't shown by id either");
        assert_eq!(plain_why("You want a shed by spring", &goals, &titles).0, "You want a shed by spring", "plain words stay");
        assert_eq!(plain_why("g9 isn't one of its goals", &goals, &titles).0, "g9 isn't one of its goals", "only its goals' ids are taken for goals");
    }

    /// Regression: the card of what it's doing now was tinted with its own color (Juniper's
    /// red read as an error banner). Neutral glass now; the attention color only while it
    /// waits for you.
    #[test]
    fn the_now_card_is_neutral_glass() {
        for t in [Tokens::dark(), Tokens::light()] {
            for tone in [Tone::Working, Tone::Resting, Tone::Paused, Tone::Quiet] {
                assert_eq!(now_colors(&t, tone), (crate::form::card_fill(&t), crate::form::card_edge(&t)), "{tone:?}");
            }
            assert_ne!(now_colors(&t, Tone::Waiting).1, crate::form::card_edge(&t));
        }
    }

    #[test]
    fn rooms_name_their_members() {
        let p = |n: &str| (byob_protocol::companions::Look::default(), n.to_owned(), CompanionStatus::Idle);
        assert_eq!(people_words(&[p("Wren")]), "Wren");
        assert_eq!(people_words(&[p("Wren"), p("Ada"), p("Robin")]), "Wren, Ada and Robin");
    }
}
