//! Everything a companion did, in plain words: its activity log (`ListCompanionActivity`,
//! paged by `before`) told as a short history. What happened in one chat (it woke, asked you
//! twice, found nothing) is one line; the same thing again right after is one line with a
//! count; the engine's own phrasing ("Wren woke: the user pressed Check in now") becomes the
//! user's ("Checked in, as you asked"). A line with a chat opens it.

use byob_protocol::companions::{ActivityItem, words};
use egui::{Color32, Sense, Ui, pos2, vec2};

use super::{Action, Companions};
use crate::icons;
use crate::theme::Tokens;

/// What kind of line it is (its mark).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// It told you something.
    Told,
    /// It asked you to allow a step.
    Asked,
    /// Something went wrong.
    Problem,
    /// It learned from your feedback.
    Learned,
    /// It did some work (a check-in, a watch, its own work).
    Work,
    /// Something small: a skip, a goal changed, your thumbs.
    Note,
}

/// One line of the history, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub at: i64,
    pub mark: Mark,
    pub text: String,
    /// How it went, in a few words ("nothing new", "told you: …", "asked you twice").
    pub detail: String,
    pub chat: Option<String>,
    /// The same line, this many times in a row.
    pub times: u32,
}

/// What it was doing when it woke, from the engine's "Wren woke: <why>".
fn woke_words(title: &str, name: &str) -> String {
    let why = title.strip_prefix(&format!("{name} woke: ")).or_else(|| title.split_once(" woke: ").map(|(_, w)| w)).unwrap_or(title).trim();
    if why == "the user pressed Check in now" {
        return "Checked in, as you asked".into();
    }
    if why.starts_with("the user asked you something") {
        return "Looked into what you asked".into();
    }
    if why.starts_with("it's time for your check-in") {
        return "Checked in".into();
    }
    if let Some(rest) = why.strip_prefix("your watch \"")
        && let Some((watch, _)) = rest.split_once('"')
    {
        return format!("Looked at its watch {watch}");
    }
    if let Some(from) = why.strip_suffix(" handed you a task") {
        return format!("Took on a task from {from}");
    }
    if why.starts_with("the plugin ") {
        return "A plugin woke it".into();
    }
    if why.starts_with("it's time to look back") {
        return "Looked back at your feedback".into();
    }
    if why == "you have time for work of your own" {
        return "Worked on its own".into();
    }
    if why == "a message reached you" {
        return "Answered a message".into();
    }
    capital(why)
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// How a run ended, from its status word.
fn ending(status: &str) -> Option<&'static str> {
    Some(match status {
        "quiet" => "nothing new",
        "failed" => "couldn't finish",
        "stopped" => "stopped",
        "too_long" => "ran too long",
        "paused" => "paused so your chat could go first",
        "over_budget" => "stopped: today's budget is used up",
        "skipped" => "skipped",
        _ => return None,
    })
}

/// "asked you once", "asked you 3 times".
fn asked(n: u32) -> String {
    match n {
        1 => "asked you once".into(),
        2 => "asked you twice".into(),
        n => format!("asked you {n} times"),
    }
}

/// A run (all that happened in one chat) as it's being put together.
#[derive(Default)]
struct Run {
    head: Option<String>,
    end: Option<String>,
    told: Option<String>,
    asks: u32,
    problem: bool,
}

impl Run {
    fn detail(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(t) = &self.told {
            parts.push(format!("told you: {t}"));
        } else if let Some(e) = &self.end {
            parts.push(e.clone());
        }
        if self.asks > 0 {
            parts.push(asked(self.asks));
        }
        capital(&parts.join("; "))
    }

    fn mark(&self) -> Mark {
        if self.problem {
            Mark::Problem
        } else if self.told.is_some() {
            Mark::Told
        } else if self.asks > 0 {
            Mark::Asked
        } else {
            Mark::Work
        }
    }
}

/// The history of `items` (newest first) of companion `name`, in plain words.
pub fn story(items: &[ActivityItem], name: &str) -> Vec<Line> {
    // What it told you (a run's report) shows once: not again as the post in your chat.
    let told: std::collections::BTreeSet<&str> = items.iter().filter(|i| i.kind == "reported").map(|i| i.title.as_str()).collect();
    let mut lines: Vec<Line> = Vec::new();
    let mut runs: Vec<Run> = Vec::new();
    // Which line each run's chat is.
    let mut by_chat: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for i in items {
        let run_part = matches!(i.kind.as_str(), "woke" | "working" | "worked" | "waiting" | "reported" | "held" | "quiet" | "stopped" | "too_long" | "failed");
        if run_part && let Some(chat) = &i.chat {
            let at = *by_chat.entry(chat.clone()).or_insert_with(|| {
                lines.push(Line { at: i.at, mark: Mark::Work, text: String::new(), detail: String::new(), chat: Some(chat.clone()), times: 1 });
                runs.push(Run::default());
                lines.len() - 1
            });
            let Some(run) = runs.get_mut(at) else { continue };
            match i.kind.as_str() {
                // Its own work names what it worked on ("working", "worked"): that wins.
                "woke" => {
                    if run.head.is_none() {
                        run.head = Some(woke_words(&i.title, name));
                    }
                }
                "working" => {
                    let what = i.title.strip_prefix("Working on: ").unwrap_or(&i.title);
                    run.head = Some(if what == "what to do next" { "Planned what to do next".to_owned() } else { format!("Worked on {what}") });
                }
                "worked" => {
                    let what = i.title.strip_prefix("Worked on: ").map(|w| format!("Worked on {w}"));
                    if run.head.is_none() {
                        run.head = Some(what.unwrap_or_else(|| i.title.clone()));
                    }
                    if run.end.is_none() {
                        run.end = i
                            .status
                            .as_deref()
                            .and_then(ending)
                            .map(str::to_owned)
                            .or_else(|| (!i.body.is_empty()).then(|| crate::routines::short(&i.body, 120)));
                    }
                    run.problem |= i.status.as_deref() == Some("failed");
                }
                "waiting" => run.asks = run.asks.saturating_add(1),
                "reported" => run.told = Some(i.title.clone()),
                "held" => {
                    if run.end.is_none() {
                        run.end = Some(format!("kept to itself: {}", i.title.strip_prefix("Kept to itself: ").unwrap_or(&i.title)));
                    }
                }
                "failed" => {
                    run.problem = true;
                    run.end = Some(if i.body.is_empty() {
                        "couldn't finish".to_owned()
                    } else {
                        format!("couldn't finish: {}", crate::routines::short(&i.body, 100))
                    });
                }
                other => {
                    if run.end.is_none() {
                        run.end = ending(other).map(str::to_owned);
                    }
                }
            }
            continue;
        }
        let (mark, text, detail) = match i.kind.as_str() {
            "reported" => (Mark::Told, format!("Told you: {}", i.title), String::new()),
            k if k.starts_with("posted_") => {
                if told.contains(i.title.as_str()) {
                    continue;
                }
                let what = if k == "posted_digest" { "Sent you a digest" } else { "Wrote in your chat" };
                (Mark::Told, format!("{what}: {}", i.title), String::new())
            }
            "report" => (Mark::Told, format!("Saved for its next digest: {}", i.title), String::new()),
            "waiting" => (Mark::Asked, format!("Asked to: {}", i.body.trim()), String::new()),
            "failed" => (Mark::Problem, i.title.clone(), i.body.clone()),
            "learned" | "reflected" => (Mark::Learned, i.title.clone(), i.body.clone()),
            "skipped" => (Mark::Note, i.title.clone(), i.body.clone()),
            "quiet" => (Mark::Work, "Checked in".to_owned(), "Nothing new".to_owned()),
            "feedback" => (Mark::Note, format!("You: {}", i.title), i.body.clone()),
            _ if !i.title.is_empty() => (Mark::Note, i.title.clone(), i.body.clone()),
            other => (Mark::Note, capital(&other.replace(['_', '-'], " ")), i.body.clone()),
        };
        lines.push(Line { at: i.at, mark, text, detail: crate::routines::short(&detail, 160), chat: i.chat.clone(), times: 1 });
        runs.push(Run::default());
    }
    for (line, run) in lines.iter_mut().zip(&runs) {
        if line.text.is_empty() {
            line.text = run.head.clone().unwrap_or_else(|| "Worked".to_owned());
            line.detail = run.detail();
            line.mark = run.mark();
        }
    }
    // The same thing again and again (within ten minutes): one line with a count.
    let mut out: Vec<Line> = Vec::new();
    for l in lines {
        if let Some(last) = out.last_mut()
            && last.text == l.text
            && last.detail == l.detail
            && last.at.saturating_sub(l.at) < 10 * 60_000
        {
            last.times = last.times.saturating_add(1);
            continue;
        }
        out.push(l);
    }
    out
}

/// A line's mark: its icon and color.
fn mark(t: &Tokens, m: Mark) -> (icons::Paint, Color32) {
    match m {
        Mark::Told => (icons::star, t.accent),
        Mark::Asked => (icons::shield, t.warning),
        Mark::Problem => (icons::cross, t.danger),
        Mark::Learned => (icons::brain, t.success),
        Mark::Work => (icons::play, t.text_dim),
        Mark::Note => (icons::clock, t.text_faint),
    }
}

impl Companions {
    /// Everything it did (folded until asked for): the history, and Older.
    pub(super) fn history(&mut self, ui: &mut Ui, t: &Tokens, id: &str, name: &str, now_ms: i64) -> Option<Action> {
        let lines = story(self.activity(id), name);
        let mut action = None;
        if lines.is_empty() {
            super::settings::note(ui, t, &format!("Nothing yet. What {name} does on its own shows here."));
            return None;
        }
        let width = ui.available_width();
        for (n, l) in lines.iter().enumerate() {
            let h = if l.detail.is_empty() { 38.0 } else { 54.0 };
            let (rect, resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
            let p = ui.painter().clone();
            if l.chat.is_some() && resp.hovered() {
                p.rect_filled(rect, t.round(8.0), crate::form::row_hover(t));
            }
            let (paint, color) = mark(t, l.mark);
            paint(&p, egui::Rect::from_center_size(pos2(rect.left() + 16.0, rect.top() + 19.0), vec2(14.0, 14.0)), color);
            let when = crate::routines::when_ms(l.at, now_ms);
            let wg = p.layout_no_wrap(when, egui::FontId::proportional(t.text_size(12.0)), t.text_faint);
            let x = rect.left() + 36.0;
            let room = (width - 36.0 - wg.size().x - 16.0).max(60.0);
            let text = if l.times > 1 { format!("{} ({}×)", l.text, l.times) } else { l.text.clone() };
            let mut job = egui::text::LayoutJob::simple_singleline(text, egui::FontId::proportional(t.text_size(13.5)), t.text);
            job.wrap = egui::text::TextWrapping::truncate_at_width(room);
            p.galley(pos2(x, rect.top() + 10.0), p.layout_job(job), t.text);
            if !l.detail.is_empty() {
                let mut job = egui::text::LayoutJob::simple_singleline(l.detail.clone(), egui::FontId::proportional(t.text_size(12.5)), t.text_dim);
                job.wrap = egui::text::TextWrapping::truncate_at_width(room);
                p.galley(pos2(x, rect.top() + 30.0), p.layout_job(job), t.text_dim);
            }
            p.galley(pos2(rect.right() - wg.size().x - 8.0, rect.top() + 11.0), wg, t.text_faint);
            if n + 1 < lines.len() {
                p.hline(rect.x_range().shrink(8.0), rect.bottom(), egui::Stroke::new(1.0, t.separator.gamma_multiply(0.5)));
            }
            if let Some(chat) = &l.chat
                && resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Open the chat it happened in").clicked()
            {
                action = Some(Action::OpenChat(chat.clone()));
            }
        }
        if self.more_activity(id) {
            ui.add_space(8.0);
            if crate::form::button(ui, t, "Older", true).clicked()
                && let Some(last) = self.activity(id).last()
            {
                let at = last.at;
                self.ask_activity(id, Some(at));
            }
        }
        action
    }
}

/// The folded section's title: "Everything Wren did".
pub fn history_title(name: &str) -> String {
    words::HISTORY.replacen("it", name, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(at: i64, kind: &str, title: &str, chat: Option<&str>) -> ActivityItem {
        ActivityItem { at, kind: kind.into(), title: title.into(), chat: chat.map(str::to_owned), ..ActivityItem::default() }
    }

    /// The log the user saw ("Wren is waiting for you / Run date" again and again, "Wren
    /// woke: the user asked you something with Check in now") reads as what happened: one
    /// line a run, in their words, the same run of lines once with a count.
    #[test]
    fn the_log_reads_as_what_happened() {
        let mut waiting = item(90, "waiting", "Wren is waiting for you", Some("c3"));
        waiting.body = "Run date".into();
        let mut waiting2 = waiting.clone();
        waiting2.at = 89;
        let mut quiet = item(50, "quiet", "Wren: nothing new", Some("c2"));
        quiet.status = Some("quiet".into());
        let items = vec![
            waiting,
            waiting2,
            item(88, "woke", "Wren woke: the user asked you something with Check in now", Some("c3")),
            quiet,
            item(49, "woke", "Wren woke: your watch \"Clock check\" is due", Some("c2")),
            item(48, "woke", "Wren woke: your watch \"Clock check\" is due", Some("c1")),
            item(40, "reported", "Club work day Sat", Some("c0")),
            item(39, "woke", "Wren woke: it's time for your check-in", Some("c0")),
            item(41, "posted_digest", "Club work day Sat", Some("home")),
        ];
        let lines = story(&items, "Wren");
        let shown: Vec<(&str, &str, u32)> = lines.iter().map(|l| (l.text.as_str(), l.detail.as_str(), l.times)).collect();
        assert_eq!(
            shown,
            [
                ("Looked into what you asked", "Asked you twice", 1),
                ("Looked at its watch Clock check", "Nothing new", 1),
                ("Looked at its watch Clock check", "", 1),
                ("Checked in", "Told you: Club work day Sat", 1),
            ]
        );
        assert_eq!(lines[0].mark, Mark::Asked);
        assert!(!shown.iter().any(|l| l.0.contains("woke") || l.0.contains("the user")), "{shown:?}");
    }

    /// Its own work: what it worked on and how that went, once (not "woke", "working" and
    /// "worked" each).
    #[test]
    fn its_own_work_is_one_line() {
        let mut worked = item(30, "worked", "Worked on: Compare shed kits", Some("w1"));
        worked.status = Some("quiet".into());
        let items = vec![
            worked,
            item(21, "working", "Working on: Compare shed kits", Some("w1")),
            item(20, "woke", "Wren woke: you have time for work of your own", Some("w1")),
            item(10, "skipped", "Skipped a check-in", None),
            item(9, "skipped", "Skipped a check-in", None),
        ];
        let lines = story(&items, "Wren");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!((lines[0].text.as_str(), lines[0].detail.as_str()), ("Worked on Compare shed kits", "Nothing new"));
        assert_eq!((lines[1].text.as_str(), lines[1].times), ("Skipped a check-in", 2));
    }

    /// What a name says can't pass for another reason it woke: a hand-off from one named
    /// "trigger" is a hand-off, not a plugin.
    #[test]
    fn why_it_woke_reads_by_its_shape_not_a_word_in_it() {
        assert_eq!(woke_words("Wren woke: trigger handed you a task", "Wren"), "Took on a task from trigger");
        assert_eq!(woke_words("Wren woke: the plugin mail's trigger \"new\" fired", "Wren"), "A plugin woke it");
        assert_eq!(woke_words("Wren woke: Feedback Bot handed you a task", "Wren"), "Took on a task from Feedback Bot");
        assert_eq!(woke_words("Wren woke: it's time to look back at the user's feedback", "Wren"), "Looked back at your feedback");
    }

    #[test]
    fn the_history_is_named_after_it() {
        assert_eq!(history_title("Wren"), "Everything Wren did");
    }
}
