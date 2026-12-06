//! The Companions page: the list ("Waiting for you" on top, a card each, rooms) and a
//! companion's page (header with Talk, Check in now and Pause; tabs Activity, Its work,
//! Goals, Watches, What it has learned, Settings). On a phone it is a full-screen page with a back
//! button. Its work: what it works on now and why it rests, its day, and its agenda (Done,
//! Drop, Open again).

use std::collections::BTreeMap;

use byob_protocol::companions::{CompanionView, MAX_COMPANIONS, words};
use byob_protocol::routines::RoutineView;
use egui::{Rect, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::{Action, Companions, Tab, View, avatar, shown_status, status_line};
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
    /// A phone-sized window.
    pub narrow: bool,
}

/// Its watches: the routines it owns.
pub fn watches<'a>(routines: &'a [RoutineView], id: &str) -> Vec<&'a RoutineView> {
    routines.iter().filter(|v| v.routine.companion.as_deref() == Some(id)).collect()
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
        let page_w = (ui.available_width() - if ctx.narrow { 24.0 } else { 64.0 }).clamp(240.0, 880.0);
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

    /// The list: title and New, Waiting for you, the companions, rooms.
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
                let b = crate::workspace::dialog_button(ui, t, &format!("New {}", words::ONE), true, room, 36.0);
                let tip = if room { "Name it, give it a look and goals" } else { "That's as many as byob keeps" };
                if b.on_hover_text(tip).clicked() {
                    self.start_new();
                }
            });
        });
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Named helpers that keep working toward goals you give them while byob runs. On their own they only read unless you allowed more; anything else waits for you.",
                )
                .size(t.text_size(13.0))
                .color(t.text_dim),
            )
            .wrap(),
        );
        ui.add_space(16.0);
        let inbox = self.inbox();
        if !inbox.is_empty() {
            action = self.inbox_card(ui, t, &inbox).or(action);
            ui.add_space(16.0);
        }
        if self.items.is_empty() {
            self.empty_list(ui, t);
        } else {
            for v in self.items.clone() {
                action = self.card(ui, t, ctx, &v).or(action);
                ui.add_space(8.0);
            }
        }
        if ctx.rooms {
            ui.add_space(18.0);
            action = self.rooms_section(ui, t).or(action);
        }
        action
    }

    /// No companions yet: what they are, and New.
    fn empty_list(&mut self, ui: &mut Ui, t: &Tokens) {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| {
            let r = Rect::from_center_size(pos2(ui.max_rect().center().x, ui.cursor().top() + 22.0), vec2(44.0, 44.0));
            avatar::paint(ui.painter(), r, &byob_protocol::companions::Look::default(), "byob", None, t.accent, t.warning, 0.0);
            ui.add_space(52.0);
            ui.label(RichText::new(format!("No {} yet", words::MANY)).size(t.text_size(17.0)).color(t.text_strong));
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "A {} keeps an eye on things for you (your mail, a reading list, the overnight tests), checks in every morning and tells you what matters.",
                        words::ONE
                    ))
                    .color(t.text_dim),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            ui.label(RichText::new(format!("Make one here, or ask in any chat: \u{201c}make me a {} that watches the garden club mail\u{201d}", words::ONE)).color(t.text_faint));
        });
    }

    /// "Waiting for you": a row per step, avatar, its title and Open.
    fn inbox_card(&mut self, ui: &mut Ui, t: &Tokens, rows: &[super::Waiting]) -> Option<Action> {
        let mut action = None;
        let fill = crate::theme::mix(crate::form::card_fill(t), t.warning, if t.dark { 0.1 } else { 0.07 });
        egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0, crate::theme::mix(t.border, t.warning, 0.4)))
            .corner_radius(t.round(crate::form::CARD_R))
            .inner_margin(egui::Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Waiting for you").strong().color(t.text_strong));
                ui.add_space(6.0);
                for (i, w) in rows.iter().enumerate() {
                    let Some(v) = self.get(&w.companion).cloned() else { continue };
                    ui.push_id(("waiting", i), |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            avatar::avatar(ui, &v.companion.look, &v.companion.name, 24.0, Some(byob_protocol::companions::CompanionStatus::Waiting));
                            ui.label(RichText::new(&v.companion.name).strong().color(t.text_strong));
                            let room = (ui.available_width() - 90.0).max(60.0);
                            ui.add_sized(vec2(room, 20.0), egui::Label::new(RichText::new(crate::routines::short(&w.title, 140)).color(t.text)).truncate());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let target = w.chat.clone().or_else(|| v.companion.home.clone());
                                if crate::form::button(ui, t, "Open", target.is_some()).on_hover_text("Answer it in its chat").clicked()
                                    && let Some(c) = target
                                {
                                    action = Some(Action::OpenChat(c));
                                }
                            });
                        });
                    });
                }
            });
        action
    }

    /// A companion's card: avatar, name, status line; Talk and Check in now.
    fn card(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView) -> Option<Action> {
        let id = v.companion.id.clone();
        let mut action = None;
        let width = ui.available_width();
        let compact = width < 520.0;
        let h = if compact { 108.0 } else { 76.0 };
        let (rect, resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
        let p = ui.painter().clone();
        let fill = if resp.hovered() { crate::theme::mix(crate::form::card_fill(t), t.text_strong, 0.03) } else { crate::form::card_fill(t) };
        p.rect(rect, t.round(crate::form::CARD_R), fill, Stroke::new(1.0, crate::form::card_edge(t)), egui::StrokeKind::Inside);
        let status = shown_status(v);
        let av = Rect::from_min_size(pos2(rect.left() + 14.0, rect.top() + 14.0), vec2(48.0, 48.0));
        avatar::paint(&p, av, &v.companion.look, &v.companion.name, Some(status), t.accent, t.warning, ui.input(|i| i.time));
        if status == byob_protocol::companions::CompanionStatus::Working {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
        let x = av.right() + 14.0;
        let room = if compact { rect.right() - x - 12.0 } else { rect.right() - x - 250.0 };
        let name = p.layout_job({
            let mut j = egui::text::LayoutJob::simple_singleline(v.companion.name.clone(), egui::FontId::proportional(t.text_size(16.0)), t.text_strong);
            j.wrap = egui::text::TextWrapping::truncate_at_width(room.max(40.0));
            j
        });
        let title = v.state.chat.as_ref().and_then(|c| ctx.chat_titles.get(c)).map(String::as_str);
        let line = status_line(v, ctx.now_ms, title);
        let color = match status {
            byob_protocol::companions::CompanionStatus::Waiting => t.warning,
            byob_protocol::companions::CompanionStatus::Working => t.accent,
            _ => t.text_dim,
        };
        let sub = p.layout_job({
            let mut j = egui::text::LayoutJob::simple_singleline(line, egui::FontId::proportional(t.text_size(13.0)), color);
            j.wrap = egui::text::TextWrapping::truncate_at_width(room.max(40.0));
            j
        });
        let nh = name.size().y;
        p.galley(pos2(x, rect.top() + 18.0), name, t.text_strong);
        p.galley(pos2(x, rect.top() + 22.0 + nh), sub, color);
        if self.unseen.contains(&id) {
            p.circle_filled(pos2(av.right() - 2.0, av.top() + 4.0), 4.5, t.accent);
        }
        // The buttons: at the right, or under the name on a phone.
        let buttons = if compact {
            Rect::from_min_max(pos2(x, rect.bottom() - 42.0), pos2(rect.right() - 12.0, rect.bottom() - 8.0))
        } else {
            Rect::from_min_max(pos2(rect.right() - 250.0, rect.center().y - 17.0), pos2(rect.right() - 14.0, rect.center().y + 17.0))
        };
        let layout = if compact { egui::Layout::left_to_right(egui::Align::Center) } else { egui::Layout::right_to_left(egui::Align::Center) };
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(buttons).layout(layout).id_salt(("companion-card", &id)));
        child.spacing_mut().item_spacing.x = 8.0;
        let (first, second) = if compact { ("Talk", "Check in now") } else { ("Check in now", "Talk") };
        // Paused, it doesn't check in: no Check in now (its page has Wake).
        for label in [first, second].into_iter().filter(|l| *l == "Talk" || v.companion.awake) {
            let primary = label == "Talk";
            let b = crate::workspace::dialog_button(&mut child, t, label, primary, true, 32.0);
            if b.clicked() {
                if label == "Talk" {
                    action = Some(Action::Talk(id.clone()));
                } else {
                    self.wake(&id);
                }
            }
        }
        if action.is_none() && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.open(&id);
        }
        action
    }

    /// Rooms, and New room.
    fn rooms_section(&mut self, ui: &mut Ui, t: &Tokens) -> Option<Action> {
        let mut action = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}s", words::TITLE_ROOM)).size(t.text_size(17.0)).strong().color(t.text_strong));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = !self.items.is_empty() && self.rooms.len() < byob_protocol::companions::MAX_ROOMS;
                if crate::form::button(ui, t, &format!("New {}", words::ROOM), ok).on_hover_text("Several of them and you in one chat").clicked() {
                    self.open_room(None);
                }
            });
        });
        ui.add_space(6.0);
        if self.rooms.is_empty() {
            super::settings::note(ui, t, &format!("Put several {} in one chat with you: @mention one, or the lead answers.", words::MANY));
            return None;
        }
        for r in self.rooms.clone() {
            ui.push_id(("room", &r.room.id), |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for m in &r.room.members {
                        if let Some(v) = self.get(m) {
                            avatar::avatar(ui, &v.companion.look, &v.companion.name, 22.0, None).on_hover_text(&v.companion.name);
                        }
                    }
                    ui.add_space(6.0);
                    let name = ui.add(egui::Label::new(RichText::new(&r.room.name).color(t.text_strong)).sense(Sense::click()));
                    if let Some(chat) = r.room.chat.clone()
                        && name.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Open its chat").clicked()
                    {
                        action = Some(Action::OpenChat(chat));
                    }
                    if r.busy {
                        ui.label(RichText::new("working").small().color(t.accent));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let e = ui.add(egui::Label::new(RichText::new("Edit members").small().color(t.text_dim).underline()).sense(Sense::click()));
                        if e.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.open_room(Some(&r.room.id));
                        }
                    });
                });
            });
            ui.add_space(6.0);
        }
        action
    }

    /// A companion's page: its header, tabs and the tab in view.
    fn companion_page(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, id: &str) -> Option<Action> {
        let Some(v) = self.get(id).cloned() else {
            self.show_list();
            return None;
        };
        let mut action = None;
        if !ctx.narrow {
            crumbs(ui, t, &v.companion.name, self);
            ui.add_space(10.0);
        }
        // The header.
        let status = shown_status(&v);
        let mut head = |ui: &mut Ui, this: &mut Self| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                avatar::avatar(ui, &v.companion.look, &v.companion.name, 56.0, Some(status));
                ui.vertical(|ui| {
                    ui.label(RichText::new(&v.companion.name).size(t.text_size(22.0)).strong().color(t.text_strong));
                    let title = v.state.chat.as_ref().and_then(|c| ctx.chat_titles.get(c)).map(String::as_str);
                    ui.label(RichText::new(status_line(&v, ctx.now_ms, title)).color(t.text_dim));
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if crate::workspace::dialog_button(ui, t, "Talk", true, true, 34.0).on_hover_text("Its home chat").clicked() {
                    action = Some(Action::Talk(v.companion.id.clone()));
                }
                if v.companion.awake
                    && crate::workspace::dialog_button(ui, t, "Check in now", false, true, 34.0)
                        .on_hover_text("It works on its own now, in a new chat under it")
                        .clicked()
                {
                    this.wake(&v.companion.id);
                }
                let (label, tip) = if v.companion.awake {
                    ("Pause", "No check-ins, watches or work of its own until you wake it")
                } else {
                    ("Wake", "Its check-ins, watches and own work start again")
                };
                if crate::form::button(ui, t, label, true).on_hover_text(tip).clicked() {
                    this.set_awake(&v.companion.id, !v.companion.awake);
                }
            });
        };
        head(ui, self);
        if self.offer_check_in.as_deref() == Some(id) && v.companion.awake {
            ui.add_space(10.0);
            egui::Frame::new().fill(crate::form::soft(t)).corner_radius(t.round(crate::form::CONTROL_R)).inner_margin(egui::Margin::symmetric(12, 8)).show(
                ui,
                |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("{} is ready: its computer and home chat are made.", v.companion.name)).color(t.text));
                        if crate::workspace::dialog_button(ui, t, "Check in now", true, true, 30.0).clicked() {
                            self.wake(id);
                        }
                        if crate::form::button(ui, t, "Later", true).clicked() {
                            self.offer_check_in = None;
                        }
                    });
                },
            );
        }
        ui.add_space(16.0);
        // The tabs.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 18.0;
            for (tab, name) in Tab::ALL {
                let on = self.tab == tab;
                let r = ui.add(egui::Label::new(RichText::new(name).color(if on { t.text_strong } else { t.text_dim })).sense(Sense::click()));
                if on {
                    ui.painter().hline(r.rect.x_range(), r.rect.bottom() + 3.0, Stroke::new(2.0, t.accent));
                }
                if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !on {
                    self.tab = tab;
                    if tab == Tab::Activity {
                        self.ask_activity(id, None);
                    }
                }
            }
        });
        ui.add_space(6.0);
        let (sep, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().hline(sep.x_range(), sep.center().y, Stroke::new(1.0, t.separator));
        ui.add_space(12.0);
        if self.draft.as_ref().is_none_or(|d| d.saved.id != id) {
            self.draft = Some(super::settings::Draft::of(&v.companion));
        }
        let tab_action = match self.tab {
            Tab::Activity => self.activity_tab(ui, t, id, ctx.now_ms),
            Tab::Work => {
                self.work_tab(ui, t, ctx, &v);
                None
            }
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
}

/// Its work's state in a line: "Working on: …", or why it isn't and when it may next.
pub fn work_line(w: &byob_protocol::companions::WorkState, now_ms: i64) -> String {
    if let Some(d) = &w.doing {
        return format!("Working on: {d}");
    }
    let next = w.next.filter(|at| *at > now_ms).map(|at| crate::routines::when_in_sentence(at, now_ms));
    match (w.note.as_str(), next) {
        ("", None) => "About to start on something".to_owned(),
        ("", Some(at)) | ("Resting", Some(at)) => format!("Resting; works again {at}"),
        (note, Some(at)) => format!("{note}; works again {at} at the earliest"),
        (note, None) => note.to_owned(),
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
        out.push_str(" · its model costs nothing per use");
    }
    out
}

impl Companions {
    /// Its work: what it works on, its day, its agenda.
    fn work_tab(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx, v: &CompanionView) {
        use byob_protocol::companions::AgendaStatus;
        let name = &v.companion.name;
        let Some(w) = &v.work else {
            super::settings::note(ui, t, "This byob doesn't run work of its own between check-ins.");
            return;
        };
        super::settings::note(
            ui,
            t,
            &format!(
                "Between your messages {name} works on an agenda of its own, from its goals, what it has learned and (if you let it) your recent chats. It tells you only what's worth it; the rest stays here."
            ),
        );
        ui.add_space(10.0);
        let line = if v.companion.awake { work_line(w, ctx.now_ms) } else { "Paused".to_owned() };
        ui.label(RichText::new(line).color(if w.doing.is_some() { t.accent } else { t.text }));
        ui.label(RichText::new(day_line(w)).small().color(t.text_dim));
        ui.label(RichText::new(format!("Pace: {} (change it in Settings)", w.pace.label())).small().color(t.text_faint));
        ui.add_space(14.0);
        super::settings::label(ui, t, "Its agenda");
        if v.agenda.is_empty() {
            super::settings::note(ui, t, "Nothing yet. It plans its first items when it next works.");
            return;
        }
        let mut set = None;
        for i in &v.agenda {
            ui.push_id(("agenda", &i.id), |ui| {
                egui::Frame::new()
                    .fill(crate::form::card_fill(t))
                    .stroke(Stroke::new(1.0, crate::form::card_edge(t)))
                    .corner_radius(t.round(8.0))
                    .inner_margin(10)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let open = matches!(i.status, AgendaStatus::Open | AgendaStatus::Doing);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let color = if open { t.text_strong } else { t.text_dim };
                            let room = (ui.available_width() - 190.0).max(80.0);
                            ui.add_sized(vec2(room, 20.0), egui::Label::new(RichText::new(&i.title).color(color)).truncate());
                            ui.label(RichText::new(i.status.label()).small().color(if i.status == AgendaStatus::Doing { t.accent } else { t.text_faint }));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if open {
                                    if crate::form::button(ui, t, "Drop", true).on_hover_text("It stops working on this").clicked() {
                                        set = Some((i.id.clone(), AgendaStatus::Dropped));
                                    }
                                    if crate::form::button(ui, t, "Done", true).on_hover_text("Nothing more to do here").clicked() {
                                        set = Some((i.id.clone(), AgendaStatus::Done));
                                    }
                                } else if crate::form::button(ui, t, "Open again", true).on_hover_text("It works on this again").clicked() {
                                    set = Some((i.id.clone(), AgendaStatus::Open));
                                }
                            });
                        });
                        if !i.why.is_empty() {
                            ui.add(egui::Label::new(RichText::new(format!("Why: {}", i.why)).small().color(t.text_dim)).wrap());
                        }
                        if !i.findings.is_empty() {
                            ui.add(egui::Label::new(RichText::new(format!("Found: {}", i.findings)).small().color(t.text)).wrap());
                        }
                    });
            });
            ui.add_space(6.0);
        }
        if let Some((item, status)) = set {
            self.set_agenda(&v.companion.id, &item, status);
        }
    }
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
            let sub = format!("{when} · {}", if lead.is_empty() { rest } else { format!("{lead} {rest}") });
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
