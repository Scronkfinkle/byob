//! The context ring under the message box (it fills as the chat nears its compaction
//! threshold; its menu has a bar with that mark, what the chat used, and "Compact now"), and
//! the "Context compacted" dividers in the transcript (expandable to read the summary).

use std::collections::HashMap;

use byob_protocol::usage::short_tokens;
use byob_protocol::{ChatUsage, ClientMsg, Compaction, EngineMetrics, ServerMsg};
use egui::{Color32, RichText, Sense, Stroke};

use crate::markdown;
use crate::theme::{Tokens, mix};

/// The bar's height in the ring's menu.
const BAR_HEIGHT: f32 = 7.0;

/// Usage and compactions of the chat in view.
#[derive(Default)]
pub struct Usage {
    usage: Option<ChatUsage>,
    compactions: Vec<Compaction>,
    /// Rendered summaries, by compaction id.
    docs: HashMap<u64, markdown::Doc>,
}

impl Usage {
    /// Take the messages this handles; `ChatOpened` only resets (others handle it too).
    pub fn apply(&mut self, msg: &ServerMsg) -> bool {
        match msg {
            ServerMsg::Usage(u) => self.usage = Some(u.clone()),
            ServerMsg::Compactions { chat, items } => {
                self.compactions.clone_from(items);
                self.docs.clear();
                if chat.is_none() {
                    self.usage = None;
                }
            }
            ServerMsg::Compacted(c) => self.compactions.push(c.clone()),
            ServerMsg::ChatOpened { .. } => {
                self.usage = None;
                self.compactions.clear();
                self.docs.clear();
                return false;
            }
            _ => return false,
        }
        true
    }

    /// Compactions whose divider goes after entry `id` (0: before the first entry).
    pub fn after(&self, id: u64) -> impl Iterator<Item = &Compaction> {
        self.compactions.iter().filter(move |c| c.after_entry == id)
    }

    /// Draw the dividers after entry `id`.
    pub fn dividers(&mut self, ui: &mut egui::Ui, t: &Tokens, id: u64) {
        let ids: Vec<u64> = self.after(id).map(|c| c.id).collect();
        for cid in ids {
            if let Some(c) = self.compactions.iter().find(|c| c.id == cid) {
                let doc = self.docs.entry(cid).or_default();
                divider(ui, t, c, doc);
            }
        }
    }

    /// Under the message box: a small ring that fills as the context does, and its percent.
    /// A click opens the same breakdown and "Compact now" as the meter.
    pub fn ring(&mut self, ui: &mut egui::Ui, t: &Tokens) -> Option<ClientMsg> {
        let u = self.usage.as_ref()?;
        let h = ui.spacing().interact_size.y;
        let font = egui::TextStyle::Body.resolve(ui.style());
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0..=100
        let pct = (u.fraction().clamp(0.0, 1.0) * 100.0).round() as u32;
        let text = if u.compacting { "compacting".to_owned() } else { format!("{pct}%") };
        let galley = ui.painter().layout_no_wrap(text, font, t.text_dim);
        let d = 13.0;
        let (rect, response) = ui.allocate_exact_size(egui::vec2(7.0 + d + 5.0 + galley.size().x + 7.0, h), Sense::click());
        if ui.is_rect_visible(rect) {
            let over = response.hovered();
            if over {
                crate::glass::row(ui.painter(), t, rect, crate::glass::RowState::Hovered);
            }
            let c = egui::pos2(rect.left() + 7.0 + d / 2.0, rect.center().y);
            let p = ui.painter();
            p.circle_stroke(c, d / 2.0 - 1.0, Stroke::new(2.0, t.border));
            let fill = u.fraction().clamp(0.0, 1.0);
            if fill > 0.0 {
                let steps = 40;
                let pts: Vec<egui::Pos2> = (0..=steps)
                    .map(|i| {
                        #[allow(clippy::cast_precision_loss)] // 0..=40
                        let a = -std::f32::consts::FRAC_PI_2 + fill * std::f32::consts::TAU * (i as f32 / steps as f32);
                        c + egui::vec2(a.cos(), a.sin()) * (d / 2.0 - 1.0)
                    })
                    .collect();
                p.add(egui::Shape::line(pts, Stroke::new(2.0, bar_color(t, u.pressure()))));
            }
            let color = if over { t.text_strong } else { t.text_dim };
            p.galley(egui::pos2(c.x + d / 2.0 + 5.0, rect.center().y - galley.size().y / 2.0), galley, color);
        }
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        let tip = in_use(u);
        self.popup(ui, t, &response, &tip, "Click for details or to compact")
    }

    /// Compact live `wv-serve` metrics strip drawn right beside the context ring under the
    /// composer (decode tok/s, speculative AL, `p-SAM` flips, prefill/TTFT). Only appears
    /// when the server reports live engine telemetry; clicking opens the full details popup.
    pub fn engine_metrics_pill(&mut self, ui: &mut egui::Ui, t: &Tokens, narrow: bool) -> Option<ClientMsg> {
        let m = self.usage.as_ref()?.engine.as_ref()?;
        if m.last_decode_tps_x10 == 0 && m.psam_flips == 0 && m.sam_seeds == 0 {
            return None;
        }
        let h = ui.spacing().interact_size.y;
        let font = egui::TextStyle::Small.resolve(ui.style());
        let label = format_engine_pill(m, narrow);
        let tip_title = format_engine_tooltip(m);
        let galley = ui.painter().layout_no_wrap(label, font, t.text_dim);
        let (rect, response) = ui.allocate_exact_size(egui::vec2(galley.size().x + 14.0, h), Sense::click());
        if ui.is_rect_visible(rect) {
            let over = response.hovered();
            if over {
                crate::glass::row(ui.painter(), t, rect, crate::glass::RowState::Hovered);
            } else {
                ui.painter().rect_stroke(rect.shrink(1.0), 6.0, Stroke::new(1.0, mix(t.border, t.app_bg, 0.35)), egui::StrokeKind::Inside);
            }
            let color = if over { t.text_strong } else { t.text_dim };
            ui.painter().galley(egui::pos2(rect.left() + 7.0, rect.center().y - galley.size().y / 2.0), galley, color);
        }
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        self.popup(ui, t, &response, &tip_title, "Click for full metrics & compaction")
    }

    /// The ring's menu: how full the context is (a bar with the compaction mark), what the
    /// chat has used so far, live `wv-serve` metrics (when present), and "Compact now".
    fn popup(&mut self, ui: &egui::Ui, t: &Tokens, response: &egui::Response, tip_title: &str, tip_sub: &str) -> Option<ClientMsg> {
        let u = self.usage.clone()?;
        let u = &u;
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(response));
        let response = if open { response.clone() } else { crate::tip::note(response.clone(), t, tip_title, tip_sub) };
        let mut out = None;
        crate::menu::below(&response, t, 300.0).show(|ui| {
            crate::menu::tighten(ui);
            let pad = 10.0;
            let row = |ui: &mut egui::Ui, left: &str, right: &str, strong: bool| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), Sense::hover());
                let font = egui::TextStyle::Body.resolve(ui.style());
                let p = ui.painter();
                p.text(
                    egui::pos2(rect.left() + pad, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    left,
                    font.clone(),
                    if strong { t.text_strong } else { t.text_dim },
                );
                p.text(egui::pos2(rect.right() - pad, rect.center().y), egui::Align2::RIGHT_CENTER, right, font, if strong { t.text_strong } else { t.text });
            };
            crate::menu::heading(ui, t, &format!("Context · {} window", short_tokens(u.context_window)));
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0..=100
            let pct = (u.fraction().clamp(0.0, 1.0) * 100.0).round() as u32;
            let approx = if u.estimated { "≈" } else { "" };
            row(ui, "In use", &format!("{approx}{} · {pct}%", short_tokens(u.context_used)), true);
            ui.horizontal(|ui| {
                ui.add_space(pad);
                bar(ui, t, u, ui.available_width() - pad);
            });
            let note = if u.compacting {
                "Compacting now".to_owned()
            } else if u.compact_at == 0 {
                "Never compacts by itself".to_owned()
            } else {
                format!("Compacts by itself at {} (the mark)", short_tokens(u.compact_at))
            };
            ui.horizontal(|ui| {
                ui.add_space(pad);
                ui.label(RichText::new(note).small().color(t.text_faint));
            });
            crate::menu::separator(ui, t);
            crate::menu::heading(ui, t, "This chat so far");
            row(ui, "Tokens read", &short_tokens(u.prompt_tokens), false);
            row(ui, "Tokens written", &short_tokens(u.completion_tokens), false);
            let calls = if u.model_calls == 1 { "1 call".to_owned() } else { format!("{} calls", u.model_calls) };
            row(ui, "Model", &format!("{calls} · {}", duration(u.elapsed_ms)), false);
            if u.compactions > 0 {
                row(ui, "Compacted", &if u.compactions == 1 { "once".to_owned() } else { format!("{} times", u.compactions) }, false);
            }
            if u.agent_calls > 0 {
                row(ui, "Subagents", &format!("{} read · {} written", short_tokens(u.agent_prompt_tokens), short_tokens(u.agent_completion_tokens)), false);
            }
            if let Some(m) = &u.engine {
                crate::menu::separator(ui, t);
                crate::menu::heading(ui, t, "Engine · wv-serve");
                let dec = f64::from(m.last_decode_tps_x10) / 10.0;
                let peak = f64::from(m.peak_decode_tps_x10) / 10.0;
                if m.last_decode_tps_x10 > 0 {
                    row(ui, "Decode", &format!("{dec:.1} tok/s (peak {peak:.1})"), true);
                }
                if m.last_prefix_hit {
                    row(ui, "Prefill / TTFT", &format!("{} ms · prefix hit", m.last_ttft_ms), false);
                } else if m.last_prefill_tps > 0 {
                    row(ui, "Prefill / TTFT", &format!("{} tok/s · {} ms", short_tokens(u64::from(m.last_prefill_tps)), m.last_ttft_ms), false);
                } else if m.last_ttft_ms > 0 {
                    row(ui, "TTFT", &format!("{} ms", m.last_ttft_ms), false);
                }
                if m.last_al_x100 > 0 {
                    let al = f64::from(m.last_al_x100) / 100.0;
                    row(ui, "Speculative AL", &format!("{al:.2} tok/round"), false);
                }
                row(ui, "p-SAM", &format!("{} flips · {} seeds ({})", m.psam_flips, m.sam_seeds, short_tokens(m.sam_seeded_tokens)), false);
                if m.prefix_cache_hits > 0 {
                    row(ui, "Prefix cache", &format!("{} hits", m.prefix_cache_hits), false);
                }
            }
            crate::menu::separator(ui, t);
            if u.compacting {
                row(ui, "Compacting", "", false);
            } else if crate::menu::item(ui, t, Some(crate::icons::lines), "Compact now", Some("/compact"))
                .on_hover_text("Summarize the chat so far so it takes less room. To say what to keep, type /compact and what matters")
                .clicked()
            {
                out = Some(ClientMsg::Compact { focus: None });
                ui.close();
            }
        });
        out
    }
}

/// Compact live strip label for `wv-serve` telemetry: e.g.
/// `"512 t/s · AL 5.4 · p-SAM 14 · 18k pp/s"` (or `"512 t/s · p-SAM 14"` when narrow).
fn format_engine_pill(m: &EngineMetrics, narrow: bool) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if m.last_decode_tps_x10 > 0 {
        let dec = (m.last_decode_tps_x10 + 5) / 10;
        parts.push(format!("{dec} t/s"));
    }
    if !narrow && m.last_al_x100 > 0 {
        let al = f64::from(m.last_al_x100) / 100.0;
        parts.push(format!("AL {al:.1}"));
    }
    if m.psam_flips > 0 {
        parts.push(format!("p-SAM {}", m.psam_flips));
    } else if m.sam_seeds > 0 {
        parts.push(format!("SAM {}", m.sam_seeds));
    }
    if !narrow {
        if m.last_prefix_hit && m.last_ttft_ms > 0 {
            parts.push(format!("{}ms hit", m.last_ttft_ms));
        } else if m.last_prefill_tps > 0 {
            parts.push(format!("{} pp/s", short_tokens(u64::from(m.last_prefill_tps))));
        } else if m.last_ttft_ms > 0 {
            parts.push(format!("{}ms", m.last_ttft_ms));
        }
    }
    if parts.is_empty() { "wv-serve".to_owned() } else { parts.join(" · ") }
}

/// Hover tooltip title for the live `wv-serve` pill.
fn format_engine_tooltip(m: &EngineMetrics) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if m.last_decode_tps_x10 > 0 {
        let dec = f64::from(m.last_decode_tps_x10) / 10.0;
        let peak = f64::from(m.peak_decode_tps_x10) / 10.0;
        parts.push(format!("Decode {dec:.1} t/s (peak {peak:.1})"));
    }
    if m.last_al_x100 > 0 {
        let al = f64::from(m.last_al_x100) / 100.0;
        parts.push(format!("AL {al:.2}"));
    }
    if m.last_prefix_hit {
        parts.push(format!("TTFT {}ms (prefix hit)", m.last_ttft_ms));
    } else if m.last_prefill_tps > 0 {
        parts.push(format!("Prefill {} t/s ({}ms)", short_tokens(u64::from(m.last_prefill_tps)), m.last_ttft_ms));
    }
    parts.push(format!("p-SAM {} flips / {} seeds", m.psam_flips, m.sam_seeds));
    parts.join(" · ")
}

/// "5.8k of 200k tokens in use (3%)".
fn in_use(u: &ChatUsage) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0..=100
    let pct = (u.fraction().clamp(0.0, 1.0) * 100.0).round() as u32;
    let est = if u.estimated { ", estimated" } else { "" };
    format!("{} of {} tokens in use ({pct}%{est})", short_tokens(u.context_used), short_tokens(u.context_window))
}

/// "2.7 s", "4 min 10 s".
fn duration(ms: u64) -> String {
    #[allow(clippy::cast_precision_loss)] // display only
    let secs = ms as f64 / 1000.0;
    if secs >= 60.0 { format!("{} min {:.0} s", (secs / 60.0).floor(), secs % 60.0) } else { format!("{secs:.1} s") }
}

/// Color of the bar: accent while there is room, warning near the threshold, danger past it.
fn bar_color(t: &Tokens, pressure: f32) -> Color32 {
    if pressure < 0.6 {
        t.accent
    } else if pressure < 0.9 {
        mix(t.accent, t.warning, (pressure - 0.6) / 0.3)
    } else {
        mix(t.warning, t.danger, ((pressure - 0.9) / 0.1).min(1.0))
    }
}

fn bar(ui: &mut egui::Ui, t: &Tokens, u: &ChatUsage, width: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, BAR_HEIGHT), Sense::hover());
    let p = ui.painter();
    let radius = BAR_HEIGHT / 2.0;
    p.rect_filled(rect, radius, t.field_bg);
    p.rect_stroke(rect, radius, Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
    let fill = u.fraction();
    if fill > 0.0 {
        let mut f = rect;
        f.set_width((rect.width() * fill).max(BAR_HEIGHT));
        p.rect_filled(f, radius, bar_color(t, u.pressure()));
    }
    // A tick where compaction kicks in.
    if u.compact_at > 0 && u.compact_at < u.context_window {
        #[allow(clippy::cast_precision_loss)] // display only
        let x = rect.left() + rect.width() * (u.compact_at as f32 / u.context_window as f32);
        p.vline(x, rect.y_range().expand(2.0), Stroke::new(1.5, t.text_dim));
    }
}

/// "── Context compacted · 182k → 9k tokens ──", with the summary underneath on click.
fn divider(ui: &mut egui::Ui, t: &Tokens, c: &Compaction, doc: &mut markdown::Doc) {
    let id = egui::Id::unique(("compaction", c.id));
    let mut open = ui.data(|d| d.get_temp::<bool>(id).unwrap_or(false));
    let mut label = c.label();
    if c.manual {
        label.push_str(" · by you");
    }
    let action = if open { "hide summary" } else { "show summary" };
    let font = egui::TextStyle::Small.resolve(ui.style());
    let measure = |s: &str| ui.painter().layout_no_wrap(s.to_owned(), font.clone(), t.text_dim).size().x;
    let gap = ui.spacing().item_spacing.x;
    let text_width = (measure(&label) + measure(action) + gap + 4.0).min(ui.available_width());
    ui.add_space(2.0);
    // A full-width row: rules either side of the centered label and link.
    let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 18.0), Sense::hover());
    let (x0, x1) = (row.center().x - text_width / 2.0, row.center().x + text_width / 2.0);
    let stroke = Stroke::new(1.0, t.separator);
    let p = ui.painter();
    if x0 - 10.0 > row.left() {
        p.hline(row.left()..=x0 - 10.0, row.center().y, stroke);
    }
    if x1 + 10.0 < row.right() {
        p.hline(x1 + 10.0..=row.right(), row.center().y, stroke);
    }
    let text_rect = egui::Rect::from_x_y_ranges(x0..=x1, row.y_range());
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    inner.label(RichText::new(&label).small().color(t.text_dim)).on_hover_text(
        c.focus
            .as_deref()
            .map_or_else(|| "Older messages were summarized to free context; the transcript still shows them all.".to_owned(), |f| format!("Focus: {f}")),
    );
    if inner.link(RichText::new(action).small()).clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(id, open));
    }
    if open {
        doc.update(&c.summary, true);
        egui::Frame::new().fill(t.code_bg).stroke(Stroke::new(1.0, t.code_border)).corner_radius(6.0).inner_margin(10.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            markdown::show(ui, t, doc, id.with("summary"));
        });
    }
    ui.add_space(2.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comp(id: u64, after: u64) -> Compaction {
        Compaction { id, after_entry: after, tokens_before: 10, tokens_after: 1, summary: "s".into(), manual: false, focus: None, created_at: 0 }
    }

    #[test]
    fn follows_the_chat_in_view() {
        let mut u = Usage::default();
        assert!(u.apply(&ServerMsg::Compactions { chat: Some("c".into()), items: vec![comp(1, 4)] }));
        assert!(u.apply(&ServerMsg::Usage(ChatUsage { chat: "c".into(), context_used: 5, context_window: 10, ..Default::default() })));
        assert!(u.apply(&ServerMsg::Compacted(comp(2, 9))));
        assert_eq!(u.after(4).count(), 1);
        assert_eq!(u.after(9).map(|c| c.id).collect::<Vec<_>>(), [2]);
        assert!(u.usage.is_some());
        // Opening another chat resets, but leaves the message to the other handlers.
        assert!(!u.apply(&ServerMsg::ChatOpened { chat: None, workspace: None }));
        assert!(u.usage.is_none() && u.compactions.is_empty());
        assert!(!u.apply(&ServerMsg::Notice { level: byob_protocol::NoticeLevel::Info, text: String::new() }));
    }

    #[test]
    fn bar_warms_up_towards_the_threshold() {
        let t = Tokens::dark();
        assert_eq!(bar_color(&t, 0.1), t.accent);
        assert_eq!(bar_color(&t, 0.9), t.warning);
        assert_eq!(bar_color(&t, 1.0), t.danger);
    }

    #[test]
    fn engine_pill_formats_live_wv_serve_metrics() {
        let m = EngineMetrics {
            last_decode_tps_x10: 5124,
            peak_decode_tps_x10: 11572,
            last_prefill_tps: 18_400,
            last_ttft_ms: 48,
            last_al_x100: 538,
            last_prefix_hit: false,
            psam_flips: 14,
            sam_seeds: 9,
            sam_seeded_tokens: 12_400,
            prefix_cache_hits: 3,
        };
        assert_eq!(format_engine_pill(&m, false), "512 t/s · AL 5.4 · p-SAM 14 · 18k pp/s");
        assert_eq!(format_engine_pill(&m, true), "512 t/s · p-SAM 14");
        assert!(format_engine_tooltip(&m).contains("peak 1157.2"));
        let hit = EngineMetrics { last_prefix_hit: true, ..m };
        assert_eq!(format_engine_pill(&hit, false), "512 t/s · AL 5.4 · p-SAM 14 · 48ms hit");
    }
}
