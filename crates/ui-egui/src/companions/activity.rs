//! A companion's Activity tab: what it did, newest first (`ListCompanionActivity`, paged by
//! `before`); an item with a chat opens it.

use byob_protocol::companions::ActivityItem;
use egui::{Color32, RichText, Sense, Ui, pos2, vec2};

use super::{Action, Companions};
use crate::icons;
use crate::theme::Tokens;

/// An item's mark: its kind's icon and color.
fn mark(t: &Tokens, kind: &str) -> (icons::Paint, Color32) {
    match kind {
        "reported" | "report" | "digest" => (icons::star, t.accent),
        "waiting" => (icons::clock, t.warning),
        "failed" => (icons::cross, t.danger),
        "learned" => (icons::brain, t.success),
        "message" | "handed_off" | "handoff" => (icons::bubble, t.text_dim),
        "woke" | "check_in" => (icons::play, t.text_dim),
        "skipped" | "quiet" => (icons::clock, t.text_faint),
        _ => (icons::repeat, t.text_faint),
    }
}

/// What a kind says, when the item has no title.
fn kind_words(kind: &str) -> String {
    match kind {
        "woke" => "Woke up".to_owned(),
        "reported" => "Reported".to_owned(),
        "quiet" => "Found nothing new".to_owned(),
        "failed" => "Failed".to_owned(),
        "waiting" => "Waited for you".to_owned(),
        "skipped" => "Skipped a wake".to_owned(),
        "learned" => "Learned something".to_owned(),
        other => {
            let mut s = other.replace(['_', '-'], " ");
            if let Some(f) = s.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            s
        }
    }
}

impl Companions {
    /// The Activity tab.
    pub(super) fn activity_tab(&mut self, ui: &mut Ui, t: &Tokens, id: &str, now_ms: i64) -> Option<Action> {
        let items: Vec<ActivityItem> = self.activity(id).to_vec();
        if items.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("Nothing yet. What it does on its own and when you talk to it shows here.").color(t.text_dim));
            return None;
        }
        let mut action = None;
        let width = ui.available_width();
        for (i, item) in items.iter().enumerate() {
            let body = crate::routines::preview(&item.body, 160);
            let h = if body.is_empty() { 46.0 } else { 64.0 };
            let (rect, resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
            let p = ui.painter().clone();
            let opens = item.chat.is_some();
            if opens && resp.hovered() {
                p.rect_filled(rect.shrink2(vec2(0.0, 2.0)), t.round(8.0), crate::form::row_hover(t));
            }
            let (paint, color) = mark(t, &item.kind);
            paint(&p, egui::Rect::from_center_size(pos2(rect.left() + 18.0, rect.top() + 22.0), vec2(16.0, 16.0)), color);
            let title = if item.title.is_empty() { kind_words(&item.kind) } else { item.title.clone() };
            let x = rect.left() + 40.0;
            let room = (width - 40.0 - 150.0).max(80.0);
            let mut job = egui::text::LayoutJob::simple_singleline(title, egui::TextStyle::Body.resolve(ui.style()), t.text_strong);
            job.wrap = egui::text::TextWrapping::truncate_at_width(room);
            let g = p.layout_job(job);
            p.galley(pos2(x, rect.top() + 12.0), g, t.text_strong);
            if !body.is_empty() {
                let mut job = egui::text::LayoutJob::simple_singleline(body, egui::FontId::proportional(t.text_size(12.5)), t.text_dim);
                job.wrap = egui::text::TextWrapping::truncate_at_width(room);
                let g = p.layout_job(job);
                p.galley(pos2(x, rect.top() + 34.0), g, t.text_dim);
            }
            let when = crate::routines::when_ms(item.at, now_ms);
            let status = item.status.as_deref().map(|s| format!(" · {s}")).unwrap_or_default();
            let g = p.layout_no_wrap(format!("{when}{status}"), egui::FontId::proportional(t.text_size(12.0)), t.text_faint);
            p.galley(pos2(rect.right() - g.size().x - 6.0, rect.top() + 14.0), g, t.text_faint);
            if i + 1 < items.len() {
                p.hline(rect.x_range(), rect.bottom(), egui::Stroke::new(1.0, t.separator.gamma_multiply(0.6)));
            }
            if let Some(chat) = &item.chat {
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Open the chat it happened in");
                if resp.clicked() {
                    action = Some(Action::OpenChat(chat.clone()));
                }
            }
        }
        if self.more_activity(id) {
            ui.add_space(8.0);
            if crate::form::button(ui, t, "Older", true).clicked()
                && let Some(last) = items.last()
            {
                self.ask_activity(id, Some(last.at));
            }
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_read_as_words() {
        assert_eq!(kind_words("woke"), "Woke up");
        assert_eq!(kind_words("handed_off"), "Handed off");
        assert_eq!(kind_words(""), "");
    }
}
