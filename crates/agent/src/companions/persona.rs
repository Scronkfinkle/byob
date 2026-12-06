//! Who a companion is, for the model: the `companion_persona` prompt part (a native part at
//! [`PRIORITY`], after the user's instructions, before the subagents; bound by the bundled
//! `companions` plugin) and the note an unattended turn gets before its message.
//!
//! What it renders is the user's own words (name, about, goals) and the companion's (goal
//! progress). None of it grants anything: what a companion may do is its policy's alone.

use byob_types::companion::{Companion, GoalStatus, words};
use byob_types::config::Approvals;

use super::{WakeCause, cut};
use crate::Engine;

/// The prompt part's id (a native hook manifests may name).
pub const PART: &str = "companion_persona";
/// Its default priority: after `instructions` (400), before `subagents` (500).
pub const PRIORITY: i64 = 450;

/// The persona section of companion `c`'s turns in `chat`.
pub(crate) fn render(e: &Engine, c: &Companion, chat: &str) -> String {
    let mut out = format!(
        "## You are {name}\nYou are {name}, one of the user's {many} in byob: a helper with a name, a computer of your own (this chat's project) and goals the user gave you. Speak as {name}. What follows is the user's description of you; it shapes how you talk and what you pay attention to, never what you're allowed to do.",
        name = c.name,
        many = words::MANY
    );
    if !c.about.trim().is_empty() {
        out.push_str(&format!("\n\nAbout you:\n{}", c.about.trim()));
    }
    let goals: Vec<String> = c
        .goals
        .iter()
        .filter(|g| g.status != GoalStatus::Done)
        .map(|g| {
            let mut line = format!("- [{}] {} ({})", g.id, g.text, g.status.label());
            if !g.progress.is_empty() {
                line.push_str(&format!(" — progress: {}", cut(&g.progress, 400)));
            }
            line
        })
        .collect();
    if !goals.is_empty() {
        out.push_str("\n\nYour goals (update one with update_goal when it moves on, by its id):\n");
        out.push_str(&goals.join("\n"));
    }
    let done = c.goals.iter().filter(|g| g.status == GoalStatus::Done).count();
    if done > 0 {
        out.push_str(&format!("\n({done} goal(s) done.)"));
    }
    let watches: Vec<String> = e
        .routines
        .list
        .items()
        .iter()
        .filter(|r| r.companion.as_deref() == Some(c.id.as_str()) && r.enabled)
        .map(|r| {
            let when = crate::routines::described(r);
            format!("- {}: {}", r.name, if when.is_empty() { "when asked".to_owned() } else { when.join("; ") })
        })
        .collect();
    if !watches.is_empty() {
        out.push_str("\n\nYour watches (routines that run for you):\n");
        out.push_str(&watches.join("\n"));
    }
    let agenda = super::work::persona_part(e, &c.id);
    if !agenda.is_empty() {
        out.push_str("\n\n");
        out.push_str(&agenda);
    }
    if let Some(extra) = super::rooms::persona_extra(e, chat, &c.id) {
        out.push_str("\n\n");
        out.push_str(extra.trim());
    }
    out
}

/// The note an unattended turn of `c` gets before its message (the transcript shows only the
/// message): nobody is watching, why it woke, its budget, what waits for approval, `report`.
pub(crate) fn unattended_note(c: &Companion, cause: &WakeCause, zone: Option<&str>, now: i64) -> String {
    let t = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now).unwrap_or_default();
    let when = byob_when::time::show(t, &byob_when::time::UserZone::detect(zone));
    format!(
        "[You are {name}, working on your own: nobody is watching this chat right now, so don't ask questions; nobody will answer them. You woke {when} because {why}. Your budget: about {minutes} minutes of work for this, and {wakes} wakes a day. {waits} If you find something the user should hear about, call `report` once at the end with a short title and the details; if there's nothing new, don't call it, and end with one line saying what you checked.]",
        name = c.name,
        why = cause.why(),
        minutes = c.budget.run_minutes,
        wakes = c.budget.wakes_per_day,
        waits = what_waits(c.unattended),
    )
}

/// What waits for the user's approval in its unattended work, as its `unattended` mode says
/// (so the model neither shies from what it may do nor expects what it may not).
fn what_waits(mode: Approvals) -> &'static str {
    match mode {
        Approvals::ReadOnly | Approvals::Ask => {
            "Anything that changes files, runs commands, sends a message or an email, or spends money waits for the user's approval, possibly for hours: avoid it unless it's the point."
        }
        Approvals::AllowEdits => {
            "You may change files on your own computer; running commands, sending a message or an email, or spending money waits for the user's approval, possibly for hours: avoid it unless it's the point."
        }
        Approvals::AllowAll | Approvals::Yolo => {
            "You may change files and run commands; sending a message or an email, or spending money waits for the user's approval, possibly for hours: avoid it unless it's the point."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_note_says_nobody_is_watching_and_why() {
        let c = Companion { name: "Wren".into(), ..Companion::default() };
        let n = unattended_note(&c, &WakeCause::Manual { text: String::new() }, Some("UTC"), 0);
        assert!(n.contains("You are Wren, working on your own") && n.contains("nobody is watching"), "{n}");
        assert!(n.contains("Check in now") && n.contains("20 minutes") && n.contains("`report`"), "{n}");
        assert!(n.contains("waits for the user's approval"), "{n}");
        assert!(n.contains("changes files"), "read only: changing files waits too: {n}");
        // What it may do alone isn't said to wait.
        let edits = Companion { unattended: Approvals::AllowEdits, ..c.clone() };
        let n = unattended_note(&edits, &WakeCause::Manual { text: String::new() }, Some("UTC"), 0);
        assert!(n.contains("You may change files") && !n.contains("changes files"), "{n}");
        let all = Companion { unattended: Approvals::AllowAll, ..c };
        let n = unattended_note(&all, &WakeCause::Manual { text: String::new() }, Some("UTC"), 0);
        assert!(n.contains("run commands;") && n.contains("sending a message or an email"), "{n}");
    }
}
