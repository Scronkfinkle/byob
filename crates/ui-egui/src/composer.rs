//! The composer: one rounded field holding the attachment chips, the message text (growing
//! with what is typed, then scrolling) with the paperclip on its left and the send control on
//! its right, on one line until the text grows (then they keep to its bottom edge). The text is
//! Markdown, styled as it is typed ([`crate::compose_md`]). Send is a round arrow, muted until there is something
//! to send and filled with the accent once there is; while a reply runs the same spot is
//! Stop, with Send (Enter: to the reply, which reads it at its next step) and Queue (Alt+Enter:
//! for after the reply) beside it once something is typed (only Queue, the Enter, with an
//! engine that can't steer), and while a queued message is being
//! edited it is Save (with Cancel beside it). The queue list sits above the field and the `/`
//! menu pops up from it.

use byob_protocol::{ClientMsg, NoticeLevel};
use egui::{Color32, Margin, Rect, Response, Sense, Stroke, Ui, vec2};

use crate::theme::Tokens;
use crate::{ByobApp, icons, readable_column, slash};

/// Lines of text the field grows to before it scrolls.
const MAX_LINES: f32 = 10.0;

/// The share of the window height the text may take before it scrolls.
const MAX_SHARE: f32 = 0.38;

/// Where the composer was last drawn, and how its send control looked (tests).
#[derive(Debug, Clone, Copy)]
pub struct Rects {
    /// The rounded field around it all.
    pub frame: Rect,
    /// The text area.
    pub field: Rect,
    pub attach: Rect,
    /// The rightmost control: Send, Stop or Save.
    pub send: Rect,
    /// The control beside it: Send (to the running reply), Queue or Cancel (`Rect::NOTHING`
    /// when there is none).
    pub second: Rect,
    /// Queue, beside Send while a reply runs (`Rect::NOTHING` otherwise).
    pub third: Rect,
    /// A new chat's "where it works" picker under the field (`Rect::NOTHING` otherwise).
    pub place: Rect,
    /// The mic, rightmost when not busy (`Rect::NOTHING` otherwise).
    pub mic: Rect,
    /// The mode chip under the field (`Rect::NOTHING` until the chat's settings arrive).
    pub mode: Rect,
    /// The send control's fill: the accent when it is the thing Enter does.
    pub send_fill: Color32,
}

impl Default for Rects {
    fn default() -> Self {
        Self {
            frame: Rect::NOTHING,
            field: Rect::NOTHING,
            attach: Rect::NOTHING,
            send: Rect::NOTHING,
            second: Rect::NOTHING,
            third: Rect::NOTHING,
            place: Rect::NOTHING,
            mode: Rect::NOTHING,
            mic: Rect::NOTHING,
            send_fill: Color32::TRANSPARENT,
        }
    }
}

/// The height of the controls along the field's bottom edge (and the send circle's diameter).
pub fn control_size(ui: &Ui) -> f32 {
    (icons::button_height(ui) + 8.0).round()
}

impl ByobApp {
    pub(crate) fn composer(&mut self, ui: &mut Ui) {
        crate::fluid::region(ui, "composer", |ui| self.composer_inner(ui))
    }

    fn composer_inner(&mut self, ui: &mut Ui) {
        let t = self.tokens;
        ui.add_space(t.pad(6.0));
        readable_column(ui, &t, |ui| self.composer_column(ui, &t));
        ui.add_space(t.pad(8.0));
    }

    /// Under a new chat's field: where it will work. A project (its folder and settings),
    /// or no project (a folder of its own that byob keeps, which can become a project later).
    /// The chat's first message fixes the choice.
    pub(crate) fn where_picker(&mut self, ui: &mut Ui, t: &Tokens, room: f32) {
        use crate::menu;
        let unattached_ok = self.engine_has(byob_protocol::version::CAP_UNATTACHED);
        let here = self.sidebar.current_workspace().map(|w| (w.id.clone(), w.name.clone()));
        let label = here.as_ref().map_or_else(|| "Choose folder".to_owned(), |(_, name)| name.clone());
        let paint: icons::Paint = icons::folder;
        let button = crate::chatbar::place_chip(ui, t, paint, &label, room);
        let button = crate::tip::note(button, t, "Where this chat works", "A project's folder, or none. The first message fixes it");
        self.composer_rects.place = button.rect;
        let workspaces: Vec<(String, String)> = self.sidebar.listed_workspaces().iter().take(12).map(|w| (w.id.clone(), w.name.clone())).collect();
        let mut items: Vec<(&str, Option<&str>)> = vec![("Just chat, files stay with byob", None), ("Projects", None), ("Open a folder", None)];
        items.extend(workspaces.iter().map(|(_, n)| (n.as_str(), None)));
        let width = menu::fit(ui, &items).max(240.0);
        let mut send = None;
        let mut open_folder = false;
        menu::from_left(&button, t, width).show(|ui| {
            menu::tighten(ui);
            // Not picking a folder: say what that means, not where byob keeps things.
            if unattached_ok
                && crate::chatbar::row_with_note(ui, t, "No folder", "Just chat, files stay with byob", false)
                    .on_hover_text("Nothing on your disk is touched. Anything it makes is kept by byob; turn the chat into a project any time")
                    .clicked()
            {
                send = Some(ClientMsg::NewUnattachedChat);
                ui.close();
            }
            if !workspaces.is_empty() {
                menu::heading(ui, t, "Projects");
                for (id, name) in &workspaces {
                    let mark = (here.as_ref().map(|(h, _)| h) == Some(id)).then_some("✓");
                    if menu::item(ui, t, Some(icons::folder), name, mark).clicked() {
                        send = Some(ClientMsg::NewChat { workspace: Some(id.clone()) });
                        ui.close();
                    }
                }
            }
            menu::separator(ui, t);
            if menu::item(ui, t, Some(icons::folder_plus), "Open a folder", None).clicked() {
                open_folder = true;
                ui.close();
            }
        });
        if let Some(msg) = send {
            self.conn.send(msg);
        }
        if open_folder {
            self.workspaces.open_new(byob_protocol::workspace::EnvKind::Auto);
        }
    }

    fn composer_column(&mut self, ui: &mut Ui, t: &Tokens) {
        if let Some(left) = self.notices.prune(web_time::Instant::now()) {
            ui.ctx().request_repaint_after(left);
        }
        for (level, text) in self.notices.iter() {
            let color = if *level == NoticeLevel::Error { t.danger } else { t.text_dim };
            ui.label(egui::RichText::new(text).color(color));
        }
        let id = egui::Id::unique("composer");
        // Frames left in which the field scrolls to show the cursor (egui does it after typing,
        // not when a long draft is put in): a few, while the field grows to its height.
        let reveal_id = id.with("reveal-cursor");
        let mut reveal = ui.data(|d| d.get_temp::<u8>(reveal_id)).unwrap_or(0);
        if std::mem::take(&mut self.focus_composer) {
            // The text was just put in (a chat's draft, a starter, a scripted draft): the cursor
            // goes to its end.
            let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            let end = egui::text::CCursor::new(self.input.chars().count());
            state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
            egui::TextEdit::store_state(ui.ctx(), id, state);
            ui.memory_mut(|m| m.request_focus(id));
            reveal = 2;
        }
        // Enter sends (to the running reply, or queues); Shift+Enter inserts a newline (consume
        // Enter before the editor sees it). Escape stops editing a queued message. While the
        // `/` menu is open it takes ↑/↓/Enter/Tab/Esc instead.
        let focused = ui.memory(|m| m.has_focus(id));
        let commands: Vec<byob_protocol::SlashItem> = slash::matches(self.plugins.slash(), &self.input).into_iter().cloned().collect();
        // egui drops the focus on Esc before we see the key: the menu still takes that Esc.
        let escaped = !focused && self.slash.had_focus && ui.input(|i| i.key_pressed(egui::Key::Escape));
        let menu = self.slash.open(&self.input, commands.len()) && (focused || escaped);
        self.slash.had_focus = focused;
        let mut picked = if menu { self.slash.keys(ui, &self.input, commands.len()) } else { None };
        if escaped && menu {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let enter = focused && !menu && ui.input_mut(consume_plain_enter);
        // Cmd/Ctrl+B and +I wrap the selection in `**` / `*` (or unwrap it).
        let wrap = if focused && !menu {
            ui.input_mut(|i| {
                if i.consume_key(egui::Modifiers::COMMAND, egui::Key::B) {
                    Some("**")
                } else if i.consume_key(egui::Modifiers::COMMAND, egui::Key::I) {
                    Some("*")
                } else {
                    None
                }
            })
        } else {
            None
        };
        if let Some(marker) = wrap {
            let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            let end = egui::text::CCursor::new(self.input.chars().count());
            let [a, b] = state.cursor.char_range().unwrap_or(egui::text::CCursorRange::one(end)).sorted_cursors();
            let (text, sel) = crate::compose_md::toggle(&self.input, a.index.0..b.index.0, marker);
            self.input = text;
            let range = egui::text::CCursorRange::two(egui::text::CCursor::new(sel.start), egui::text::CCursor::new(sel.end));
            state.cursor.set_char_range(Some(range));
            egui::TextEdit::store_state(ui.ctx(), id, state);
        }
        let busy = self.busy();
        let editing = self.queue.editing;
        // While a reply runs, Enter sends to it (it reads the message at its next step) where
        // the engine can, and Alt+Enter (or Queue) keeps it for after the reply.
        let steer_ok = busy && editing.is_none() && self.engine_has(byob_protocol::queue::CAP_STEER);
        let mut queue_it = steer_ok && focused && !menu && ui.input_mut(consume_alt_enter);
        let mut send = enter;
        let mut cancel_edit = editing.is_some() && focused && !menu && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let actions = self.queue.show(ui, t);
        self.queue_actions(actions);
        // A room's chat: @ and the start of a member's name offers it (Tab takes the first).
        let origin = self.sidebar.current().and_then(|c| c.origin.clone());
        let members: Vec<String> = self
            .companions
            .room_of_origin(origin.as_deref())
            .map(|r| r.room.members.iter().filter_map(|m| self.companions.get(m).map(|v| v.companion.name.clone())).collect())
            .unwrap_or_default();
        let mention: Vec<String> = crate::companions::rooms::mention_query(&self.input)
            .map(|q| crate::companions::rooms::mention_matches(q, &members).into_iter().cloned().collect())
            .unwrap_or_default();
        if !mention.is_empty() && !menu {
            let tab = focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab));
            let shown: Vec<&String> = mention.iter().collect();
            if let Some(name) = crate::companions::rooms::mention_chips(ui, t, &shown, tab) {
                self.input = crate::companions::rooms::insert_mention(&self.input, &name);
                self.focus_composer = true;
            }
            ui.add_space(t.pad(4.0));
        }

        // Something to send (attachments wait until they have finished uploading).
        let has_content = !self.input.trim().is_empty() || self.uploads.has_ready();
        let ready = has_content && !self.uploads.busy();
        let d = control_size(ui);
        let (outer_radius, _) = radii(t, d);
        // The box is gently rounded; its buttons stay round (square only with corners off).
        let control_radius = t.round(d / 2.0).min(d / 2.0);
        // A filled field, a touch lighter than the page in dark themes: a surface, not an outline.
        let fill = if t.dark { crate::theme::mix(t.field_bg, Color32::WHITE, 0.055) } else { t.field_bg };
        let frame = egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(FRAME_STROKE, t.field_border))
            .corner_radius(outer_radius)
            .inner_margin(Margin::same(FRAME_MARGIN));
        let mut prepared = frame.begin(ui);
        let mut rects = Rects::default();
        {
            let ui = &mut prepared.content_ui;
            ui.set_min_width(ui.available_width());
            if self.uploads.chips(ui, t) {
                ui.add_space(t.pad(4.0));
            }
            // One row: paperclip, the text, the send control. One line of text is as tall as
            // the controls; longer text grows the row and the controls stay on its bottom edge.
            // egui lays out in one pass, so the row takes the text's height from the last frame.
            let height_id = id.with("row-height");
            let row_height = ui.data(|data| data.get_temp::<f32>(height_id)).unwrap_or(d).max(d);
            let line = ui.text_style_height(&egui::TextStyle::Body);
            #[allow(clippy::cast_possible_truncation)] // a few points
            let pad_y = ((d - line) / 2.0).clamp(0.0, 40.0).floor() as i8;
            let max_height = max_height(line, f32::from(pad_y), ui.ctx().content_rect().height(), d);
            // Placed by hand inside the row: nested egui layouts would put the scroll area
            // below a fixed-height row.
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_height), Sense::hover());
            let gap = 6.0;
            // Without the paperclip (the layout's `composer.attach`) the text starts at the left.
            let text_left = if crate::layout::visible(ui.ctx(), "composer.attach", false) {
                let attach_rect = Rect::from_min_size(egui::pos2(row.left(), row.bottom() - d), vec2(d, d));
                rects.attach = ui.scope_builder(egui::UiBuilder::new().max_rect(attach_rect), |ui| self.add_menu(ui, t, d, control_radius)).inner.rect;
                attach_rect.right() + gap
            } else {
                row.left() + gap
            };
            let controls_rect = Rect::from_min_max(egui::pos2(text_left, row.bottom() - d), row.max);
            let controls_left = ui
                .scope_builder(egui::UiBuilder::new().max_rect(controls_rect).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    if editing.is_some() {
                        let save = crate::tip::keys(pill(ui, t, "Save", d, control_radius, true), t, &[("Save the queued message", &[crate::tip::ENTER])]);
                        send |= save.clicked();
                        rects.send = save.rect;
                        rects.send_fill = t.accent;
                        let cancel = crate::tip::keys(pill(ui, t, "Cancel", d, control_radius, false), t, &[("Stop editing", &["Esc"])]);
                        cancel_edit |= cancel.clicked();
                        rects.second = cancel.rect;
                    } else if busy {
                        // Stop is the strong one until there's a follow-up to queue.
                        let fill = if ready { t.button_bg } else { t.text_strong };
                        let icon = if ready { t.text_strong } else { t.field_bg };
                        let stop = crate::tip::note(
                            round_button(ui, t, d, control_radius, fill, icon, icons::stop, true),
                            t,
                            "Stop the reply",
                            "What it wrote so far stays",
                        );
                        if stop.clicked() {
                            self.conn.send(ClientMsg::Cancel);
                        }
                        rects.send = stop.rect;
                        rects.send_fill = fill;
                        if ready && steer_ok {
                            let steer = crate::tip::keys(
                                pill(ui, t, "Send", d, control_radius, true),
                                t,
                                &[("Send to the reply: it reads this at its next step", &[crate::tip::ENTER])],
                            );
                            send |= steer.clicked();
                            rects.second = steer.rect;
                            let alt = crate::tip::alt(ui.ctx());
                            let queue = crate::tip::keys(
                                pill(ui, t, "Queue", d, control_radius, false),
                                t,
                                &[("Send when the reply is done", &[alt, crate::tip::ENTER])],
                            );
                            queue_it |= queue.clicked();
                            rects.third = queue.rect;
                        } else if ready {
                            let queue =
                                crate::tip::keys(pill(ui, t, "Queue", d, control_radius, true), t, &[("Send when the reply is done", &[crate::tip::ENTER])]);
                            send |= queue.clicked();
                            rects.second = queue.rect;
                        }
                    } else {
                        // Right to left: the mic at the end; "↵" beside it once there is
                        // something to send; while listening, the voice just left of them.
                        let listening = self.voice.is_some();
                        let m = crate::chatbar::mic_button(ui, t, d, control_radius, listening);
                        if m.clicked() {
                            self.toggle_voice(ui.ctx());
                        }
                        rects.mic = m.rect;
                        if has_content || self.uploads.busy() {
                            let b = crate::chatbar::send_glyph(ui, t, d, control_radius, ready);
                            let b = if ready {
                                let sh = crate::tip::shift(ui.ctx());
                                crate::tip::keys(b, t, &[("Send", &[crate::tip::ENTER]), ("New line", &[sh, crate::tip::ENTER])])
                            } else {
                                crate::tip::note(b, t, "Waiting for the files", "Send works once they've uploaded")
                            };
                            send |= b.clicked();
                            rects.send = b.rect;
                            rects.send_fill = if ready { t.text_strong } else { t.text_faint };
                        } else {
                            rects.send = m.rect;
                            rects.send_fill = t.button_bg;
                        }
                        if let Some(started) = self.voice {
                            let secs = ui.input(|i| i.time) - started;
                            let (r, _) = ui.allocate_exact_size(vec2(132.0, d), Sense::hover());
                            crate::chatbar::wave(ui, t, r, secs);
                            ui.ctx().request_repaint();
                        }
                    }
                    ui.min_rect().left()
                })
                .inner;
            // The text takes what's left between the paperclip and the controls.
            let text_rect = Rect::from_min_max(egui::pos2(text_left, row.top()), egui::pos2((controls_left - gap).max(text_left + 40.0), row.bottom()));
            ui.scope_builder(egui::UiBuilder::new().max_rect(text_rect).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
                // What the box is for, with its keys where the layout shows them (they're
                // also in the buttons' tooltips); shorter where the long one would wrap.
                let run_chat = origin.as_deref().is_some_and(|o| byob_types::origin::Origin::parse(o).routine().is_some());
                // A companion's chat: you write to it, by name.
                let to = self.companions.of_origin(origin.as_deref()).map(|v| v.companion.name.clone());
                let in_room = self.companions.room_of_origin(origin.as_deref()).is_some();
                let named = to.as_ref().map(|n| (format!("Message {n}…  (Enter to send, Shift+Enter for a new line)"), format!("Message {n}…")));
                let (long, short, tiny) = match (editing.is_some(), busy) {
                    (true, _) => ("Edit the queued message…  (Enter to save, Esc to cancel)", "Edit the queued message…", "Edit…"),
                    (false, true) if steer_ok => ("Add to the reply…  (Enter: it reads this next; Alt+Enter: after it)", "Add to the reply…", "Add…"),
                    (false, true) => ("Queue a follow-up…  (Enter to queue, Shift+Enter for a new line)", "Queue a follow-up…", "Queue…"),
                    // A routine's run: you're here to ask about it.
                    (false, false) if run_chat => ("Ask about this run…  (Enter to send, Shift+Enter for a new line)", "Ask about this run…", "Ask…"),
                    (false, false) if named.is_some() => ("", "", "Message…"),
                    (false, false) if in_room => ("Message the room…  (@ a name to pick who answers)", "Message the room…", "Message…"),
                    (false, false) => ("Message byob…  (Enter to send, Shift+Enter for a new line)", "Message byob…", "Message…"),
                };
                let (long, short) = match (&named, editing.is_some() || busy) {
                    (Some((l, s)), false) => (l.as_str(), s.as_str()),
                    _ => (long, short),
                };
                let keys = crate::layout::visible(ui.ctx(), "composer.keys", false);
                let room = ui.available_width() - 8.0;
                let fits = |hint: &str| ui.painter().layout_no_wrap(hint.to_owned(), egui::TextStyle::Body.resolve(ui.style()), t.text).size().x <= room;
                let hint = [long].into_iter().filter(|_| keys).chain([short]).find(|h| fits(h)).unwrap_or(tiny);
                let input = &mut self.input;
                let tk = *t;
                // Live Markdown: the text stays as typed, styled as it is laid out.
                let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
                    let mut job = (*crate::compose_md::cached(ui, &tk, id, buf.as_str()).job).clone();
                    job.wrap.max_width = wrap;
                    ui.fonts_mut(|f| f.layout_job(job))
                };
                let field = egui::ScrollArea::vertical()
                    .id_salt("composer-scroll")
                    .max_height(max_height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let edit = egui::TextEdit::multiline(input)
                            .id(id)
                            .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(4, pad_y)))
                            .desired_rows(1)
                            // While the `/` menu is open Tab picks from it (consumed above), and must not
                            // move the focus away from the text.
                            .lock_focus(menu)
                            // Plain Enter sends (consumed above); Shift+Enter is the newline.
                            .return_key(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter))
                            .desired_width(f32::INFINITY)
                            .hint_text(hint)
                            .layouter(&mut layouter);
                        // Code blocks get a background behind their whole lines, under the text.
                        let behind = ui.painter().add(egui::Shape::Noop);
                        let out = edit.show(ui);
                        let styled = crate::compose_md::cached(ui, &tk, id, input.as_str());
                        if !styled.code_blocks.is_empty() {
                            let origin = out.galley_pos - vec2(out.galley.rect.left(), 0.0);
                            let r = out.response.response.rect;
                            let total = input.chars().count();
                            let shapes =
                                crate::compose_md::code_backgrounds(&tk, &out.galley, origin, r.left() + 1.0, r.right() - 1.0, &styled.code_blocks, total);
                            ui.painter().set(behind, egui::Shape::Vec(shapes));
                        }
                        if reveal > 0
                            && let Some(c) = out.cursor_range
                        {
                            let origin = out.galley_pos - vec2(out.galley.rect.left(), 0.0);
                            let at = out.galley.pos_from_cursor(c.primary).translate(origin.to_vec2()).expand(2.0);
                            ui.scroll_to_rect_animation(at, None, egui::style::ScrollAnimation::none());
                        }
                        out.response.response
                    })
                    .inner;
                rects.field = field.rect;
                let shown = field.rect.height().min(max_height).max(d);
                let growing = (shown - row_height).abs() > 0.5;
                if reveal > 0 {
                    // Count down once the field has stopped growing.
                    ui.data_mut(|d| d.insert_temp(reveal_id, if growing { reveal } else { reveal - 1 }));
                    ui.ctx().request_repaint();
                }
                if growing {
                    ui.data_mut(|data| data.insert_temp(height_id, shown));
                    ui.ctx().request_repaint();
                }
            });
        }
        // No glow on focus: the cursor says where you type.
        let outer = prepared.end(ui).rect;
        rects.frame = outer;
        self.composer_rects = rects;
        // Under the box: where it works; the model, the mode and the context.
        self.chat_bar(ui, t);

        // Still open after this frame's typing (and not just picked): draw it over the field.
        if menu && picked.is_none() && slash::query(&self.input).is_some() {
            let shown: Vec<&byob_protocol::SlashItem> = commands.iter().collect();
            picked = self.slash.show(ui, t, outer, &shown);
        }
        if let Some(item) = picked.and_then(|k| commands.get(k)) {
            self.slash.reset();
            self.input = slash::insert(item);
            let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            let end = egui::text::CCursor::new(self.input.chars().count());
            state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
            egui::TextEdit::store_state(ui.ctx(), id, state);
            ui.memory_mut(|m| m.request_focus(id));
        }
        if cancel_edit {
            self.end_edit();
        }
        match self.queue.editing {
            Some(item) if send && !self.uploads.busy() => {
                let msg = ClientMsg::EditQueued { id: item, text: std::mem::take(&mut self.input), attachments: self.uploads.take() };
                self.conn.send(msg);
                self.queue.editing = None;
                let (text, files) = self.queue.stash.take().unwrap_or_default();
                self.input = text;
                self.uploads.restore(files);
                ui.memory_mut(|m| m.request_focus(id));
            }
            None if (send || queue_it) && ready => {
                let text = std::mem::take(&mut self.input);
                if steer_ok && !queue_it {
                    self.steer(text);
                } else {
                    self.submit(text);
                }
                ui.memory_mut(|m| m.request_focus(id));
            }
            _ => {}
        }
    }
}

/// How tall the text may grow before it scrolls: [`MAX_LINES`] lines, but no more than
/// [`MAX_SHARE`] of the window (small windows and phones keep their transcript), and never
/// less than the controls.
pub fn max_height(line: f32, pad_y: f32, window: f32, d: f32) -> f32 {
    let lines = line * MAX_LINES + pad_y * 2.0;
    let share = if window.is_finite() && window > 0.0 { window * MAX_SHARE } else { lines };
    lines.min(share).max(d)
}

/// Consume an Enter pressed with no modifiers. (`consume_key` ignores Shift, so it would
/// take Shift+Enter, the newline, too.)
fn consume_plain_enter(i: &mut egui::InputState) -> bool {
    let before = i.events.len();
    i.events.retain(|e| !matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, modifiers, .. } if modifiers.is_none()));
    i.events.len() != before
}

/// Consume an Enter pressed with Alt (and nothing else).
fn consume_alt_enter(i: &mut egui::InputState) -> bool {
    i.consume_key(egui::Modifiers::ALT, egui::Key::Enter)
}

/// A round button `d` across: `fill` with `paint` in `icon` on it, a shade lighter or darker
/// on hover. Not `enabled`: it only shows its tooltip.
/// The composer frame's inner margin and border, in points: what its controls are inset by.
const FRAME_MARGIN: i8 = 6;
const FRAME_STROKE: f32 = 1.0;

/// The composer frame's corner radius and its controls': at the default corner radius the
/// frame is a pill around round controls; smaller radii square both off together, the
/// controls always `outer − inset` ([`crate::theme::inner_radius`]) so the corners stay
/// concentric.
pub fn radii(t: &Tokens, d: f32) -> (f32, f32) {
    let inset = f32::from(FRAME_MARGIN) + FRAME_STROKE;
    // Gently rounded, not a pill: a box you write in.
    let outer = t.round(14.0).min(d / 2.0 + inset);
    (outer, crate::theme::inner_radius(outer, inset).min(d / 2.0))
}

#[allow(clippy::too_many_arguments)] // a painter helper: size, shape, colors, icon, state
pub fn round_button(ui: &mut Ui, t: &Tokens, d: f32, radius: f32, fill: Color32, icon: Color32, paint: icons::Paint, enabled: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(d, d), if enabled { Sense::click() } else { Sense::hover() });
    if ui.is_rect_visible(rect) {
        let fill = if enabled && resp.is_pointer_button_down_on() {
            crate::theme::mix(fill, if t.dark { Color32::BLACK } else { Color32::WHITE }, 0.2)
        } else if enabled && resp.hovered() {
            crate::theme::mix(fill, if t.dark { Color32::WHITE } else { Color32::BLACK }, 0.12)
        } else {
            fill
        };
        ui.painter().rect_filled(rect, radius, fill);
        paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(d * 0.55, d * 0.55)), icon);
    }
    resp
}

/// A frameless round icon button (the paperclip): tinted on hover.
pub fn ghost_icon(ui: &mut Ui, t: &Tokens, d: f32, radius: f32, paint: icons::Paint, enabled: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(d, d), if enabled { Sense::click() } else { Sense::hover() });
    if ui.is_rect_visible(rect) {
        let hot = enabled && resp.hovered();
        if enabled && resp.is_pointer_button_down_on() {
            ui.painter().rect_filled(rect, radius, t.pressed);
        } else if hot {
            ui.painter().rect_filled(rect, radius, t.hover);
        }
        let color = if !enabled {
            t.text_faint
        } else if hot {
            t.text_strong
        } else {
            t.text_dim
        };
        paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(d * 0.62, d * 0.62)), color);
    }
    resp
}

/// A text button `d` high with round ends: the accent when `primary`, else frameless.
pub fn pill(ui: &mut Ui, t: &Tokens, label: &str, d: f32, radius: f32, primary: bool) -> Response {
    let color = if primary { t.on_accent } else { t.text };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), egui::TextStyle::Button.resolve(ui.style()), color);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + d * 0.9, d), Sense::click());
    if ui.is_rect_visible(rect) {
        let down = resp.is_pointer_button_down_on();
        let fill = match (primary, down, resp.hovered()) {
            (true, true, _) => Some(crate::theme::mix(t.accent, if t.dark { Color32::BLACK } else { Color32::WHITE }, 0.2)),
            (true, false, true) => Some(t.accent_hover),
            (true, false, false) => Some(t.accent),
            (false, true, _) => Some(t.pressed),
            (false, false, true) => Some(t.hover),
            (false, false, false) => None,
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(rect, radius, fill);
        }
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    }
    resp
}
