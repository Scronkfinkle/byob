//! The New flow: Look (name, icon, color, shape, glyph, with a live preview), then Purpose
//! (what it's for and up to twelve goals), then Freedom and reach (what it may do alone,
//! Read only by default; how it reaches you; its check-in time), then a summary and Create.
//! Once the engine lists it, its page opens offering Check in now.

use byob_protocol::companions::{Companion, Goal, Look, MAX_GOALS, Shape, words};
use byob_types::companion::{CHANNEL_DESKTOP, CHANNEL_PHONE};
use byob_types::config::Approvals;
use egui::{RichText, Sense, Stroke, Ui, vec2};

use super::page::PageCtx;
use super::settings::{ALONE, alone_note, label, note, time_pick};
use super::{Companions, avatar};
use crate::theme::Tokens;

/// The flow's steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Step {
    #[default]
    Look,
    Purpose,
    Freedom,
    Summary,
}

impl Step {
    const ALL: [(Step, &'static str); 4] = [(Step::Look, "Look"), (Step::Purpose, "Purpose"), (Step::Freedom, "Freedom and reach"), (Step::Summary, "Summary")];

    fn index(self) -> usize {
        Self::ALL.iter().position(|(s, _)| *s == self).unwrap_or(0)
    }

    fn next(self) -> Self {
        Self::ALL.get(self.index() + 1).map_or(self, |(s, _)| *s)
    }

    fn back(self) -> Self {
        self.index().checked_sub(1).and_then(|i| Self::ALL.get(i)).map_or(self, |(s, _)| *s)
    }
}

/// The New flow's form.
#[derive(Debug, Clone)]
pub struct Form {
    pub step: Step,
    pub name: String,
    pub look: Look,
    /// What it's for in a line, in your words (shown under its name).
    pub tagline: String,
    pub about: String,
    pub goals: Vec<String>,
    pub unattended: Approvals,
    pub desktop: bool,
    pub phone: bool,
    /// Its morning check-in, hour and minute.
    pub check_in: (u32, u32),
    pub problem: Option<String>,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            step: Step::Look,
            name: String::new(),
            look: Look::default(),
            tagline: String::new(),
            about: String::new(),
            goals: vec![String::new()],
            unattended: Approvals::ReadOnly,
            desktop: true,
            phone: false,
            check_in: (8, 0),
            problem: None,
        }
    }
}

impl Form {
    /// The companion the form says, or what's wrong.
    pub fn companion(&self) -> Result<Companion, String> {
        let mut channels = Vec::new();
        if self.desktop {
            channels.push(CHANNEL_DESKTOP.to_owned());
        }
        if self.phone {
            channels.push(CHANNEL_PHONE.to_owned());
        }
        Companion {
            name: self.name.clone(),
            look: self.look.clone(),
            tagline: self.tagline.clone(),
            about: self.about.clone(),
            goals: self.goals.iter().filter(|g| !g.trim().is_empty()).map(|g| Goal { text: g.clone(), ..Goal::default() }).collect(),
            unattended: self.unattended,
            channels,
            ..Companion::default()
        }
        .validated()
    }

    /// What stops the step from going on, if anything.
    fn blocked(&self) -> Option<String> {
        match self.step {
            Step::Look if self.name.trim().is_empty() => Some(format!("Give your {} a name.", words::ONE)),
            Step::Look | Step::Purpose => self.companion().err(),
            _ => None,
        }
    }
}

/// One step's heading and what it's for.
fn heading(ui: &mut Ui, t: &Tokens, title: &str, sub: &str) {
    ui.label(RichText::new(title).size(t.text_size(18.0)).strong().color(t.text_strong));
    ui.add(egui::Label::new(RichText::new(sub).color(t.text_dim)).wrap());
    ui.add_space(14.0);
}

impl Companions {
    /// The New flow.
    pub(super) fn new_page(&mut self, ui: &mut Ui, t: &Tokens, ctx: &PageCtx) {
        let Some(mut f) = self.new.take() else {
            self.show_list();
            return;
        };
        let mut create = None;
        // The steps along the top.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for (i, (s, name)) in Step::ALL.iter().enumerate() {
                let on = *s == f.step;
                let done = s.index() < f.step.index();
                let color = if on {
                    t.text_strong
                } else if done {
                    t.text
                } else {
                    t.text_faint
                };
                let r = ui.add(egui::Label::new(RichText::new(format!("{}. {name}", i + 1)).color(color)).sense(Sense::click()));
                if done && r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    f.step = *s;
                }
                if i + 1 < Step::ALL.len() {
                    ui.label(RichText::new("›").color(t.text_faint));
                }
            }
        });
        ui.add_space(18.0);
        match f.step {
            Step::Look => look_step(ui, t, &mut f),
            Step::Purpose => purpose_step(ui, t, &mut f),
            Step::Freedom => freedom_step(ui, t, &mut f, ctx),
            Step::Summary => summary_step(ui, t, &f),
        }
        ui.add_space(22.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if f.step != Step::Look && crate::form::button(ui, t, "Back", true).clicked() {
                f.step = f.step.back();
                f.problem = None;
            }
            if f.step == Step::Summary {
                if crate::workspace::dialog_button(ui, t, "Create", true, true, 34.0).clicked() {
                    match f.companion() {
                        Ok(c) => create = Some(c),
                        Err(e) => f.problem = Some(e),
                    }
                }
            } else if crate::workspace::dialog_button(ui, t, "Next", true, true, 34.0).clicked() {
                match f.blocked() {
                    Some(p) => f.problem = Some(p),
                    None => {
                        f.problem = None;
                        f.step = f.step.next();
                    }
                }
            }
            if crate::form::button(ui, t, "Cancel", true).clicked() {
                f.problem = Some(String::new());
                f.step = Step::Look;
                self.show_list();
            }
        });
        if let Some(p) = f.problem.as_ref().filter(|p| !p.is_empty()) {
            ui.add_space(6.0);
            ui.label(RichText::new(p).color(t.danger));
        }
        if self.view == super::View::New {
            let check_in = f.check_in;
            self.new = Some(f);
            if let Some(c) = create {
                self.save(c, Some(check_in));
            }
        }
    }
}

/// Look: its name, icon, color, shape and glyph, beside a live preview.
fn look_step(ui: &mut Ui, t: &Tokens, f: &mut Form) {
    heading(ui, t, "How it looks", "A name, and a look of its own to know it by. You can change these later.");
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 24.0;
        ui.vertical(|ui| {
            let r = avatar::avatar(ui, &f.look, f.name.trim(), 88.0, None);
            // Its name under the preview, once it has one (no stray "?" before).
            let name = f.name.trim();
            if !name.is_empty() {
                ui.add_space(6.0);
                ui.allocate_ui_with_layout(vec2(r.rect.width(), 20.0), egui::Layout::top_down(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(name).strong().color(t.text_strong)).truncate());
                });
            }
        });
        ui.vertical(|ui| {
            label(ui, t, "Name");
            ui.add(egui::TextEdit::singleline(&mut f.name).hint_text("Wren").desired_width(260.0).margin(egui::Margin::symmetric(10, 7)));
            ui.add_space(12.0);
            label(ui, t, "Icon");
            icon_grid(ui, t, f);
            ui.add_space(12.0);
            label(ui, t, "Color");
            swatches(ui, t, f);
            ui.add_space(12.0);
            label(ui, t, "Shape");
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (shape, name) in avatar::SHAPES {
                    let look = Look { shape, glyph: String::new(), ..f.look.clone() };
                    let r = avatar::avatar(ui, &look, &f.name, 34.0, None).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand);
                    if f.look.shape == shape {
                        ui.painter().rect_stroke(r.rect.expand(3.0), t.round(8.0), Stroke::new(2.0, t.text_strong), egui::StrokeKind::Outside);
                    }
                    if r.clicked() {
                        f.look.shape = shape;
                    }
                }
                if f.look.shape == Shape::Other {
                    ui.label(RichText::new("(a newer byob's)").small().color(t.text_faint));
                }
            });
            ui.add_space(12.0);
            label(ui, t, "Initials or an emoji (instead of the icon)");
            ui.add(egui::TextEdit::singleline(&mut f.look.glyph).hint_text("WR").desired_width(80.0).char_limit(16).margin(egui::Margin::symmetric(10, 7)));
        });
    });
}

/// The icons, a grid of small tiles; the chosen one outlined.
fn icon_grid(ui: &mut Ui, t: &Tokens, f: &mut Form) {
    let cell = 34.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a dozen at most
    let per_row = ((ui.available_width().min(420.0) / (cell + 6.0)).floor().max(4.0) as usize).max(4);
    for row in avatar::ICONS.chunks(per_row) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for (name, glyph) in row {
                let (r, resp) = ui.allocate_exact_size(vec2(cell, cell), Sense::click());
                let on = f.look.icon == *name;
                let fill = if on {
                    crate::form::soft_hover(t)
                } else if resp.hovered() {
                    crate::form::soft(t)
                } else {
                    egui::Color32::TRANSPARENT
                };
                ui.painter().rect_filled(r, t.round(7.0), fill);
                if on {
                    ui.painter().rect_stroke(r, t.round(7.0), Stroke::new(1.5, t.text_strong), egui::StrokeKind::Inside);
                }
                ui.painter().text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    *glyph,
                    egui::FontId::new(cell * 0.55, egui::FontFamily::Name("phosphor".into())),
                    t.text,
                );
                if resp.on_hover_text(*name).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    (*name).clone_into(&mut f.look.icon);
                    f.look.glyph.clear();
                }
            }
        });
        ui.add_space(4.0);
    }
}

/// The colors: "from its name" first, then swatches.
fn swatches(ui: &mut Ui, t: &Tokens, f: &mut Form) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let auto = Look { color: String::new(), ..f.look.clone() };
        let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
        ui.painter().rect_filled(r, t.round(7.0), avatar::color(&auto, &f.name));
        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "A", egui::FontId::proportional(12.0), egui::Color32::WHITE);
        if f.look.color.is_empty() {
            ui.painter().rect_stroke(r.expand(2.0), t.round(8.0), Stroke::new(2.0, t.text_strong), egui::StrokeKind::Outside);
        }
        if resp.on_hover_text("From its name").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            f.look.color.clear();
        }
        for c in avatar::COLORS {
            let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
            ui.painter().rect_filled(r, t.round(7.0), crate::sidebar::space_color(c, t.accent));
            if f.look.color == c {
                ui.painter().rect_stroke(r.expand(2.0), t.round(8.0), Stroke::new(2.0, t.text_strong), egui::StrokeKind::Outside);
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                c.clone_into(&mut f.look.color);
            }
        }
    });
}

/// Purpose: what it's for and its goals.
fn purpose_step(ui: &mut Ui, t: &Tokens, f: &mut Form) {
    let name = f.name.trim().to_owned();
    heading(ui, t, "What it's for", &format!("What {name} is for, what it keeps an eye on and how it talks; then a few goals it keeps working toward."));
    label(ui, t, "In a line");
    ui.add(
        egui::TextEdit::singleline(&mut f.tagline)
            .hint_text("Keeps an eye on the garden club mail")
            .char_limit(byob_types::companion::MAX_TAGLINE_CHARS)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(10, 7)),
    );
    note(ui, t, "Shown under its name.");
    ui.add_space(14.0);
    label(ui, t, "More about it (optional)");
    ui.add(
        egui::TextEdit::multiline(&mut f.about)
            .hint_text("Watch for work days and plant sales, and my reading list. Short and friendly.")
            .desired_rows(4)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(10, 8)),
    );
    ui.add_space(14.0);
    label(ui, t, &format!("Goals (up to {MAX_GOALS})"));
    let mut gone = None;
    let many = f.goals.len() > 1;
    for (i, g) in f.goals.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.push_id(("new-goal", i), |ui| {
                let w = (ui.available_width() - 80.0).max(120.0);
                ui.add(
                    egui::TextEdit::singleline(g).hint_text("Tell me when the club plans a work day").desired_width(w).margin(egui::Margin::symmetric(10, 7)),
                );
                if many {
                    let x = ui.add(egui::Label::new(RichText::new("Remove").small().color(t.text_dim).underline()).sense(Sense::click()));
                    if x.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        gone = Some(i);
                    }
                }
            });
        });
        ui.add_space(4.0);
    }
    if let Some(i) = gone {
        f.goals.remove(i);
    }
    if f.goals.len() < MAX_GOALS && crate::form::button(ui, t, "Add goal", true).clicked() {
        f.goals.push(String::new());
    }
}

/// Freedom and reach: what it may do alone, how it reaches you, its check-in.
fn freedom_step(ui: &mut Ui, t: &Tokens, f: &mut Form, ctx: &PageCtx) {
    let name = f.name.trim().to_owned();
    heading(ui, t, "Freedom and reach", &format!("What {name} may do when it works on its own, and how it tells you."));
    label(ui, t, "What it may do alone");
    crate::form::select(ui, t, &mut f.unattended, &ALONE, None);
    ui.add_space(4.0);
    note(ui, t, alone_note(f.unattended));
    ui.add_space(16.0);
    label(ui, t, "Reach me");
    ui.horizontal(|ui| {
        crate::form::switch(ui, t, &mut f.desktop);
        ui.label(RichText::new("Desktop notifications").color(t.text));
    });
    match &ctx.phone {
        Some((title, two_way)) => {
            ui.horizontal(|ui| {
                crate::form::switch(ui, t, &mut f.phone);
                ui.label(RichText::new(format!("My phone ({title})")).color(t.text));
            });
            if f.phone && !two_way {
                note(ui, t, &format!("{title} only sends: approvals need byob open."));
            }
        }
        None => note(ui, t, "Set up My phone in Settings → Plugins to get digests and approvals as texts."),
    }
    ui.add_space(16.0);
    label(ui, t, "Morning check-in");
    ui.horizontal(|ui| {
        ui.label(RichText::new("Every day at").color(t.text));
        time_pick(ui, t, &mut f.check_in, "check-in");
    });
    note(ui, t, "It looks at its goals and what its watches found, and writes you a short digest if anything matters.");
}

/// The summary: everything in plain words, and the preview.
fn summary_step(ui: &mut Ui, t: &Tokens, f: &Form) {
    let name = f.name.trim();
    heading(ui, t, &format!("Meet {name}"), "Check it over, then Create. byob makes its computer and its home chat.");
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 18.0;
        avatar::avatar(ui, &f.look, name, 64.0, None);
        ui.vertical(|ui| {
            let goals: Vec<&str> = f.goals.iter().map(|g| g.trim()).filter(|g| !g.is_empty()).collect();
            let alone = ALONE.iter().find(|(a, _)| *a == f.unattended).map_or("", |(_, l)| *l);
            let mut reach = Vec::new();
            if f.desktop {
                reach.push("desktop notifications");
            }
            if f.phone {
                reach.push("My phone");
            }
            let what = f.companion().map(|c| c.line()).unwrap_or_default();
            let lines = [
                ("What it's for", if what.is_empty() { "(nothing yet)".to_owned() } else { what }),
                ("Goals", if goals.is_empty() { "(none yet)".to_owned() } else { goals.join("; ") }),
                ("Alone", alone.to_owned()),
                ("Reach me", if reach.is_empty() { "only in byob".to_owned() } else { reach.join(" and ") }),
                ("Check-in", format!("every day at {}", crate::routines::schedule::clock(f.check_in.0, f.check_in.1))),
            ];
            for (k, v) in lines {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("{k}:")).strong().color(t.text_strong));
                    ui.add(egui::Label::new(RichText::new(v).color(t.text)).wrap());
                });
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_companion_reads_only_by_default() {
        let f = Form { name: "Wren".into(), ..Form::default() };
        let c = f.companion().unwrap();
        assert_eq!(c.unattended, Approvals::ReadOnly);
        assert_eq!(c.channels, [CHANNEL_DESKTOP]);
        assert!(c.goals.is_empty(), "the empty goal row is left out");
        assert!(c.id.is_empty(), "the engine makes its id");
    }

    #[test]
    fn a_name_is_needed_to_go_on() {
        let f = Form::default();
        assert!(f.blocked().is_some());
        let f = Form { name: "Wren".into(), look: Look { glyph: "ABC".into(), ..Look::default() }, ..Form::default() };
        assert!(f.blocked().is_some(), "a glyph is at most two letters");
    }

    #[test]
    fn the_steps_go_in_order() {
        assert_eq!(Step::Look.next(), Step::Purpose);
        assert_eq!(Step::Summary.next(), Step::Summary);
        assert_eq!(Step::Look.back(), Step::Look);
        assert_eq!(Step::Summary.back(), Step::Freedom);
    }
}
