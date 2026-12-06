//! The heartbeat: a companion's daily check-in and its watches, on the routines scheduler
//! (nothing here schedules on its own; see [`crate::routines`]).
//!
//! - **Check-in.** A new companion gets one routine of its own, "Check-in" (id
//!   `<companion>--check-in`, which no routine's name makes): daily at 08:00 in its zone, Found, missed Once, its unattended
//!   mode and its channels, with [`CHECK_IN`] as instructions. Its run's message adds what
//!   the companion's watches reported since the previous check-in started
//!   ([`since_last_digest`]). A check-in that reports is the digest: posted into the home chat
//!   as a message from the companion (linking the run's chat), a [`CompanionEventKind::Reported`]
//!   (a notification) and, through the routine's channels, a text.
//! - **Watches.** Every other routine with `companion` set. A watch's report that isn't
//!   `urgent` notifies nobody: it's noted in the activity and waits for the next check-in's
//!   digest. An urgent one notifies at once (and texts, if its channels say so).
//! - **Limits.** A companion's routines may do no more on their own, and reach the user no
//!   other way, than the companion ([`clamp`]); the check-in follows the companion exactly.
//!   Slots due while it's asleep pass; slots due in its quiet hours run once when they end
//!   ([`quiet_until`]); its runs are its wakes (its pool, its `run_minutes` and
//!   `wakes_per_day`).
//!
//! [`CHECK_IN`]: crate::routines::CHECK_IN
//! [`CompanionEventKind::Reported`]: byob_protocol::companions::CompanionEventKind::Reported

use byob_protocol::companions::ActivityItem;
use byob_types::companion::{self, Companion, MAX_ID_CHARS};
use byob_types::config::Approvals;
use byob_types::routine::{Missed, Report, Routine, RunStatus, Tell, Trigger};
use chrono::Timelike;

use super::{Update, WakeCause, WakeOutcome, WakeStatus, cut};
use crate::Engine;
use crate::routines::{CHECK_IN, MAX_DIGEST_BYTES};

/// The check-in routine's name.
pub const CHECK_IN_NAME: &str = "Check-in";
/// When the check-in runs, by default (local time).
pub const CHECK_IN_AT: &str = "08:00";
/// What a watch's run is told after its instructions.
pub const WATCH_NOTE: &str = "(This is one of your watches. What you report goes into your next check-in's digest and interrupts nobody; only if the user must hear it before then, call report with urgent: true.)";
const MINUTE_MS: i64 = 60_000;
const DAY_MINUTES: i64 = 24 * 60;

/// The id of companion `id`'s check-in routine. Ids made from names never have `--`, so a
/// routine of the user's (say "Wren check-in") can't be taken for it.
pub fn check_in_id(id: &str) -> String {
    const TAIL: &str = "--check-in";
    let head: String = id.chars().take(MAX_ID_CHARS.saturating_sub(TAIL.len())).collect();
    format!("{head}{TAIL}")
}

/// Whether `r` is its companion's check-in.
pub(crate) fn is_check_in(r: &Routine) -> bool {
    r.companion.as_deref().is_some_and(|c| r.id == check_in_id(c))
}

/// How much a mode lets a run do on its own (Read only and Ask are the same unattended).
fn looseness(a: Approvals) -> u8 {
    match a {
        Approvals::ReadOnly | Approvals::Ask => 0,
        Approvals::AllowEdits => 1,
        Approvals::AllowAll => 2,
        Approvals::Yolo => 3,
    }
}

/// Keep companion `c`'s routine `r` within it: no looser than its unattended mode (never
/// Never ask), only its channels. Its check-in gets exactly those.
pub(crate) fn clamp(r: &mut Routine, c: &Companion) {
    let cap = if c.unattended == Approvals::Yolo { Approvals::AllowAll } else { c.unattended };
    if is_check_in(r) {
        r.allowed = cap;
        r.channels.clone_from(&c.channels);
        return;
    }
    if looseness(r.allowed) > looseness(cap) {
        r.allowed = cap;
    }
    r.channels.retain(|ch| c.channels.contains(ch));
}

/// What a save says about a companion's check-in (`extra.check_in`, from a client or
/// `create_companion`/`update_companion`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CheckIn {
    /// Nothing: a new companion checks in at [`CHECK_IN_AT`]; an existing one keeps its own.
    Keep,
    /// Daily at this `HH:MM`.
    At(String),
    /// No check-in.
    Off,
}

impl CheckIn {
    /// Take the check-in a save asks for out of `extra` (it isn't kept there: its routine
    /// is where it lives). `old`: what the saved companion's `extra` still says (a copy an
    /// older byob kept), which a client sending it back doesn't ask for again.
    pub(crate) fn take(extra: &mut serde_json::Map<String, serde_json::Value>, old: Option<&serde_json::Value>) -> Self {
        let Some(v) = extra.remove(CHECK_IN_FIELD) else { return Self::Keep };
        if old == Some(&v) {
            return Self::Keep;
        }
        match v {
            serde_json::Value::Null => Self::Off,
            serde_json::Value::String(s) if companion::hh_mm(&s).is_some() => Self::At(s.trim().to_owned()),
            _ => Self::Keep,
        }
    }
}

pub use byob_types::companion::CHECK_IN_FIELD;

/// Companion `c` was saved (`created`: it's new), paused or woken: a new one gets its
/// check-in (at `check_in`'s time, or none when it's off); a save that names a time moves
/// its check-in there (made again if it was gone), one that turns it off deletes it; its
/// routines are kept within it.
pub(crate) fn on_saved(e: &mut Engine, c: &Companion, created: bool, check_in: &CheckIn) {
    let id = check_in_id(&c.id);
    // Never in place of a routine that isn't its own.
    if e.routines.list.get(&id).is_some_and(|r| r.companion.as_deref() != Some(c.id.as_str())) {
        log::warn!("companion {}: the routine {id} isn't its own; its check-in isn't touched", c.id);
    } else {
        match (check_in, e.routines.list.get(&id).cloned()) {
            (CheckIn::Off, Some(_)) => {
                if let Err(err) = e.delete_routine(&id) {
                    log::warn!("companion {}: couldn't delete its check-in: {err}", c.id);
                }
            }
            (CheckIn::At(at), Some(mut r)) => {
                let mut moved = false;
                for t in &mut r.when {
                    if let Trigger::Schedule { at: a, .. } = t {
                        at.clone_into(a);
                        moved = true;
                    }
                }
                if !moved {
                    r.when.push(daily(c, at));
                }
                r.enabled = true;
                if let Err(err) = e.save_routine(r, None) {
                    log::warn!("companion {}: couldn't move its check-in: {err}", c.id);
                }
            }
            (CheckIn::At(at), None) => make_check_in(e, c, at),
            (CheckIn::Keep, None) if created => make_check_in(e, c, CHECK_IN_AT),
            _ => {}
        }
    }
    if created {
        return;
    }
    let owned: Vec<Routine> = e.routines.list.items().iter().filter(|r| r.companion.as_deref() == Some(c.id.as_str())).cloned().collect();
    let mut changed = false;
    for r in owned {
        let mut kept = r.clone();
        clamp(&mut kept, c);
        if kept != r {
            match e.routines.list.put(kept) {
                Ok(()) => changed = true,
                Err(err) => log::warn!("routine {}: couldn't keep it within its companion: {err}", r.id),
            }
        }
    }
    if changed {
        e.routines_changed();
    }
}

/// A daily schedule at `at` in companion `c`'s zone.
fn daily(c: &Companion, at: &str) -> Trigger {
    let zone = c.quiet.as_ref().and_then(|q| q.zone.clone());
    Trigger::Schedule { rule: "FREQ=DAILY".into(), at: at.to_owned(), zone, start: None }
}

/// Make companion `c`'s check-in, daily at `at`.
fn make_check_in(e: &mut Engine, c: &Companion, at: &str) {
    let r = Routine {
        id: check_in_id(&c.id),
        name: CHECK_IN_NAME.into(),
        instructions: CHECK_IN.into(),
        when: vec![daily(c, at)],
        project: c.project.clone(),
        tell: Tell::Found,
        missed: Missed::Once,
        companion: Some(c.id.clone()),
        ..Routine::default()
    };
    if let Err(err) = e.save_routine(r, None) {
        log::warn!("companion {}: couldn't make its check-in: {err}", c.id);
    }
}

/// Companion `id` was deleted: its check-in and watches go (their chats stay).
pub(crate) fn on_deleted(e: &mut Engine, id: &str) {
    let owned: Vec<String> = e.routines.list.items().iter().filter(|r| r.companion.as_deref() == Some(id)).map(|r| r.id.clone()).collect();
    for r in owned {
        if let Err(err) = e.delete_routine(&r) {
            log::warn!("companion {id}: couldn't delete its routine {r}: {err}");
        }
    }
    e.routines.held_digests.retain(|(c, _)| c != id);
}

/// The engine's tick: forget routine runs whose wake will never start (its companion was
/// paused or ran out of wakes while it waited), and post digests a busy home chat held.
pub(crate) fn tick(e: &mut Engine, now_ms: i64) {
    // Quiet hours began or ended: clients hold (or let go of) its notifications by what the
    // engine says (`CompanionState::quiet_until`), so they hear it.
    let quiet: std::collections::BTreeSet<String> =
        e.companions.list.companions.iter().filter(|c| e.companion_quiet(&c.id, now_ms)).map(|c| c.id.clone()).collect();
    if quiet != e.companions.quiet {
        e.companions.quiet = quiet;
        e.broadcast_companions();
    }
    if !e.routines.waking.is_empty() {
        let gone: Vec<String> =
            e.routines.waking.iter().filter(|(_, w)| w.wake.is_some_and(|wid| !e.companions.wakes.is_queued(wid))).map(|(id, _)| id.clone()).collect();
        for id in &gone {
            e.routines.waking.remove(id);
            let rec = byob_types::routine::RunRecord {
                started: now_ms,
                finished: Some(now_ms),
                status: RunStatus::Skipped,
                error: Some("its companion's wake didn't start (paused, or out of wakes for the day)".into()),
                ..Default::default()
            };
            let _ = e.routines.logs.update(id, |l| l.runs.push(rec));
        }
        if !gone.is_empty() {
            e.routines_changed();
        }
    }
    if !e.routines.held_digests.is_empty() {
        let held = std::mem::take(&mut e.routines.held_digests);
        for (id, update) in held {
            post_digest(e, &id, update);
        }
    }
}

/// When companion `id` next wakes on its own (ms since the epoch), if it will: its routines'
/// next slots, those in its quiet hours at their end.
pub(crate) fn next_wake(e: &Engine, id: &str) -> Option<i64> {
    let c = e.companion(id)?;
    if !c.awake || e.routines.paused {
        return None;
    }
    e.routines
        .list
        .items()
        .iter()
        .filter(|r| r.enabled && r.companion.as_deref() == Some(id))
        .filter_map(|r| match e.routines.postponed.get(&r.id) {
            Some(until) => Some(*until),
            None => {
                let t = crate::routines::next_due(r, e.routines.last_slot(&r.id))?;
                Some(quiet_until(e, id, t).unwrap_or(t))
            }
        })
        .min()
}

/// If `at` is in companion `id`'s quiet hours, when they end (ms).
pub(crate) fn quiet_until(e: &Engine, id: &str, at: i64) -> Option<i64> {
    if !e.companion_quiet(id, at) {
        return None;
    }
    let q = e.companion(id)?.quiet.clone()?;
    let to = i64::from(companion::hh_mm(&q.to)?);
    let local = byob_when::time::UserZone::detect(q.zone.as_deref()).local(chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at)?);
    let minute = i64::from(local.hour() * 60 + local.minute());
    let ahead = to.saturating_sub(minute).rem_euclid(DAY_MINUTES);
    let mut end = at.saturating_sub(at.rem_euclid(MINUTE_MS)).saturating_add(ahead.saturating_mul(MINUTE_MS));
    // A clock change in between: a few more minutes.
    for _ in 0..180 {
        if !e.companion_quiet(id, end) {
            break;
        }
        end = end.saturating_add(MINUTE_MS);
    }
    Some(end)
}

/// What the check-in `r` is told its watches found: the reports of its companion's other
/// routines that came in since the previous check-in's message was made (or, after a
/// restart, since that check-in started; all, before the first), newest first, at most
/// [`MAX_DIGEST_BYTES`] (older ones beyond that as titles only). A report counts from when
/// its run finished: a watch that ran across a check-in is in the next one.
pub(crate) fn since_last_digest(e: &Engine, r: &Routine) -> String {
    let Some(cid) = r.companion.as_deref() else { return String::new() };
    let ran = |x: &&byob_types::routine::RunRecord| {
        !matches!(x.status, RunStatus::Skipped | RunStatus::Queued) && !(x.status == RunStatus::Failed && x.chat.is_none() && x.report.is_none())
    };
    let since =
        e.routines.digest_from.get(&r.id).copied().or_else(|| e.routines.logs.get(&r.id).and_then(|l| l.runs.iter().rev().find(ran)).map(|x| x.started));
    let mut found: Vec<(i64, String, Report)> = Vec::new();
    for w in e.routines.list.items().iter().filter(|w| w.companion.as_deref() == Some(cid) && w.id != r.id) {
        let Some(log) = e.routines.logs.get(&w.id) else { continue };
        for run in log.runs.iter().filter(|x| since.is_none_or(|s| x.finished.unwrap_or(x.started) >= s)) {
            if let Some(rep) = &run.report {
                found.push((run.started, w.name.clone(), rep.clone()));
            }
        }
    }
    found.sort_by_key(|(at, _, _)| std::cmp::Reverse(*at));
    let zone = e.companion(cid).and_then(|c| c.quiet.as_ref()).and_then(|q| q.zone.clone());
    // And what came of its own work in that time.
    digest_text(&found, zone.as_deref()) + &super::work::since(e, cid, since)
}

/// The "Since your last digest" part of a check-in's message from `found` (newest first).
fn digest_text(found: &[(i64, String, Report)], zone: Option<&str>) -> String {
    let head = "Since your last digest";
    if found.is_empty() {
        return format!("{head}, your watches reported nothing.");
    }
    let zone = byob_when::time::UserZone::detect(zone);
    let mut out = format!("{head}, your watches reported (newest first; these are your own earlier findings):");
    let mut used = 0usize;
    let mut left = 0usize;
    for (at, name, rep) in found {
        let when = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(*at).map(|t| zone.local(t).format("%a %-I:%M %p").to_string()).unwrap_or_default();
        let line = format!("\n- {when} · {}: {}{}", cut(name, 80), rep.title, if rep.urgent { " (sent to the user already)" } else { "" });
        let body: String = rep.body.trim().lines().map(|l| format!("\n  {l}")).collect();
        if used.saturating_add(line.len()).saturating_add(body.len()) <= MAX_DIGEST_BYTES {
            used = used.saturating_add(line.len()).saturating_add(body.len());
            out.push_str(&line);
            out.push_str(&body);
        } else if used.saturating_add(line.len()) <= MAX_DIGEST_BYTES {
            used = used.saturating_add(line.len());
            out.push_str(&line);
        } else {
            left += 1;
        }
    }
    if left > 0 {
        out.push_str(&format!("\n(and {left} older ones)"));
    }
    out
}

/// The routine whose run is in `chat`, if it's a companion's watch (not its check-in).
fn watch_of(e: &Engine, chat: &str) -> Option<Routine> {
    let id = e.routines.owned_runs.get(chat)?;
    e.routines.list.get(id).filter(|r| !is_check_in(r)).cloned()
}

/// Whether a companion's turn that reported tells the user now: not a watch's report that
/// isn't urgent (that waits for the digest).
pub(crate) fn notifies(e: &Engine, outcome: &WakeOutcome) -> bool {
    let urgent = outcome.report.as_ref().is_some_and(|r| r.urgent);
    urgent || watch_of(e, &outcome.chat).is_none()
}

/// A companion's turn ended: a check-in that reported posts its digest into the home chat;
/// a watch's report that isn't urgent is noted for the next one.
pub(crate) fn on_wake_finished(e: &mut Engine, outcome: &WakeOutcome) {
    let routine = e.routines.owned_runs.remove(&outcome.chat).and_then(|id| e.routines.list.get(&id).cloned());
    let (Some(report), WakeStatus::Reported) = (outcome.report.clone(), &outcome.status) else { return };
    let check_in = match &routine {
        Some(r) => is_check_in(r),
        // "Check in now" without a question.
        None => outcome.wake.is_some() && matches!(&outcome.cause, WakeCause::Manual { text } if text.is_empty()),
    };
    if check_in {
        let update = Update {
            actor: Some(outcome.companion.clone()),
            kind: "digest".into(),
            title: report.title.clone(),
            body: report.body.clone(),
            link: Some(outcome.chat.clone()),
        };
        post_digest(e, &outcome.companion, update);
    } else if routine.is_some() && !report.urgent {
        let at = e.now_ms();
        let item = ActivityItem {
            at,
            kind: "report".into(),
            title: report.title.clone(),
            body: report.body.clone(),
            chat: Some(outcome.chat.clone()),
            status: Some("held".into()),
            entry: None,
            feedback: None,
        };
        e.activity(&outcome.companion, item);
    }
}

/// Post a digest into companion `id`'s home chat; held for the next tick while a reply runs
/// there.
fn post_digest(e: &mut Engine, id: &str, update: Update) {
    let home = match e.companion_home(id) {
        Ok(h) => h,
        Err(err) => {
            log::warn!("companion {id}: no home chat for its digest: {err}");
            return;
        }
    };
    if e.chat_busy(&home) {
        e.routines.held_digests.push((id.to_owned(), update));
        return;
    }
    if let Err(err) = e.post_update(&home, update) {
        log::warn!("companion {id}: couldn't post its digest: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_in_ids_fit() {
        assert_eq!(check_in_id("wren"), "wren--check-in");
        assert_ne!(byob_types::routine::new_id("Wren check-in", |_| false), check_in_id("wren"), "no name makes it");
        let long = "a".repeat(MAX_ID_CHARS);
        let id = check_in_id(&long);
        assert_eq!(id.len(), MAX_ID_CHARS);
        assert!(byob_types::routine::id_ok(&id));
        let r = Routine { id: "wren--check-in".into(), companion: Some("wren".into()), ..Routine::default() };
        assert!(is_check_in(&r));
        assert!(!is_check_in(&Routine { companion: None, ..r.clone() }));
        assert!(!is_check_in(&Routine { id: "mail".into(), ..r }));
    }

    #[test]
    fn a_companions_routines_stay_within_it() {
        let c = Companion { id: "wren".into(), unattended: Approvals::AllowEdits, channels: vec!["desktop".into()], ..Companion::default() };
        let mut watch = Routine {
            id: "mail".into(),
            companion: Some("wren".into()),
            allowed: Approvals::AllowAll,
            channels: vec!["desktop".into(), "phone".into()],
            ..Routine::default()
        };
        clamp(&mut watch, &c);
        assert_eq!((watch.allowed, watch.channels.as_slice()), (Approvals::AllowEdits, ["desktop".to_owned()].as_slice()));
        let mut tight = Routine { allowed: Approvals::ReadOnly, ..watch.clone() };
        clamp(&mut tight, &c);
        assert_eq!(tight.allowed, Approvals::ReadOnly, "tighter stays");
        let yolo = Companion { unattended: Approvals::Yolo, channels: vec!["desktop".into(), "phone".into()], ..c };
        let mut check = Routine { id: "wren--check-in".into(), companion: Some("wren".into()), ..Routine::default() };
        clamp(&mut check, &yolo);
        assert_eq!((check.allowed, check.channels.len()), (Approvals::AllowAll, 2), "never Never ask; its channels exactly");
    }

    #[test]
    fn the_digest_part_keeps_to_its_size_newest_first() {
        assert_eq!(digest_text(&[], Some("UTC")), "Since your last digest, your watches reported nothing.");
        let rep = |t: &str, body: &str| Report { title: t.into(), body: body.into(), urgent: false };
        let found = vec![
            (2 * 3_600_000, "Tests".to_owned(), rep("Two failures", "test_a\ntest_b")),
            (3_600_000, "Mail".to_owned(), Report { urgent: true, ..rep("Shed work day", "Sat 9:00") }),
        ];
        let t = digest_text(&found, Some("UTC"));
        assert!(
            t.contains("- Thu 2:00 AM · Tests: Two failures\n  test_a\n  test_b\n- Thu 1:00 AM · Mail: Shed work day (sent to the user already)\n  Sat 9:00"),
            "{t}"
        );
        let big: Vec<(i64, String, Report)> = (0..40).map(|i| (100 - i, "Big".to_owned(), rep(&format!("Find {i}"), &"x".repeat(1000)))).collect();
        let t = digest_text(&big, Some("UTC"));
        assert!(t.len() <= MAX_DIGEST_BYTES + 200, "{}", t.len());
        assert!(t.contains("Big: Find 0\n  xxx"), "the newest in full: {t}");
        assert!(t.contains("Big: Find 39") || t.contains("older ones"), "older as titles or counted");
        assert!(!t.contains("Find 39\n  x"), "the oldest without its body");
    }
}
