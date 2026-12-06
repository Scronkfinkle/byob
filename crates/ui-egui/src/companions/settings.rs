//! A companion's Goals and Settings tabs: one draft of the companion, saved together
//! (`SaveCompanion`). Goals: what it's for and its goals (text and status; its progress is
//! its own, shown read only). Settings: its model, its computer, what it may do alone (never
//! "Never ask") and its "Always" grants, its own work (pace, "Learn from my chats", its day's
//! budget on a paid endpoint), how it reaches you, quiet hours, its budget, Delete.

use byob_protocol::companions::{Companion, Goal, GoalStatus, MAX_GOALS, Pace, Quiet, words};
use byob_types::companion::{CHANNEL_DESKTOP, CHANNEL_PHONE, MAX_RUN_MINUTES, MAX_WAKES_PER_DAY, MAX_WORK_RUNS, MIN_RUN_MINUTES};
use byob_types::config::Approvals;
use egui::{RichText, Ui};

use super::Companions;
use super::page::PageCtx;
use crate::theme::Tokens;

/// What a companion may do on its own, as offered: never "Never ask".
pub const ALONE: [(Approvals, &str); 4] = [
    (Approvals::ReadOnly, "Read only: search, read the web, mail and files"),
    (Approvals::Ask, "Read; anything else waits for you"),
    (Approvals::AllowEdits, "Read, and change files on its computer"),
    (Approvals::AllowAll, "Work freely: anything but what always asks you"),
];

/// What waits for you at that setting.
pub fn alone_note(a: Approvals) -> &'static str {
    match a {
        Approvals::AllowAll => "Sending a message or email and spending money still wait for you. An approval nobody answers is denied after 12 hours.",
        _ => "Anything that writes, sends a message or email, or spends money waits for you. An approval nobody answers is denied after 12 hours.",
    }
}

/// The paces offered: the endpoint's default, or one chosen.
pub const PACES: [(Option<Pace>, &str); 4] = [
    (None, "Default for its model"),
    (Some(Pace::Always), "Always working"),
    (Some(Pace::Few), "A few times a day"),
    (Some(Pace::CheckIns), "Only check-ins and watches"),
];

/// Its own work's tokens a day on a paid endpoint, as offered.
pub const WORK_TOKENS: [(u64, &str); 6] = [
    (100_000, "100K tokens"),
    (300_000, "300K tokens"),
    (1_000_000, "1M tokens"),
    (3_000_000, "3M tokens"),
    (10_000_000, "10M tokens"),
    (50_000_000, "50M tokens"),
];

/// What its pace means, for the note under it (`free`: its model costs nothing per request).
pub fn pace_note(pace: Option<Pace>, free: bool) -> String {
    let default =
        if free { "Always working: its model runs here or on your network, so it costs nothing" } else { "A few times a day: its model bills per use" };
    match Pace::effective(pace, free) {
        _ if pace.is_none() => format!("Now: {default}."),
        Pace::Always if free => "Back to back, resting a couple of minutes between runs.".into(),
        Pace::Always => "Back to back with a rest between runs, within its budget for the day below.".into(),
        Pace::Few => "Every few hours, within its budget for the day.".into(),
        _ => "No work of its own: only its check-ins, its watches and what you hand it.".into(),
    }
}

/// What quiet hours do, under their switch.
pub const QUIET_NOTE: &str =
    "No work of its own then: its check-ins, watches and own work wait until they end, and so do its notifications. You can still talk to it.";

/// The goal statuses you can set.
const STATUSES: [(GoalStatus, &str); 3] = [(GoalStatus::Active, "Active"), (GoalStatus::Paused, "Paused"), (GoalStatus::Done, "Done")];

/// The companion page's form: the companion as saved, and the fields being changed.
#[derive(Debug, Clone)]
pub struct Draft {
    pub saved: Companion,
    pub tagline: String,
    pub about: String,
    pub goals: Vec<Goal>,
    pub model: Option<String>,
    pub unattended: Approvals,
    pub grants: Vec<String>,
    pub desktop: bool,
    pub phone: bool,
    pub quiet: bool,
    pub quiet_from: (u32, u32),
    pub quiet_to: (u32, u32),
    pub wakes: u32,
    pub minutes: u32,
    /// Its own work: pace (`None`: the endpoint's default), "Learn from my chats", and its
    /// day's runs and tokens on a paid endpoint.
    pub pace: Option<Pace>,
    pub learn_chats: bool,
    pub work_runs: u32,
    pub work_tokens: u64,
    /// Why Save didn't go.
    pub problem: Option<String>,
    /// Save was pressed: the engine's next different copy is the saved one.
    pub sent: bool,
}

fn hm(s: &str) -> Option<(u32, u32)> {
    let m = byob_types::companion::hh_mm(s)?;
    Some((m / 60, m % 60))
}

impl Draft {
    pub fn of(c: &Companion) -> Self {
        let q = c.quiet.clone().unwrap_or_default();
        Self {
            saved: c.clone(),
            tagline: c.tagline.clone(),
            about: c.about.clone(),
            goals: c.goals.clone(),
            model: c.model.clone(),
            unattended: c.unattended,
            grants: c.grants.clone(),
            desktop: c.reaches(CHANNEL_DESKTOP),
            phone: c.reaches(CHANNEL_PHONE),
            quiet: c.quiet.is_some(),
            quiet_from: hm(&q.from).unwrap_or((22, 0)),
            quiet_to: hm(&q.to).unwrap_or((7, 0)),
            wakes: c.budget.wakes_per_day,
            minutes: c.budget.run_minutes,
            pace: c.pace,
            learn_chats: c.learn_chats,
            work_runs: c.budget.work_runs,
            work_tokens: c.budget.work_tokens,
            problem: None,
            sent: false,
        }
    }

    /// The companion the form says, or what's wrong.
    pub fn companion(&self) -> Result<Companion, String> {
        let mut c = self.saved.clone();
        self.about.trim().clone_into(&mut c.about);
        self.tagline.trim().clone_into(&mut c.tagline);
        c.goals = self.goals.iter().filter(|g| !g.text.trim().is_empty()).cloned().collect();
        c.model.clone_from(&self.model);
        c.unattended = self.unattended;
        c.grants.clone_from(&self.grants);
        c.channels.retain(|ch| ch != CHANNEL_DESKTOP && ch != CHANNEL_PHONE);
        if self.desktop {
            c.channels.insert(0, CHANNEL_DESKTOP.to_owned());
        }
        if self.phone {
            c.channels.push(CHANNEL_PHONE.to_owned());
        }
        let keep_zone = self.saved.quiet.as_ref().and_then(|q| q.zone.clone());
        c.quiet = self.quiet.then(|| Quiet {
            from: format!("{:02}:{:02}", self.quiet_from.0, self.quiet_from.1),
            to: format!("{:02}:{:02}", self.quiet_to.0, self.quiet_to.1),
            zone: keep_zone,
        });
        c.budget.wakes_per_day = self.wakes;
        c.budget.run_minutes = self.minutes;
        c.pace = self.pace;
        c.learn_chats = self.learn_chats;
        c.budget.work_runs = self.work_runs;
        c.budget.work_tokens = self.work_tokens;
        // Untouched quiet hours stay word for word (a hand edit's "7:00" isn't "07:00").
        if self.saved.quiet.as_ref().is_some_and(|q| hm(&q.from) == Some(self.quiet_from) && hm(&q.to) == Some(self.quiet_to)) && self.quiet {
            c.quiet.clone_from(&self.saved.quiet);
        }
        c.validated()
    }

    /// The engine's copy changed while the form has changes of yours: what you didn't change
    /// follows the engine's (it was paused, got an "Always" grant, wrote its progress), what
    /// you changed stays.
    pub fn rebase(&mut self, latest: &Companion) {
        fn follow<T: PartialEq>(mine: &mut T, base: T, fresh: T) {
            if *mine == base {
                *mine = fresh;
            }
        }
        let base = Draft::of(&self.saved);
        let fresh = Draft::of(latest);
        let old = std::mem::replace(&mut self.saved, latest.clone());
        follow(&mut self.about, base.about, fresh.about);
        follow(&mut self.tagline, base.tagline, fresh.tagline);
        follow(&mut self.model, base.model, fresh.model);
        follow(&mut self.unattended, base.unattended, fresh.unattended);
        follow(&mut self.desktop, base.desktop, fresh.desktop);
        follow(&mut self.phone, base.phone, fresh.phone);
        follow(&mut self.quiet, base.quiet, fresh.quiet);
        follow(&mut self.quiet_from, base.quiet_from, fresh.quiet_from);
        follow(&mut self.quiet_to, base.quiet_to, fresh.quiet_to);
        follow(&mut self.wakes, base.wakes, fresh.wakes);
        follow(&mut self.minutes, base.minutes, fresh.minutes);
        follow(&mut self.pace, base.pace, fresh.pace);
        follow(&mut self.learn_chats, base.learn_chats, fresh.learn_chats);
        follow(&mut self.work_runs, base.work_runs, fresh.work_runs);
        follow(&mut self.work_tokens, base.work_tokens, fresh.work_tokens);
        // Grants it got or lost meanwhile; one you removed stays removed.
        for g in &latest.grants {
            if !old.grants.contains(g) && !self.grants.contains(g) {
                self.grants.push(g.clone());
            }
        }
        self.grants.retain(|g| latest.grants.contains(g) || !old.grants.contains(g));
        // Goals: its progress is its own; a text or status you didn't touch follows; a goal
        // it added comes in.
        for g in &mut self.goals {
            let (Some(was), Some(now)) =
                (old.goals.iter().find(|o| !g.id.is_empty() && o.id == g.id), latest.goals.iter().find(|n| !g.id.is_empty() && n.id == g.id))
            else {
                continue;
            };
            g.progress.clone_from(&now.progress);
            g.updated_at = now.updated_at;
            if g.text == was.text {
                g.text.clone_from(&now.text);
            }
            if g.status == was.status {
                g.status = now.status;
            }
        }
        for n in &latest.goals {
            if !old.goals.iter().any(|o| o.id == n.id) && !self.goals.iter().any(|g| g.id == n.id) {
                self.goals.push(n.clone());
            }
        }
    }

    /// The form differs from what's saved.
    pub fn changed(&self) -> bool {
        self.companion().map_or(true, |c| c != self.saved.clone().validated().unwrap_or_else(|_| self.saved.clone()))
    }
}

/// A small label above a field.
pub(super) fn label(ui: &mut Ui, t: &Tokens, text: &str) {
    ui.label(RichText::new(text).size(t.text_size(13.0)).color(t.text_dim));
    ui.add_space(4.0);
}

/// A note under a field.
pub(super) fn note(ui: &mut Ui, t: &Tokens, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).small().color(t.text_faint)).wrap());
}

/// A select listed by index. Returns the index picked this frame.
pub(super) fn pick(ui: &mut Ui, t: &Tokens, current: &str, choices: &[String], on: Option<usize>, min_w: f32) -> Option<usize> {
    let b = crate::form::pill(ui, t, min_w, None, current);
    let mut picked = None;
    crate::menu::below(&b, t, b.rect.width().max(200.0)).show(|ui| {
        crate::menu::tighten(ui);
        egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
            for (i, c) in choices.iter().enumerate() {
                if crate::menu::item(ui, t, None, c, (on == Some(i)).then_some("✓")).clicked() {
                    picked = Some(i);
                    ui.close();
                }
            }
        });
    });
    picked
}

/// A time of day picked every half hour.
pub(super) fn time_pick(ui: &mut Ui, t: &Tokens, at: &mut (u32, u32), id: &str) {
    let mut all: Vec<(u32, u32)> = (0..48).map(|i| (i / 2, (i % 2) * 30)).collect();
    if !all.contains(at) {
        all.push(*at);
        all.sort_unstable();
    }
    let names: Vec<String> = all.iter().map(|(h, m)| crate::routines::schedule::clock(*h, *m)).collect();
    let on = all.iter().position(|x| x == at);
    ui.push_id(id, |ui| {
        if let Some(i) = pick(ui, t, &crate::routines::schedule::clock(at.0, at.1), &names, on, 120.0)
            && let Some(v) = all.get(i)
        {
            *at = *v;
        }
    });
}

/// Save and Revert, while the form differs from what's saved; why Save didn't go.
fn save_row(ui: &mut Ui, t: &Tokens, d: &mut Draft, out: &mut Option<Companion>) {
    if !d.changed() {
        return;
    }
    ui.add_space(16.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if crate::workspace::dialog_button(ui, t, "Save", true, true, 34.0).clicked() {
            match d.companion() {
                Ok(c) => {
                    d.problem = None;
                    d.sent = true;
                    *out = Some(c);
                }
                Err(e) => d.problem = Some(e),
            }
        }
        if crate::form::button(ui, t, "Revert", true).on_hover_text("Back to what's saved").clicked() {
            *d = Draft::of(&d.saved);
        }
    });
    if let Some(p) = &d.problem {
        ui.label(RichText::new(p).color(t.danger));
    }
}

impl Companions {
    /// The Goals tab: what it's for, its goals (text, status, its progress), Add goal.
    pub(super) fn goals_tab(&mut self, ui: &mut Ui, t: &Tokens) {
        let Some(mut d) = self.draft.take() else { return };
        let mut save = None;
        label(ui, t, "What it's for, in a line");
        let derived = Companion { tagline: String::new(), about: d.about.clone(), goals: d.goals.clone(), ..d.saved.clone() }.line();
        let hint = if derived.is_empty() { "Keeps an eye on the garden club mail".to_owned() } else { derived };
        ui.add(
            egui::TextEdit::singleline(&mut d.tagline)
                .hint_text(hint)
                .char_limit(byob_types::companion::MAX_TAGLINE_CHARS)
                .desired_width(f32::INFINITY)
                .margin(egui::Margin::symmetric(10, 7)),
        );
        note(ui, t, "Shown under its name. Empty: made from what's below.");
        ui.add_space(14.0);
        label(ui, t, &format!("Who it is, what it does and how it talks ({} KB at most)", byob_types::companion::MAX_ABOUT_BYTES / 1024));
        ui.add(egui::TextEdit::multiline(&mut d.about).desired_rows(4).desired_width(f32::INFINITY).margin(egui::Margin::symmetric(10, 8)));
        ui.add_space(16.0);
        label(ui, t, "Goals");
        let mut gone = None;
        for (i, g) in d.goals.iter_mut().enumerate() {
            ui.push_id(("goal", i), |ui| {
                egui::Frame::new()
                    .fill(crate::form::card_fill(t))
                    .stroke(egui::Stroke::new(1.0, crate::form::card_edge(t)))
                    .corner_radius(t.round(8.0))
                    .inner_margin(10)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let w = (ui.available_width() - 220.0).max(120.0);
                            ui.add(egui::TextEdit::singleline(&mut g.text).desired_width(w).hint_text("A goal"));
                            crate::form::select(ui, t, &mut g.status, &STATUSES, None);
                            let x = ui.add(egui::Label::new(RichText::new("Remove").small().color(t.text_dim).underline()).sense(egui::Sense::click()));
                            if x.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                gone = Some(i);
                            }
                        });
                        if !g.progress.is_empty() {
                            ui.add_space(4.0);
                            ui.add(egui::Label::new(RichText::new(format!("Progress: {}", g.progress)).small().color(t.text_dim)).wrap())
                                .on_hover_text("In its own words; it updates this as it works");
                        }
                    });
            });
            ui.add_space(6.0);
        }
        if let Some(i) = gone {
            d.goals.remove(i);
        }
        if d.goals.is_empty() {
            note(ui, t, "No goals yet. Give it a few things to keep working toward.");
            ui.add_space(4.0);
        }
        if d.goals.len() < MAX_GOALS && crate::form::button(ui, t, "Add goal", true).clicked() {
            d.goals.push(Goal::default());
        }
        save_row(ui, t, &mut d, &mut save);
        self.draft = Some(d);
        if let Some(c) = save {
            self.save(c, None);
        }
    }

    /// The Settings tab.
    pub(super) fn settings_tab(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx) {
        let Some(mut d) = self.draft.take() else { return };
        let mut save = None;
        let id = d.saved.id.clone();
        // Its model.
        label(ui, t, "Model");
        let mut names = vec!["Its project's model".to_owned()];
        names.extend(ctx.models.iter().map(|(_, n)| n.clone()));
        let on = d.model.as_ref().and_then(|m| ctx.models.iter().position(|(id, _)| id == m)).map_or(0, |i| i + 1);
        let current = names.get(on).cloned().unwrap_or_else(|| d.model.clone().unwrap_or_default());
        if let Some(i) = pick(ui, t, &current, &names, Some(on), 240.0) {
            d.model = i.checked_sub(1).and_then(|i| ctx.models.get(i)).map(|(id, _)| id.clone());
        }
        ui.add_space(16.0);
        // Its computer.
        label(ui, t, "Its computer");
        let computer = d.saved.project.as_ref().and_then(|p| ctx.projects.iter().find(|w| &w.id == p));
        match computer {
            Some(w) => {
                let place = if w.env == byob_protocol::workspace::EnvKind::Container { "Runs in its own container" } else { "Runs sandboxed on this computer" };
                ui.label(RichText::new(&w.name).color(t.text));
                note(ui, t, &format!("{place}. Its files and commands stay there."));
            }
            None => note(ui, t, "byob makes it one when it first works."),
        }
        ui.add_space(16.0);
        // What it may do alone.
        label(ui, t, "What it may do alone");
        if !ALONE.iter().any(|(a, _)| *a == d.unattended) {
            d.unattended = Approvals::AllowAll;
        }
        crate::form::select(ui, t, &mut d.unattended, &ALONE, None);
        ui.add_space(4.0);
        note(ui, t, alone_note(d.unattended));
        if !d.grants.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(format!("Always for {}", d.saved.name)).small().color(t.text_dim));
            let mut gone = None;
            for (i, g) in d.grants.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(RichText::new(g).monospace().color(t.text));
                    let x = ui.add(egui::Label::new(RichText::new("Remove").small().color(t.text_dim).underline()).sense(egui::Sense::click()));
                    if x.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("It asks again before this tool").clicked() {
                        gone = Some(i);
                    }
                });
            }
            if let Some(i) = gone {
                d.grants.remove(i);
            }
        }
        ui.add_space(16.0);
        // Its own work.
        let free = self.get(&id).and_then(|v| v.work.as_ref()).map(|w| w.free);
        if let Some(free) = free {
            own_work(ui, t, &mut d, free);
            ui.add_space(16.0);
        }
        // Reach me.
        label(ui, t, "Reach me");
        ui.horizontal(|ui| {
            crate::form::switch(ui, t, &mut d.desktop);
            ui.label(RichText::new("Desktop notifications").color(t.text));
        });
        match &ctx.phone {
            Some((title, two_way)) => {
                ui.horizontal(|ui| {
                    crate::form::switch(ui, t, &mut d.phone);
                    ui.label(RichText::new(format!("My phone ({title})")).color(t.text));
                });
                if d.phone && !two_way {
                    note(ui, t, &format!("{title} only sends: approvals need byob open."));
                }
            }
            None => {
                if d.phone {
                    ui.horizontal(|ui| {
                        crate::form::switch(ui, t, &mut d.phone);
                        ui.label(RichText::new("My phone").color(t.text));
                    });
                }
                note(ui, t, "Set up My phone in Settings → Plugins to get its digests and approvals as texts.");
            }
        }
        ui.add_space(16.0);
        // Quiet hours.
        label(ui, t, "Quiet hours");
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            crate::form::switch(ui, t, &mut d.quiet);
            if d.quiet {
                ui.label(RichText::new("From").color(t.text_dim));
                time_pick(ui, t, &mut d.quiet_from, "quiet-from");
                ui.label(RichText::new("to").color(t.text_dim));
                time_pick(ui, t, &mut d.quiet_to, "quiet-to");
            } else {
                ui.label(RichText::new("Never quiet").color(t.text_dim));
            }
        });
        note(ui, t, QUIET_NOTE);
        ui.add_space(16.0);
        // Budget.
        label(ui, t, "Budget");
        ui.horizontal(|ui| {
            ui.label(RichText::new("Wakes a day").color(t.text));
            #[allow(clippy::cast_precision_loss)] // small numbers
            let mut w = d.wakes as f32;
            #[allow(clippy::cast_precision_loss)]
            let max = MAX_WAKES_PER_DAY as f32;
            if crate::form::slider(ui, t, &mut w, 1.0..=max, 1.0, |v| format!("{v:.0}")) {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 1..=96
                {
                    d.wakes = w.round() as u32;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Minutes a wake").color(t.text));
            #[allow(clippy::cast_precision_loss)]
            let mut m = d.minutes as f32;
            #[allow(clippy::cast_precision_loss)]
            let (lo, hi) = (MIN_RUN_MINUTES as f32, MAX_RUN_MINUTES as f32);
            if crate::form::slider(ui, t, &mut m, lo..=hi, 5.0, |v| format!("{v:.0} min")) {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 5..=60
                {
                    d.minutes = m.round() as u32;
                }
            }
        });
        note(
            ui,
            t,
            "Check-ins and watches beyond its wakes a day skip; a wake that works longer stops (time waiting for you doesn't count). Its own work has its own budget, above.",
        );
        save_row(ui, t, &mut d, &mut save);
        ui.add_space(28.0);
        if crate::form::danger_button(ui, t, &format!("Delete {}", d.saved.name)).on_hover_text("Asks first").clicked() {
            self.ask_delete(&id);
        }
        self.draft = Some(d);
        if let Some(c) = save {
            self.save(c, None);
        }
    }
}

/// Its own work: pace, "Learn from my chats", and on a paid endpoint its day's budget.
fn own_work(ui: &mut Ui, t: &Tokens, d: &mut Draft, free: bool) {
    label(ui, t, "Its own work");
    ui.push_id("pace", |ui| {
        crate::form::select(ui, t, &mut d.pace, &PACES, None);
    });
    ui.add_space(4.0);
    note(ui, t, &pace_note(d.pace, free));
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        crate::form::switch(ui, t, &mut d.learn_chats);
        ui.label(RichText::new("Learn from my chats").color(t.text));
    });
    note(
        ui,
        t,
        &format!(
            "It may read the titles and first lines of your recent chats (never deleted ones, never other {}' work) to find work worth doing for you. It stays on this computer. Deleting a chat makes it forget what came of it.",
            words::MANY
        ),
    );
    if free || Pace::effective(d.pace, free) == Pace::CheckIns {
        return;
    }
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Runs a day").color(t.text));
        #[allow(clippy::cast_precision_loss)] // small numbers
        let mut r = d.work_runs as f32;
        #[allow(clippy::cast_precision_loss)]
        let max = MAX_WORK_RUNS as f32;
        if crate::form::slider(ui, t, &mut r, 1.0..=max, 1.0, |v| format!("{v:.0}")) {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 1..=200
            {
                d.work_runs = r.round() as u32;
            }
        }
    });
    ui.horizontal(|ui| {
        ui.label(RichText::new("Tokens a day").color(t.text));
        let mut offered: Vec<(u64, &str)> = WORK_TOKENS.to_vec();
        let custom = format!("{} tokens", d.work_tokens);
        if !offered.iter().any(|(n, _)| *n == d.work_tokens) {
            offered.push((d.work_tokens, custom.as_str()));
        }
        ui.push_id("work-tokens", |ui| {
            crate::form::select(ui, t, &mut d.work_tokens, &offered, None);
        });
    });
    note(ui, t, "Its model bills per use: its own work stops for the day at either limit. Check-ins and watches don't count here.");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wren() -> Companion {
        Companion {
            id: "wren".into(),
            name: "Wren".into(),
            goals: vec![Goal { id: "g1".into(), text: "Club mail".into(), ..Goal::default() }],
            ..Companion::default()
        }
        .validated()
        .unwrap()
    }

    #[test]
    fn an_untouched_draft_is_unchanged() {
        let d = Draft::of(&wren());
        assert!(!d.changed());
        assert_eq!(d.companion().unwrap(), wren());
    }

    #[test]
    fn the_form_makes_the_companion() {
        let mut d = Draft::of(&wren());
        d.phone = true;
        d.desktop = false;
        d.quiet = false;
        d.wakes = 4;
        d.unattended = Approvals::AllowEdits;
        d.goals.push(Goal { text: "Reading list".into(), ..Goal::default() });
        d.goals.push(Goal::default());
        d.pace = Some(Pace::CheckIns);
        d.learn_chats = false;
        d.work_tokens = 1_000_000;
        let c = d.companion().unwrap();
        assert_eq!((c.pace, c.learn_chats, c.budget.work_tokens), (Some(Pace::CheckIns), false, 1_000_000));
        assert_eq!(c.channels, [CHANNEL_PHONE]);
        assert_eq!(c.quiet, None);
        assert_eq!(c.budget.wakes_per_day, 4);
        assert_eq!(c.unattended, Approvals::AllowEdits);
        assert_eq!(c.goals.len(), 2, "an empty goal row is left out");
        assert!(d.changed());
    }

    #[test]
    fn never_ask_is_not_offered() {
        assert!(!ALONE.iter().any(|(a, _)| *a == Approvals::Yolo));
        assert_eq!(ALONE[0].0, Approvals::ReadOnly, "read only comes first: the default");
    }
}
