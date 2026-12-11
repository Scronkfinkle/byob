//! An assistant entry's body: reply text interleaved with its tool steps (each step sits
//! where it happened in the text, by [`Step::at`]), approval cards (Allow / Always / Deny)
//! for steps waiting on the user, and the "Undo changes" action. Any client can answer a
//! card. A `delegate` step expands into its subagent's live transcript (text and steps,
//! the same way), with a status line like "explorer · 3 tools · running".

use std::ops::Range;

use byob_protocol::{ApprovalAnswer, ClientMsg, Delegation, DelegationState, DiffLine, Entry, FileChange, LineKind, Preview, Step, StepStatus, ToolAccess};
use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2, pos2, vec2};

use crate::markdown;
use crate::theme::{Tokens, bold_family, mix};

/// Apply a `ServerMsg::StepUpdated` to the local transcript.
pub fn apply(entries: &mut [Entry], entry: u64, step: Step) {
    if let Some(e) = entries.iter_mut().rev().find(|e| e.id == entry) {
        e.upsert_step(step);
    }
}

/// Apply a `ServerMsg::EntryUndo`.
pub fn apply_undo(entries: &mut [Entry], id: u64, undoable: bool, undone: bool) {
    if let Some(e) = entries.iter_mut().rev().find(|e| e.id == id) {
        e.undoable = undoable;
        e.undone = undone;
    }
}

/// Some entry has an approval card waiting for the user.
pub fn awaiting_approval(entries: &[Entry]) -> bool {
    entries.iter().any(|e| e.pending_approvals().next().is_some())
}

/// A piece of an entry's body, in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment<'a> {
    /// Reply text; `part` numbers the text pieces (stable while the reply streams).
    Text { part: usize, text: &'a str },
    /// A run of consecutive steps: indices into `Entry::steps`.
    Steps(Range<usize>),
}

/// Split `content` at the steps' offsets. Offsets are untrusted: they're clamped to the
/// text, to char boundaries, and to never go backwards. Whitespace-only text is dropped.
pub fn segments<'a>(content: &'a str, steps: &[Step]) -> Vec<Segment<'a>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut part = 0usize;
    let mut text = |out: &mut Vec<Segment<'a>>, piece: &'a str| {
        let piece = piece.trim_start_matches(['\n', '\r']);
        if !piece.trim().is_empty() {
            out.push(Segment::Text { part, text: piece });
            part += 1;
        }
    };
    for (i, step) in steps.iter().enumerate() {
        let mut at = step.at.clamp(pos, content.len());
        while !content.is_char_boundary(at) {
            at -= 1; // terminates: 0 and `pos` are boundaries
        }
        if at > pos {
            text(&mut out, content.get(pos..at).unwrap_or_default());
            pos = at;
        }
        match out.last_mut() {
            Some(Segment::Steps(r)) if r.end == i => r.end = i + 1,
            _ => out.push(Segment::Steps(i..i + 1)),
        }
    }
    text(&mut out, content.get(pos..).unwrap_or_default());
    out
}

/// Draw an assistant entry's text and steps, interleaved, plus the undo action. Returns a
/// message to send if the user answered a card or asked to undo.
/// `cards` draws the artifact and plugin cards of a step that has any, right below its row.
/// `hovered`: the pointer is on the reply (its details on hover show).
pub fn body(
    ui: &mut egui::Ui,
    t: &Tokens,
    entry: &Entry,
    hovered: bool,
    cache: &mut markdown::Cache,
    cards: &mut dyn FnMut(&mut egui::Ui, &Step),
) -> Option<ClientMsg> {
    let mut msg = transcript(ui, t, Thread { key: entry.id, content: &entry.content, steps: &entry.steps, done: entry.done, agent: None }, cache, cards);
    // "File changes undone" stays: it says what happened.
    if entry.done && (entry.undone || (entry.undoable && crate::layout::visible(ui.ctx(), "message.undo", hovered))) {
        msg = msg.or(undo_row(ui, t, entry));
    }
    msg
}

/// Text and steps of a reply, or of a subagent's run.
struct Thread<'a> {
    /// Markdown cache key (an entry id, or [`delegation_key`]).
    key: u64,
    content: &'a str,
    steps: &'a [Step],
    done: bool,
    /// The subagent this is, for its approval cards.
    agent: Option<&'a str>,
}

/// Markdown cache key of a delegation's text: step ids and entry ids come from different
/// counters, so step ids get the top bit.
fn delegation_key(step: u64) -> u64 {
    step | (1 << 63)
}

fn transcript(ui: &mut egui::Ui, t: &Tokens, th: Thread<'_>, cache: &mut markdown::Cache, cards: &mut dyn FnMut(&mut egui::Ui, &Step)) -> Option<ClientMsg> {
    let mut msg = None;
    let segs = segments(th.content, th.steps);
    let last = segs.len().saturating_sub(1);
    for (k, seg) in segs.into_iter().enumerate() {
        match seg {
            Segment::Text { part, text } => {
                let doc = cache.part(th.key, part, text, th.done || k < last);
                markdown::show(ui, t, doc, egui::Id::unique(("md", th.key, part)));
            }
            Segment::Steps(range) => {
                ui.add_space(2.0);
                // Plain rows in a row (no card, question or subagent between them) scroll as
                // one box once there are many; what needs seeing in full stays outside it.
                let mut rows: Vec<&Step> = Vec::new();
                for step in th.steps.get(range).unwrap_or_default() {
                    let waiting = step.status == StepStatus::Waiting;
                    let has_cards = !step.artifacts.is_empty() || !step.views.is_empty();
                    // Finished (failed ones too) and the layout hides tool steps: only what
                    // it made. A running one still shows; approvals are cards.
                    let quiet = step.status.finished() && !crate::layout::visible(ui.ctx(), "message.steps", false);
                    if !waiting && step.delegation.is_none() && !has_cards {
                        if !quiet {
                            rows.push(step);
                        }
                        continue;
                    }
                    step_rows(ui, t, th.key, &std::mem::take(&mut rows), th.done);
                    if waiting && step.ask.as_ref().is_some_and(|a| a.choice.is_some()) {
                        msg = msg.or(question_card(ui, t, step, th.agent));
                    } else if waiting {
                        msg = msg.or(approval_card(ui, t, step, th.agent));
                    } else if let Some(d) = step.delegation.as_deref() {
                        msg = msg.or(delegation(ui, t, step, d, cache, cards));
                    } else {
                        if !quiet {
                            row(ui, t, step);
                        }
                        cards(ui, step);
                    }
                }
                step_rows(ui, t, th.key, &rows, th.done);
                ui.add_space(2.0);
            }
        }
    }
    // Steps hidden by the layout: the files it made or changed still show, in one quiet
    // line, so they can be kept in the Library.
    if th.done && !crate::layout::visible(ui.ctx(), "message.steps", false) {
        let files: Vec<&str> = th
            .steps
            .iter()
            .filter(|s| s.status.finished())
            .flat_map(|s| s.changes.iter())
            .filter_map(|c| match c {
                FileChange::Created { path } | FileChange::Modified { path } if !path.starts_with(".byob") => Some(path.as_str()),
                _ => None,
            })
            .collect();
        if !files.is_empty() {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new(if files.len() == 1 { "Changed" } else { "Changed files" }).small().color(t.text_faint));
                for path in files {
                    ui.label(RichText::new(path).small().monospace().color(t.text_dim));
                    keep_link(ui, t, path);
                }
            });
        }
    }
    msg
}

/// "Keep in Library" for a file of the chat: the app sends it on.
fn keep_link(ui: &mut egui::Ui, t: &Tokens, path: &str) {
    let r = ui.add(egui::Label::new(RichText::new("Keep in Library").small().color(t.accent)).sense(egui::Sense::click()));
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("It stays your file; byob keeps a version each time it changes");
    if r.clicked() {
        ui.ctx().data_mut(|d| d.insert_temp(keep_live_id(), path.to_owned()));
    }
}

/// Tool rows shown before a run of them scrolls.
pub const MAX_ROWS: usize = 8;

/// A run of plain tool rows: as they are, or in a box [`MAX_ROWS`] tall that scrolls (and
/// follows the newest while the reply runs) when there are more.
fn step_rows(ui: &mut egui::Ui, t: &Tokens, key: u64, rows: &[&Step], done: bool) {
    let Some(first) = rows.first() else { return };
    if rows.len() <= MAX_ROWS {
        rows.iter().for_each(|s| row(ui, t, s));
        return;
    }
    let row_h = ui.spacing().interact_size.y.max(ui.text_style_height(&egui::TextStyle::Body)) + ui.spacing().item_spacing.y;
    // Half a row more than fits shows there is more to scroll to.
    #[allow(clippy::cast_precision_loss)] // a handful of rows
    let height = row_h * (MAX_ROWS as f32 + 0.5);
    egui::ScrollArea::vertical()
        .id_salt(("step-rows", key, first.id))
        .max_height(height)
        .auto_shrink([false, true])
        .stick_to_bottom(!done)
        .show(ui, |ui| rows.iter().for_each(|s| row(ui, t, s)));
}

/// Tallest a running subagent's transcript gets before it scrolls (several can run at once).
const DELEGATION_MAX_HEIGHT: f32 = 260.0;
/// Lines of a delegation's task shown above its transcript.
const TASK_LINES: usize = 3;

/// A `delegate` step: a frame with the subagent's status line and task, expanding into its
/// transcript. Open while it runs (or waits for approval), collapsed once done.
fn delegation(
    ui: &mut egui::Ui,
    t: &Tokens,
    step: &Step,
    d: &Delegation,
    cache: &mut markdown::Cache,
    cards: &mut dyn FnMut(&mut egui::Ui, &Step),
) -> Option<ClientMsg> {
    let mut msg = None;
    let live = !d.state.finished();
    let waiting = d.steps.iter().any(|s| s.status == StepStatus::Waiting);
    let edge = match d.state {
        DelegationState::Failed => t.danger,
        DelegationState::Stopped => t.text_faint,
        _ if waiting => t.warning,
        _ => mix(t.border, t.accent, if live { 0.6 } else { 0.25 }),
    };
    let frame =
        egui::Frame::new().fill(mix(t.assistant_bubble, t.accent, 0.03)).stroke(Stroke::new(1.0, edge)).corner_radius(t.round(6.0)).inner_margin(t.pad(8.0));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let id = ui.make_persistent_id(("delegation", step.id));
        let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, live);
        // A card inside must be seen: open it when the subagent asks.
        if waiting {
            state.set_open(true);
        }
        state
            .show_header(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                match d.state {
                    DelegationState::Queued | DelegationState::Running if !waiting => {
                        crate::theme::spinner(ui, t, Some(13.0));
                    }
                    DelegationState::Done => {
                        icon(ui, t, Icon::Done, 15.0);
                    }
                    DelegationState::Failed => {
                        icon(ui, t, Icon::Failed, 15.0);
                    }
                    DelegationState::Stopped => {
                        icon(ui, t, Icon::Denied, 15.0);
                    }
                    _ => {
                        icon(ui, t, Icon::Waiting, 15.0);
                    }
                }
                // Wrapped: a long subagent or model name widened the chat (issue #6).
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(d.status_line()).color(if waiting { t.warning } else { t.text }));
                    // Which model it ran on: the saved model's name, else the model id.
                    let details = crate::layout::visible(ui.ctx(), "message.subagent_details", false);
                    if let Some(m) = d.profile.as_deref().or(Some(d.model.as_str())).map(str::trim).filter(|m| details && !m.is_empty()) {
                        ui.label(RichText::new(m).small().color(t.text_faint)).on_hover_text(format!("Model: {}", d.model));
                    }
                    let tokens = d.prompt_tokens.saturating_add(d.completion_tokens);
                    if tokens > 0 && details {
                        ui.label(RichText::new(format!("{} tokens", byob_protocol::usage::short_tokens(tokens))).small().color(t.text_faint));
                    }
                });
            })
            .body(|ui| {
                // The task can be long: its first lines here, all of it on hover.
                let lines: Vec<&str> = d.task.lines().filter(|l| !l.trim().is_empty()).collect();
                let mut task = lines.iter().take(TASK_LINES).copied().collect::<Vec<_>>().join("\n");
                if lines.len() > TASK_LINES {
                    task.push_str(" …");
                }
                ui.add(egui::Label::new(RichText::new(task).small().italics().color(t.text_dim)).wrap()).on_hover_text(&d.task);
                if let Some(e) = &d.error {
                    ui.label(RichText::new(e).small().color(if d.state == DelegationState::Failed { t.danger } else { t.text_dim }));
                }
                ui.add_space(2.0);
                let th = Thread { key: delegation_key(step.id), content: &d.content, steps: &d.steps, done: !live, agent: Some(&d.agent) };
                if live {
                    egui::ScrollArea::vertical()
                        .id_salt(("delegation-scroll", step.id))
                        .max_height(DELEGATION_MAX_HEIGHT)
                        .auto_shrink([false, true])
                        .stick_to_bottom(true)
                        .show(ui, |ui| msg = transcript(ui, t, th, cache, cards));
                } else {
                    msg = transcript(ui, t, th, cache, cards);
                }
                if d.content.is_empty() && d.steps.is_empty() && live {
                    let text = if d.state == DelegationState::Queued { "waiting for a free slot…" } else { "starting…" };
                    ui.label(RichText::new(text).small().color(t.text_faint));
                }
            });
    });
    msg
}

/// "Waiting for your approval", for headers while a card is open.
pub fn waiting_badge(ui: &mut egui::Ui, t: &Tokens) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        icon(ui, t, Icon::Waiting, 14.0);
        ui.label(RichText::new("Waiting for your approval").color(t.warning));
    });
}

// ---------------------------------------------------------------------------------------
// Icons, drawn with the painter so they don't depend on font coverage.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Icon {
    Done,
    Failed,
    Denied,
    Waiting,
    Access(ToolAccess),
}

fn access_color(t: &Tokens, a: ToolAccess) -> Color32 {
    match a {
        ToolAccess::Read => t.text_dim,
        ToolAccess::Write => t.warning,
        ToolAccess::Network => t.link,
        ToolAccess::Execute => t.danger,
    }
}

fn icon_color(t: &Tokens, i: Icon) -> Color32 {
    match i {
        Icon::Done => t.success,
        Icon::Failed => t.danger,
        Icon::Denied => t.text_dim,
        Icon::Waiting => t.warning,
        Icon::Access(a) => access_color(t, a),
    }
}

fn icon(ui: &mut egui::Ui, t: &Tokens, i: Icon, size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_icon(ui.painter(), rect, i, icon_color(t, i));
    }
    resp
}

fn paint_icon(p: &egui::Painter, rect: Rect, i: Icon, color: Color32) {
    let r = rect.shrink(rect.width() * 0.12);
    let c = r.center();
    let s = r.width();
    let stroke = Stroke::new((s * 0.13).max(1.3), color);
    let at = |x: f32, y: f32| -> Pos2 { pos2(r.left() + x * s, r.top() + y * s) };
    match i {
        Icon::Done => {
            p.circle_filled(c, s * 0.5, mix(color, Color32::TRANSPARENT, 0.82));
            p.line(vec![at(0.24, 0.52), at(0.43, 0.70), at(0.77, 0.32)], stroke);
        }
        Icon::Failed => {
            p.circle_filled(c, s * 0.5, mix(color, Color32::TRANSPARENT, 0.82));
            p.line_segment([at(0.3, 0.3), at(0.7, 0.7)], stroke);
            p.line_segment([at(0.7, 0.3), at(0.3, 0.7)], stroke);
        }
        Icon::Denied => {
            p.circle_stroke(c, s * 0.42, stroke);
            p.line_segment([at(0.2, 0.8), at(0.8, 0.2)], stroke);
        }
        Icon::Waiting => {
            p.circle_stroke(c, s * 0.44, stroke);
            p.line_segment([c, at(0.5, 0.22)], stroke);
            p.line_segment([c, at(0.7, 0.6)], stroke);
        }
        Icon::Access(ToolAccess::Read) => {
            // a page with lines
            p.rect_stroke(Rect::from_min_max(at(0.2, 0.08), at(0.8, 0.92)), 1.5, stroke, egui::StrokeKind::Inside);
            p.line_segment([at(0.34, 0.38), at(0.66, 0.38)], stroke);
            p.line_segment([at(0.34, 0.6), at(0.66, 0.6)], stroke);
        }
        Icon::Access(ToolAccess::Write) => {
            // a pencil
            p.line_segment([at(0.22, 0.78), at(0.78, 0.22)], Stroke::new(stroke.width * 2.0, color));
            p.line(vec![at(0.12, 0.88), at(0.18, 0.66), at(0.34, 0.82), at(0.12, 0.88)], stroke);
        }
        Icon::Access(ToolAccess::Network) => {
            // a globe
            p.circle_stroke(c, s * 0.44, stroke);
            p.line_segment([at(0.06, 0.5), at(0.94, 0.5)], stroke);
            let ellipse: Vec<Pos2> = (0..=16)
                .map(|k| {
                    #[allow(clippy::cast_precision_loss)] // small integers
                    let a = k as f32 / 16.0 * std::f32::consts::TAU;
                    c + vec2(a.cos() * s * 0.18, a.sin() * s * 0.44)
                })
                .collect();
            p.line(ellipse, stroke);
        }
        Icon::Access(ToolAccess::Execute) => {
            // a terminal prompt: >_
            p.line(vec![at(0.12, 0.25), at(0.42, 0.5), at(0.12, 0.75)], stroke);
            p.line_segment([at(0.5, 0.8), at(0.9, 0.8)], stroke);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Rows

fn status_icon(status: StepStatus) -> Option<Icon> {
    match status {
        StepStatus::Running => None,
        StepStatus::Waiting => Some(Icon::Waiting),
        StepStatus::Done => Some(Icon::Done),
        StepStatus::Failed => Some(Icon::Failed),
        StepStatus::Denied => Some(Icon::Denied),
    }
}

fn row(ui: &mut egui::Ui, t: &Tokens, step: &Step) {
    let color = match step.status {
        StepStatus::Failed => t.danger,
        StepStatus::Denied => t.text_dim,
        _ => t.text,
    };
    let id = ui.make_persistent_id(("step", step.id));
    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
        .show_header(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            match status_icon(step.status) {
                Some(i) => icon(ui, t, i, 15.0),
                None => crate::theme::spinner(ui, t, Some(13.0)),
            };
            let mut title = RichText::new(&step.title).color(color);
            if step.status == StepStatus::Denied {
                title = title.strikethrough();
            }
            let suffix = match step.status {
                StepStatus::Denied => Some("not run"),
                StepStatus::Failed => Some("failed"),
                _ if step.review.as_ref().is_some_and(byob_protocol::Review::approved) => Some("reviewed"),
                // Not running yet: the reviewer is being asked.
                StepStatus::Running if step.review.as_ref().is_some_and(byob_protocol::Review::pending) => Some("reviewing…"),
                _ => None,
            };
            let files = (!step.changes.is_empty() && crate::layout::visible(ui.ctx(), "message.step_files", false)).then(|| {
                let n = step.changes.len();
                if n == 1 { "1 file".to_owned() } else { format!("{n} files") }
            });
            // One line: a long command must not widen the transcript. The title is cut short
            // enough to leave room for what follows it ("failed" ran past the edge, widening it).
            let small = egui::TextStyle::Small.resolve(ui.style());
            let gap = ui.spacing().item_spacing.x;
            let after: f32 = suffix
                .into_iter()
                .map(str::to_owned)
                .chain(files.clone())
                .map(|s| ui.painter().layout_no_wrap(s, small.clone(), t.text_faint).size().x + gap)
                .sum();
            let room = (ui.available_width() - after).max(24.0);
            ui.scope(|ui| {
                ui.set_max_width(room);
                ui.add(egui::Label::new(title).truncate()).on_hover_text(&step.title);
            });
            if let Some(s) = suffix {
                let r = ui.label(RichText::new(s).small().color(t.text_faint));
                if let Some(review) = &step.review {
                    r.on_hover_text(review.line());
                }
            }
            if let Some(text) = files {
                ui.label(RichText::new(text).small().color(t.accent));
            }
        })
        .body(|ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                icon(ui, t, Icon::Access(step.access), 12.0);
                ui.label(RichText::new(format!("{} · {}", step.tool, access_text(step.access))).small().color(t.text_dim));
            });
            if let Some(review) = &step.review {
                review_line(ui, t, review);
            }
            if let Some(p) = &step.preview {
                preview(ui, t, p);
            }
            if !step.detail.is_empty() && step.status.finished() {
                ui.add(egui::Label::new(RichText::new(&step.detail).small().monospace().color(t.text_dim)).selectable(true).wrap());
            }
            for change in &step.changes {
                // Wrapped: a long path in one row widened the chat (issue #6).
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(change_text(change)).small().color(t.text));
                    // A file of yours byob made or changed: keep it in the Library, live.
                    if let FileChange::Created { path } | FileChange::Modified { path } = change
                        && !path.starts_with(".byob")
                    {
                        keep_link(ui, t, path);
                    }
                });
            }
        });
}

/// What the reviewer said (Reviewed approvals): "Reviewed: …" quietly, a no or no decision
/// in the warning color.
fn review_line(ui: &mut egui::Ui, t: &Tokens, review: &byob_protocol::Review) {
    let color = if review.approved() || review.pending() { t.text_dim } else { t.warning };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), egui::Sense::hover());
        crate::icons::list_checks(ui.painter(), rect, color);
        ui.add(egui::Label::new(RichText::new(review.line()).small().color(color)).wrap());
    });
}

/// Where a "Keep in Library" click leaves its file's path for the app to send.
pub fn keep_live_id() -> egui::Id {
    egui::Id::unique("steps-keep-live-file")
}

fn change_text(c: &FileChange) -> String {
    match c {
        FileChange::Created { path } => format!("+ created {path}"),
        FileChange::Modified { path } => format!("~ changed {path}"),
        FileChange::Deleted { path } => format!("- deleted {path}"),
        FileChange::Moved { from, to } => format!("→ moved {from} to {to}"),
        FileChange::Other => "· another change".into(),
    }
}

/// What an access level means, in words.
pub fn access_text(a: ToolAccess) -> &'static str {
    match a {
        ToolAccess::Read => "reads files",
        ToolAccess::Write => "changes files",
        ToolAccess::Network => "uses the network",
        ToolAccess::Execute => "runs code",
    }
}

fn undo_row(ui: &mut egui::Ui, t: &Tokens, entry: &Entry) -> Option<ClientMsg> {
    let mut msg = None;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if entry.undone {
            ui.label(RichText::new("File changes undone").small().color(t.text_dim));
        } else if ui
            .add(egui::Button::new(RichText::new("Undo changes").small()))
            .on_hover_text("Put the files this reply changed back the way they were")
            .clicked()
        {
            msg = Some(ClientMsg::Undo { entry: entry.id });
        }
    });
    msg
}

// ---------------------------------------------------------------------------------------
// Approval card

/// The question on a card: the pending title, as a question.
pub fn card_question(step: &Step) -> String {
    let title = step.title.trim_end_matches(['.', '?', ' ']);
    format!("{title}?")
}

fn approval_card(ui: &mut egui::Ui, t: &Tokens, step: &Step, agent: Option<&str>) -> Option<ClientMsg> {
    let mut answer = None;
    let fill = mix(t.assistant_bubble, t.accent, 0.05);
    egui::Frame::new().fill(fill).stroke(Stroke::new(1.0, mix(t.border, t.accent, 0.6))).corner_radius(t.radius).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if let Some(agent) = agent {
            ui.label(RichText::new(format!("Subagent {agent} asks")).small().color(t.text_dim));
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            icon(ui, t, Icon::Waiting, 16.0);
            // Wrapped: a long command or path widened the chat (issue #6).
            ui.add(egui::Label::new(RichText::new(card_question(step)).family(bold_family()).size(t.text_size(15.0)).color(t.text_strong)).wrap());
        });
        ui.add_space(2.0);
        // The tool's own words: a plain line for what it does, its fields as the whole card.
        let words = step.ask.as_ref().and_then(|a| a.card.as_ref());
        if let Some(w) = words.filter(|w| !w.access.is_empty()) {
            ui.label(RichText::new(&w.access).small().color(t.text_dim));
        }
        if words.is_none() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let color = access_color(t, step.access);
                egui::Frame::new().fill(mix(t.assistant_bubble, color, 0.14)).corner_radius(t.round(8.0)).inner_margin(egui::Margin::symmetric(6, 1)).show(
                    ui,
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        icon(ui, t, Icon::Access(step.access), 12.0);
                        ui.label(RichText::new(access_text(step.access)).small().color(color));
                    },
                );
                ui.label(RichText::new(&step.tool).small().monospace().color(t.text_faint));
            });
        }
        ui.add_space(4.0);
        if let Some(ask) = &step.ask {
            if let Some(w) = &ask.warning {
                egui::Frame::new()
                    .fill(mix(t.assistant_bubble, t.danger, 0.12))
                    .stroke(Stroke::new(1.0, t.danger))
                    .corner_radius(t.round(4.0))
                    .inner_margin(t.pad(6.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(format!("⚠ {w}")).color(t.danger));
                    });
                ui.add_space(4.0);
            }
            if !ask.text.is_empty() {
                ui.add(egui::Label::new(RichText::new(&ask.text).color(t.text)).wrap());
            }
        }
        // Why the reviewer left it to you (Reviewed approvals).
        if let Some(review) = &step.review {
            review_line(ui, t, review);
            ui.add_space(4.0);
        }
        match &step.preview {
            Some(Preview::Args { fields, .. }) if words.is_some() => plain_fields(ui, t, fields),
            Some(p) => preview(ui, t, p),
            None if step.ask.is_some() => {}
            None if !step.detail.is_empty() => {
                code_frame(ui, t, |ui| {
                    ui.add(egui::Label::new(RichText::new(&step.detail).small().monospace().color(t.code_text)).selectable(true).wrap());
                });
            }
            None => {}
        }
        ui.add_space(6.0);
        // Wrapped: on a phone Deny ran off the screen.
        ui.horizontal_wrapped(|ui| {
            let allow_label = words.and_then(|w| w.allow.as_deref()).unwrap_or("Allow");
            let deny_label = words.and_then(|w| w.deny.as_deref()).unwrap_or("Deny");
            let allow = egui::Button::new(RichText::new(allow_label).color(t.on_accent).family(bold_family())).fill(t.accent);
            if ui.add(allow).clicked() {
                answer = Some(ApprovalAnswer::Allow);
            }
            // Questions are remembered by the tool; must-confirm calls are never granted.
            if step.ask.is_none() {
                if ui.button(format!("Always allow {}", step.tool)).on_hover_text("Don't ask again for this tool in this chat").clicked() {
                    answer = Some(ApprovalAnswer::Always);
                }
                if ui.button("…in every chat").on_hover_text(format!("Don't ask again for {} in any chat", step.tool)).clicked() {
                    answer = Some(ApprovalAnswer::AlwaysEverywhere);
                }
            }
            // A tool's own "Not now" isn't alarming; plain Deny is red.
            let deny =
                if words.is_some_and(|w| w.deny.is_some()) { RichText::new(deny_label).color(t.text) } else { RichText::new(deny_label).color(t.danger) };
            if ui.button(deny).clicked() {
                answer = Some(ApprovalAnswer::Deny);
            }
        });
    });
    answer.map(|answer| ClientMsg::Approve { step: step.id, answer })
}

/// A card's fields in the tool's own words (`Ask::card`): name and value at reading size,
/// the value wrapped in full (a routine's whole instructions), in a box that scrolls.
fn plain_fields(ui: &mut egui::Ui, t: &Tokens, fields: &[(String, String)]) {
    let id = ui.next_auto_id();
    egui::ScrollArea::vertical().id_salt(id).max_height(ARGS_MAX_HEIGHT * 1.5).min_scrolled_height(ARGS_MAX_HEIGHT * 1.5).auto_shrink([false, true]).show(
        ui,
        |ui| {
            let w = ui.available_width();
            // Names in a column beside their values; under them where that leaves too little room.
            let key_w = if w < 420.0 { 0.0 } else { 130.0 };
            for (k, v) in fields {
                if key_w == 0.0 {
                    ui.label(RichText::new(k).small().color(t.text_dim));
                    ui.add(egui::Label::new(RichText::new(v).color(t.text)).selectable(true).wrap());
                    ui.add_space(4.0);
                    continue;
                }
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(key_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(key_w);
                        ui.label(RichText::new(k).color(t.text_dim));
                    });
                    ui.allocate_ui_with_layout(egui::vec2(w - key_w - 8.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(w - key_w - 8.0);
                        ui.add(egui::Label::new(RichText::new(v).color(t.text)).selectable(true).wrap());
                    });
                });
                ui.add_space(3.0);
            }
        },
    );
}

/// A question the model asks (`ask_user`): its options as buttons, a field for the user's
/// own answer, and Skip. Answers are `AnswerQuestion`; Skip is a Deny.
fn question_card(ui: &mut egui::Ui, t: &Tokens, step: &Step, agent: Option<&str>) -> Option<ClientMsg> {
    let ask = step.ask.as_deref()?;
    let choice = ask.choice.as_ref()?;
    let mut msg = None;
    let fill = mix(t.assistant_bubble, t.accent, 0.05);
    egui::Frame::new().fill(fill).stroke(Stroke::new(1.0, mix(t.border, t.accent, 0.6))).corner_radius(t.radius).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let who = agent.map_or_else(|| "The assistant asks".to_owned(), |a| format!("Subagent {a} asks"));
        ui.label(RichText::new(who).small().color(t.text_dim));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            icon(ui, t, Icon::Waiting, 16.0);
            let q = if ask.text.is_empty() { &step.title } else { &ask.text };
            ui.add(egui::Label::new(RichText::new(q).family(bold_family()).size(t.text_size(15.0)).color(t.text_strong)).wrap());
        });
        ui.add_space(6.0);
        if !choice.options.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for o in &choice.options {
                    let b = egui::Button::new(RichText::new(o).color(t.on_accent)).fill(t.accent);
                    if ui.add(b).clicked() {
                        msg = Some(ClientMsg::AnswerQuestion { step: step.id, text: o.clone() });
                    }
                }
            });
            ui.add_space(4.0);
        }
        // Wrapped: on a phone the field, Send and Skip were wider than the card (issue #6).
        ui.horizontal_wrapped(|ui| {
            if choice.free_text {
                let id = egui::Id::unique(("byob-question", step.id));
                let mut text = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
                let hint = if choice.options.is_empty() { "Your answer" } else { "Or type your own answer" };
                let field = ui.add(egui::TextEdit::singleline(&mut text).hint_text(hint).desired_width((ui.available_width() - 120.0).max(120.0)));
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let send = ui.add_enabled(!text.trim().is_empty(), egui::Button::new("Send")).clicked();
                if (enter || send) && !text.trim().is_empty() {
                    msg = Some(ClientMsg::AnswerQuestion { step: step.id, text: text.trim().to_owned() });
                    text.clear();
                }
                ui.data_mut(|d| d.insert_temp(id, text));
            }
            if ui.button(RichText::new("Skip").color(t.text_dim)).on_hover_text("Let the assistant go on without an answer").clicked() {
                msg = Some(ClientMsg::Approve { step: step.id, answer: ApprovalAnswer::Deny });
            }
        });
    });
    msg
}

fn code_frame(ui: &mut egui::Ui, t: &Tokens, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(t.code_bg).stroke(Stroke::new(1.0, t.code_border)).corner_radius(t.round(4.0)).inner_margin(t.pad(6.0)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui);
    });
}

/// Human-readable byte count.
fn size_text(n: u64) -> String {
    #[allow(clippy::cast_precision_loss)] // display only
    let f = n as f64;
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", f / 1024.0)
    } else {
        format!("{:.1} MB", f / (1024.0 * 1024.0))
    }
}

/// One-line summary under the question, e.g. "new file · 47 B".
pub fn preview_summary(p: &Preview) -> String {
    match p {
        Preview::Write { path, bytes, replaces: true, .. } => format!("{path} · replaces the current file · {}", size_text(*bytes)),
        Preview::Write { path, bytes, replaces: false, .. } => format!("{path} · new file · {}", size_text(*bytes)),
        Preview::Move { moves, more } => {
            let n = moves.len().saturating_add(*more);
            if n == 1 { "1 item".into() } else { format!("{n} items") }
        }
        Preview::Delete { what, .. } => format!("{what} · goes to the trash, so it can be restored"),
        Preview::Args { .. } | Preview::Other => String::new(),
    }
}

fn more_line(ui: &mut egui::Ui, t: &Tokens, more: usize, what: &str) {
    if more > 0 {
        ui.label(RichText::new(format!("… {more} more {what}")).small().color(t.text_faint));
    }
}

fn diff_line(ui: &mut egui::Ui, t: &Tokens, l: &DiffLine) {
    let (mark, color, bg) = match l.kind {
        LineKind::Same => ("  ", t.code_text, None),
        LineKind::Added => ("+ ", t.success, Some(mix(t.code_bg, t.success, 0.12))),
        LineKind::Removed => ("- ", t.danger, Some(mix(t.code_bg, t.danger, 0.12))),
        LineKind::Skipped => {
            ui.label(RichText::new(format!("… {}", l.text)).small().italics().color(t.text_faint));
            return;
        }
    };
    let text = RichText::new(format!("{mark}{}", l.text)).monospace().small().color(color);
    let text = match bg {
        Some(bg) => text.background_color(bg),
        None => text,
    };
    ui.add(egui::Label::new(text).wrap());
}

/// Tallest an argument preview grows before it scrolls.
const ARGS_MAX_HEIGHT: f32 = 320.0;

fn preview(ui: &mut egui::Ui, t: &Tokens, p: &Preview) {
    let summary = preview_summary(p);
    if !summary.is_empty() {
        ui.label(RichText::new(summary).small().color(t.text_dim));
    }
    match p {
        Preview::Write { lines, more, replaces, .. } => {
            if lines.is_empty() {
                let text = if *replaces { "same content as now" } else { "empty file" };
                ui.label(RichText::new(text).small().color(t.text_faint));
                return;
            }
            code_frame(ui, t, |ui| {
                for l in lines {
                    diff_line(ui, t, l);
                }
                more_line(ui, t, *more, if *replaces { "changed lines" } else { "lines" });
            });
        }
        Preview::Move { moves, more } => code_frame(ui, t, |ui| {
            for (from, to) in moves {
                ui.add(egui::Label::new(RichText::new(format!("{from}  →  {to}")).monospace().small().color(t.code_text)).wrap());
            }
            more_line(ui, t, *more, "moves");
        }),
        Preview::Delete { path, .. } => code_frame(ui, t, |ui| {
            ui.add(egui::Label::new(RichText::new(path).monospace().small().color(t.code_text)).wrap());
        }),
        // A must-confirm card carries its arguments whole (up to 100 KB): they scroll.
        Preview::Args { fields, code, more } => {
            let id = ui.next_auto_id();
            egui::ScrollArea::vertical().id_salt(id).max_height(ARGS_MAX_HEIGHT).min_scrolled_height(ARGS_MAX_HEIGHT).auto_shrink([false, true]).show(
                ui,
                |ui| {
                    if let Some(code) = code {
                        code_frame(ui, t, |ui| {
                            ui.add(egui::Label::new(RichText::new(code).monospace().small().color(t.code_text)).selectable(true).wrap());
                        });
                    }
                    if !fields.is_empty() {
                        ui.add_space(2.0);
                        // Both columns wrap within the card: a grid grows to its widest cell, and
                        // a long path widened the chat (issue #6). Names get up to 40 %.
                        let gap = 10.0;
                        let avail = ui.available_width();
                        let font = egui::TextStyle::Small.resolve(ui.style());
                        let natural = fields.iter().map(|(k, _)| ui.painter().layout_no_wrap(k.clone(), font.clone(), t.text_dim).size().x).fold(0.0, f32::max);
                        let key_w = natural.ceil().min((avail * 0.4).floor()).max(1.0);
                        let value_w = (avail - key_w - gap).max(1.0);
                        egui::Grid::new(id.with("fields")).num_columns(2).spacing([gap, 2.0]).show(ui, |ui| {
                            for (k, v) in fields {
                                ui.allocate_ui(egui::vec2(key_w, 0.0), |ui| ui.add(egui::Label::new(RichText::new(k).small().color(t.text_dim)).wrap()));
                                ui.allocate_ui(egui::vec2(value_w, 0.0), |ui| {
                                    ui.add(egui::Label::new(RichText::new(v).small().color(t.text)).selectable(true).wrap());
                                });
                                ui.end_row();
                            }
                        });
                    }
                },
            );
            more_line(ui, t, *more, "arguments");
        }
        Preview::Other => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use byob_protocol::EntryRole;

    fn entry(steps: Vec<Step>) -> Entry {
        Entry {
            id: 1,
            role: EntryRole::Assistant,
            content: String::new(),
            reasoning: String::new(),
            done: false,
            error: None,
            stats: None,
            steps,
            undoable: false,
            undone: false,
            attachments: vec![],
        }
    }

    fn step(id: u64, status: StepStatus) -> Step {
        Step {
            id,
            tool: "write_file".into(),
            title: "Write a.txt".into(),
            access: ToolAccess::Write,
            status,
            detail: "{}".into(),
            changes: vec![],
            at: 0,
            preview: None,
            media: vec![],
            artifacts: vec![],
            delegation: None,
            ask: None,
            views: vec![],
            review: None,
        }
    }

    fn at(id: u64, at: usize) -> Step {
        Step { at, ..step(id, StepStatus::Done) }
    }

    #[test]
    fn apply_and_awaiting() {
        let mut entries = vec![entry(vec![])];
        apply(&mut entries, 1, step(5, StepStatus::Waiting));
        assert!(awaiting_approval(&entries));
        apply(&mut entries, 1, step(5, StepStatus::Done));
        assert!(!awaiting_approval(&entries));
        apply(&mut entries, 99, step(6, StepStatus::Waiting));
        assert_eq!(entries[0].steps.len(), 1);
        apply_undo(&mut entries, 1, true, false);
        assert!(entries[0].undoable);
        // A subagent's card counts too.
        let mut parent = step(7, StepStatus::Running);
        parent.delegation = Some(Box::new(Delegation { agent: "explorer".into(), steps: vec![step(8, StepStatus::Waiting)], ..Default::default() }));
        apply(&mut entries, 1, parent);
        assert!(awaiting_approval(&entries));
        assert_ne!(delegation_key(1), 1);
    }

    #[test]
    fn segments_interleave_text_and_steps() {
        let text = "Let me look.\n\nFound it. Writing now.\n\nDone!";
        let steps = [at(1, 12), at(2, 36), at(3, 36)];
        let segs = segments(text, &steps);
        assert_eq!(
            segs,
            [
                Segment::Text { part: 0, text: "Let me look." },
                Segment::Steps(0..1),
                Segment::Text { part: 1, text: "Found it. Writing now." },
                Segment::Steps(1..3),
                Segment::Text { part: 2, text: "Done!" },
            ]
        );
    }

    #[test]
    fn segments_steps_first_and_no_text() {
        assert_eq!(segments("", &[at(1, 0), at(2, 0)]), [Segment::Steps(0..2)]);
        assert_eq!(segments("Hi", &[]), [Segment::Text { part: 0, text: "Hi" }]);
        assert_eq!(segments("\n\n", &[at(1, 0)]), [Segment::Steps(0..1)]);
        assert!(segments("", &[]).is_empty());
    }

    #[test]
    fn segments_survive_hostile_offsets() {
        // past the end, backwards, and inside a multi-byte char
        let text = "héllo wörld";
        let segs = segments(text, &[at(1, 2), at(2, 1), at(3, 999)]);
        assert_eq!(segs, [Segment::Text { part: 0, text: "h" }, Segment::Steps(0..2), Segment::Text { part: 1, text: "éllo wörld" }, Segment::Steps(2..3),]);
        let all: usize = segs.iter().map(|s| if let Segment::Text { text, .. } = s { text.len() } else { 0 }).sum();
        assert_eq!(all, text.len());
    }

    #[test]
    fn streaming_parts_are_prefix_stable() {
        // while streaming, a text part only ever grows, so the markdown cache stays valid
        let steps = [at(1, 5)];
        let mut prev: Vec<String> = Vec::new();
        let full = "Hello\n\nworld, again";
        for end in 0..=full.len() {
            let Some(content) = full.get(..end) else { continue };
            let texts: Vec<String> =
                segments(content, &steps).iter().filter_map(|s| if let Segment::Text { text, .. } = s { Some((*text).to_owned()) } else { None }).collect();
            for (a, b) in prev.iter().zip(&texts) {
                assert!(b.starts_with(a.as_str()), "{a:?} -> {b:?}");
            }
            prev = texts;
        }
    }

    #[test]
    fn questions_and_summaries() {
        assert_eq!(card_question(&step(1, StepStatus::Waiting)), "Write a.txt?");
        let p = Preview::Write { path: "a.md".into(), bytes: 2048, replaces: false, lines: vec![], more: 0 };
        assert_eq!(preview_summary(&p), "a.md · new file · 2.0 KB");
        let p = Preview::Delete { path: "old.csv".into(), what: "file, 3 B".into() };
        assert!(preview_summary(&p).contains("trash"));
    }

    #[test]
    fn renders_everything_without_clicks() {
        let ctx = egui::Context::default();
        let mut waiting = step(3, StepStatus::Waiting);
        waiting.preview = Some(Preview::Write {
            path: "a.txt".into(),
            bytes: 3,
            replaces: true,
            lines: vec![
                DiffLine { kind: LineKind::Skipped, text: "3 unchanged lines".into() },
                DiffLine { kind: LineKind::Removed, text: "old".into() },
                DiffLine { kind: LineKind::Added, text: "new".into() },
            ],
            more: 2,
        });
        let mut args = step(4, StepStatus::Waiting);
        args.access = ToolAccess::Execute;
        args.preview = Some(Preview::Args { fields: vec![("cwd".into(), "/tmp".into())], code: Some("ls -la".into()), more: 1 });
        let mut moving = step(5, StepStatus::Running);
        moving.preview = Some(Preview::Move { moves: vec![("a".into(), "b".into())], more: 0 });
        let mut e = entry(vec![step(1, StepStatus::Done), step(2, StepStatus::Failed), waiting, args, moving, step(6, StepStatus::Denied)]);
        e.content = "Some **text** first".into();
        for (i, s) in e.steps.iter_mut().enumerate() {
            s.at = i * 3;
        }
        let mut cache = markdown::Cache::default();
        for tokens in [Tokens::dark(), Tokens::light()] {
            let mut answer = Some(ClientMsg::Cancel);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                answer = body(ui, &tokens, &e, false, &mut cache, &mut |_, _| {});
                waiting_badge(ui, &tokens);
            });
            out.textures_delta.clear();
            assert_eq!(answer, None);
        }
        e.done = true;
        e.undoable = true;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(body(ui, &Tokens::dark(), &e, false, &mut cache, &mut |_, _| {}), None);
        });
        out.textures_delta.clear();
    }

    /// Reviewed approvals: a call the reviewer approved says "reviewed" on its row and why
    /// in it; a card the reviewer left to the user says why it did.
    #[test]
    fn reviewed_steps_say_so_and_cards_say_why_the_reviewer_left_them() {
        use byob_protocol::{Review, ReviewDecision};
        let ctx = egui::Context::default();
        let mut done = step(9, StepStatus::Done);
        done.review = Some(Review { decision: ReviewDecision::Approve, reason: "builds the project".into() });
        let mut texts = Vec::new();
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let id = ui.make_persistent_id(("step", done.id));
                let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
                state.set_open(true);
                state.store(ui.ctx());
                row(ui, &Tokens::dark(), &done);
            });
            out.textures_delta.clear();
            texts = crate::plugins::tests::texts_of(&out);
        }
        let has = |texts: &[(String, egui::Rect)], s: &str| texts.iter().any(|(t, _)| t == s);
        assert!(has(&texts, "reviewed") && has(&texts, "Reviewed: builds the project"), "{texts:?}");

        // While the reviewer is asked, the row says so: the call isn't running yet.
        let mut asking = step(12, StepStatus::Running);
        asking.review = Some(Review { decision: ReviewDecision::Pending, reason: String::new() });
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let id = ui.make_persistent_id(("step", asking.id));
                let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
                state.set_open(true);
                state.store(ui.ctx());
                row(ui, &Tokens::dark(), &asking);
            });
            out.textures_delta.clear();
            texts = crate::plugins::tests::texts_of(&out);
        }
        assert!(has(&texts, "reviewing…") && has(&texts, "The reviewer is checking this call; it hasn't run yet"), "{texts:?}");
        assert!(!has(&texts, "reviewed"), "{texts:?}");

        let mut waiting = step(10, StepStatus::Waiting);
        waiting.review = Some(Review { decision: ReviewDecision::Deny, reason: "it deletes files outside the project".into() });
        let e = entry(vec![waiting]);
        let mut cache = markdown::Cache::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            body(ui, &Tokens::dark(), &e, false, &mut cache, &mut |_, _| {});
        });
        out.textures_delta.clear();
        let texts = crate::plugins::tests::texts_of(&out);
        assert!(has(&texts, "The reviewer said no: it deletes files outside the project") && has(&texts, "Allow"), "{texts:?}");
        // Without a review, neither shows.
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            body(ui, &Tokens::dark(), &entry(vec![step(11, StepStatus::Waiting)]), false, &mut cache, &mut |_, _| {});
        });
        out.textures_delta.clear();
        assert!(!crate::plugins::tests::texts_of(&out).iter().any(|(t, _)| t.contains("reviewer")));
    }

    /// Regression: on a phone the approval card's buttons ran off the screen, Deny first.
    #[test]
    fn an_approval_cards_buttons_stay_on_a_phone_screen() {
        use egui::{Pos2, Rect};
        let ctx = egui::Context::default();
        let mut waiting = step(3, StepStatus::Waiting);
        waiting.tool = "write_file_with_a_long_name".into();
        let e = entry(vec![waiting]);
        let mut cache = markdown::Cache::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 800.0));
        let mut texts = Vec::new();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                body(ui, &Tokens::dark(), &e, false, &mut cache, &mut |_, _| {});
            });
            out.textures_delta.clear();
            texts = crate::plugins::tests::texts_of(&out);
        }
        for label in ["Allow", "Always allow write_file_with_a_long_name", "…in every chat", "Deny"] {
            let r = texts.iter().find(|(s, _)| s == label).unwrap_or_else(|| panic!("no {label:?} in {texts:?}")).1;
            assert!(screen.contains_rect(r), "{label:?} at {r:?} is off the {screen:?}");
        }
    }

    /// Regression: a failed step with a long title put "failed" past the edge, which
    /// widened the whole transcript (its text ran off the right side of the window).
    #[test]
    fn a_long_failed_steps_row_stays_in_the_window() {
        use egui::{Pos2, Rect};
        let ctx = egui::Context::default();
        let long = "Remembered: User runs byob against a local OpenAI-compatible model server and cares about KV cache reuse across turns";
        let mut failed = step(1, StepStatus::Failed);
        failed.title = long.into();
        let mut denied = step(2, StepStatus::Denied);
        denied.title = long.into();
        let e = entry(vec![failed, denied]);
        let mut cache = markdown::Cache::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 800.0));
        let mut texts = Vec::new();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                body(ui, &Tokens::dark(), &e, false, &mut cache, &mut |_, _| {});
            });
            out.textures_delta.clear();
            texts = crate::plugins::tests::texts_of(&out);
        }
        for label in ["failed", "not run"] {
            let r = texts.iter().find(|(s, _)| s == label).unwrap_or_else(|| panic!("no {label:?} in {texts:?}")).1;
            assert!(screen.contains_rect(r), "{label:?} at {r:?} is off the {screen:?}");
        }
    }

    #[test]
    fn a_question_card_sends_the_choice_the_typed_answer_or_skip() {
        use egui::{Event, Pos2, Rect};
        let ctx = egui::Context::default();
        let mut q = step(7, StepStatus::Waiting);
        q.tool = "ask_user".into();
        q.access = ToolAccess::Read;
        q.ask = Some(Box::new(byob_protocol::Ask {
            text: "Which units?".into(),
            warning: None,
            always: true,
            choice: Some(byob_protocol::Choice { options: vec!["Metric".into(), "Imperial".into()], free_text: true, answer: None }),
            card: None,
        }));
        let e = entry(vec![q]);
        let mut cache = markdown::Cache::default();
        let t = Tokens::dark();
        let mut run = |events: Vec<Event>| {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 900.0))), events, ..Default::default() };
            let mut sent = None;
            let mut out = ctx.run_ui(input, |ui| sent = body(ui, &t, &e, false, &mut cache, &mut |_, _| {}));
            out.textures_delta.clear();
            (crate::plugins::tests::texts_of(&out), sent)
        };
        run(vec![]);
        let (texts, _) = run(vec![]);
        let at = |label: &str| texts.iter().find(|(s, _)| s == label).unwrap_or_else(|| panic!("no {label:?} in {texts:?}")).1.center();
        assert!(texts.iter().any(|(s, _)| s == "Which units?"));
        assert!(!texts.iter().any(|(s, _)| s == "Allow"), "no Allow on a question");
        let press = |p: Pos2, down| Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: down, modifiers: egui::Modifiers::NONE };
        let click = |run: &mut dyn FnMut(Vec<Event>) -> (crate::plugins::tests::Texts, Option<ClientMsg>), p: Pos2| {
            run(vec![Event::PointerMoved(p), press(p, true)]);
            run(vec![press(p, false)]).1
        };
        assert_eq!(click(&mut run, at("Imperial")), Some(ClientMsg::AnswerQuestion { step: 7, text: "Imperial".into() }));
        assert_eq!(click(&mut run, at("Skip")), Some(ClientMsg::Approve { step: 7, answer: ApprovalAnswer::Deny }));
        // Type an answer of their own and press Enter.
        click(&mut run, at("Or type your own answer"));
        run(vec![Event::Text("Both, please".into())]);
        let enter = Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        assert_eq!(run(vec![enter]).1, Some(ClientMsg::AnswerQuestion { step: 7, text: "Both, please".into() }));
    }

    /// Regression: a must-confirm card low in a long chat (little of the first screen left
    /// below it) squeezed its fields into a box a few lines tall, so a new routine's card
    /// hid "Tells you" and "If byob is closed" behind a scroll nobody saw. The card is as
    /// tall wherever it sits.
    #[test]
    fn a_confirm_cards_fields_dont_shrink_low_in_a_chat() {
        use egui::{Pos2, Rect};
        let mut card = step(3, StepStatus::Waiting);
        card.tool = "create_routine".into();
        card.ask = Some(Box::new(byob_protocol::Ask {
            text: "Create the routine Paris weather?".into(),
            card: Some(byob_protocol::CardWords { access: "Sets up a routine".into(), allow: Some("Create routine".into()), deny: Some("Not now".into()) }),
            ..Default::default()
        }));
        let fields = ["Routine", "When", "Does", "It can", "It can't", "Tells you", "If byob is closed"].map(|k| (k.to_owned(), format!("{k}: a value")));
        let mut args = step(4, StepStatus::Waiting);
        args.access = ToolAccess::Execute;
        args.preview = Some(Preview::Args { fields: fields.to_vec(), code: Some("ls -la\npwd\n".into()), more: 0 });
        card.preview = Some(Preview::Args { fields: fields.to_vec(), code: None, more: 0 });
        for s in [card, args] {
            let e = entry(vec![s]);
            let height = |above: f32| {
                let ctx = egui::Context::default();
                let mut cache = markdown::Cache::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 800.0));
                let mut h = 0.0;
                for _ in 0..2 {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        ui.add_space(above);
                        h = ui.scope(|ui| body(ui, &Tokens::dark(), &e, false, &mut cache, &mut |_, _| {})).response.rect.height();
                    });
                    out.textures_delta.clear();
                }
                h
            };
            let (top, low) = (height(0.0), height(760.0));
            assert!(low >= top - 1.0, "{}: {top} tall at the top, {low} low in the chat", e.steps[0].tool);
            assert!(top < 400.0, "{}: a short card stays short ({top})", e.steps[0].tool);
        }
    }

    /// A long run of tool rows scrolls in a box about [`MAX_ROWS`] tall; a short one doesn't.
    #[test]
    fn many_tool_rows_scroll_in_a_box() {
        let height = |n: u64| {
            let mut e = entry((0..n).map(|i| Step { title: format!("Step {i}"), ..step(i + 1, StepStatus::Done) }).collect());
            e.done = true;
            let ctx = egui::Context::default();
            let mut cache = markdown::Cache::default();
            let mut h = 0.0;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let r = ui.scope(|ui| body(ui, &Tokens::dark(), &e, false, &mut cache, &mut |_, _| {}));
                h = r.response.rect.height();
            });
            out.textures_delta.clear();
            h
        };
        let (eight, nine, forty) = (height(8), height(9), height(40));
        assert!(nine < eight * 1.2 && forty < eight * 1.2, "8 rows {eight}, 9 rows {nine}, 40 rows {forty}");
        assert!(height(3) < eight * 0.6, "a few rows are just rows");
    }
}
